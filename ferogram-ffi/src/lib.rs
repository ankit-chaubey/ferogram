//! C ABI over `ferogram`. Declarations are in `include/ferogram.h`.

#![allow(non_camel_case_types, clippy::missing_safety_doc)]

mod error;
mod friendly;
mod ops;
mod rt;
mod schema;
mod update_json;

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use error::*;
use ops::{ClientState, Config};

pub const FG_ABI_VERSION: u32 = 1;

pub struct fg_client {
    _private: [u8; 0],
}

/// Library-owned buffer; free with [`fg_buf_free`]. Text results have a trailing NUL that `len` does not count.
#[repr(C)]
pub struct fg_buf {
    pub data: *mut u8,
    pub len: usize,
    pub cap: usize,
}

/// On error `data` is JSON `{"code","rpc_code","message"}`. `data` is only valid during the call.
/// Runs on a worker thread; do not call the blocking functions from it.
pub type fg_callback =
    Option<unsafe extern "C" fn(user_data: *mut c_void, status: i32, data: *const u8, len: usize)>;

#[derive(Clone, Copy)]
struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

impl fg_buf {
    const EMPTY: fg_buf = fg_buf {
        data: std::ptr::null_mut(),
        len: 0,
        cap: 0,
    };

    fn from_vec(mut v: Vec<u8>, nul: bool) -> fg_buf {
        let len = v.len();
        if nul {
            v.push(0);
        }
        let mut v = std::mem::ManuallyDrop::new(v);
        fg_buf {
            data: v.as_mut_ptr(),
            len,
            cap: v.capacity(),
        }
    }
}

thread_local! {
    static LAST: RefCell<(FgError, CString)> =
        RefCell::new((FgError::none(), CString::default()));
}

fn set_last(e: FgError) -> i32 {
    let code = e.code;
    let msg = CString::new(e.message.replace('\0', " ")).unwrap_or_default();
    LAST.with(|l| *l.borrow_mut() = (e, msg));
    code
}

fn clear_last() {
    LAST.with(|l| *l.borrow_mut() = (FgError::none(), CString::default()));
}

fn guard<F: FnOnce() -> Result<(), FgError>>(f: F) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            clear_last();
            FG_OK
        }
        Ok(Err(e)) => set_last(e),
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            set_last(FgError::new(FG_ERR_PANIC, format!("panic: {msg}")))
        }
    }
}

unsafe fn cstr<'a>(p: *const c_char, what: &str) -> Result<&'a str, FgError> {
    if p.is_null() {
        return Err(FgError::new(FG_ERR_INVALID_ARG, format!("{what} is null")));
    }
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|_| FgError::new(FG_ERR_INVALID_ARG, format!("{what} is not valid UTF-8")))
}

unsafe fn client_arc(p: *mut fg_client) -> Result<Arc<ClientState>, FgError> {
    if p.is_null() {
        return Err(FgError::new(FG_ERR_INVALID_ARG, "client is null"));
    }
    let raw = p as *const ClientState;
    unsafe {
        Arc::increment_strong_count(raw);
        Ok(Arc::from_raw(raw))
    }
}

unsafe fn put_out(out: *mut fg_buf, v: Vec<u8>, text: bool) -> Result<(), FgError> {
    if out.is_null() {
        return Err(FgError::new(FG_ERR_INVALID_ARG, "out is null"));
    }
    unsafe { *out = fg_buf::from_vec(v, text) };
    Ok(())
}

fn run_sync<T, F>(fut: F) -> Result<T, FgError>
where
    F: Future<Output = Result<T, FgError>>,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(FgError::new(
            FG_ERR_WRONG_THREAD,
            "blocking call made from a callback thread; use the _async variant",
        ));
    }
    rt::runtime().block_on(fut)
}

fn run_async<F>(fut: F, cb: fg_callback, ud: *mut c_void) -> Result<(), FgError>
where
    F: Future<Output = Result<Vec<u8>, FgError>> + Send + 'static,
{
    let cb = cb.ok_or_else(|| FgError::new(FG_ERR_INVALID_ARG, "callback is null"))?;
    let ud = SendPtr(ud);
    rt::runtime().spawn(async move {
        let ud = ud;
        let res = fut.await;
        let _ = catch_unwind(AssertUnwindSafe(|| match res {
            Ok(v) => unsafe { cb(ud.0, FG_OK, v.as_ptr(), v.len()) },
            Err(e) => {
                let j = e.to_json();
                unsafe { cb(ud.0, e.code, j.as_ptr(), j.len()) }
            }
        }));
    });
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn fg_abi_version() -> u32 {
    FG_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn fg_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

/// Must run before any other call; 0 picks the thread count.
#[unsafe(no_mangle)]
pub extern "C" fn fg_init(worker_threads: u32) -> i32 {
    guard(|| rt::init(worker_threads))
}

#[unsafe(no_mangle)]
pub extern "C" fn fg_last_error_code() -> i32 {
    LAST.with(|l| l.borrow().0.code)
}

#[unsafe(no_mangle)]
pub extern "C" fn fg_last_rpc_code() -> i32 {
    LAST.with(|l| l.borrow().0.rpc_code)
}

/// Valid until the next call on this thread.
#[unsafe(no_mangle)]
pub extern "C" fn fg_last_error_message() -> *const c_char {
    LAST.with(|l| l.borrow().1.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_buf_free(buf: *mut fg_buf) {
    if buf.is_null() {
        return;
    }
    let b = unsafe { &mut *buf };
    if !b.data.is_null() {
        let cap = b.cap;
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Vec::from_raw_parts(b.data, 0, cap));
        }));
    }
    *b = fg_buf::EMPTY;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_client_new(config_json: *const c_char, out: *mut *mut fg_client) -> i32 {
    guard(|| {
        if out.is_null() {
            return Err(FgError::new(FG_ERR_INVALID_ARG, "out is null"));
        }
        unsafe { *out = std::ptr::null_mut() };
        let s = unsafe { cstr(config_json, "config_json")? };
        let cfg: Config = serde_json::from_str(s)
            .map_err(|e| FgError::new(FG_ERR_INVALID_ARG, format!("bad config json: {e}")))?;
        let st = Arc::new(ClientState::new(cfg)?);
        unsafe { *out = Arc::into_raw(st) as *mut fg_client };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_connect(client: *mut fg_client) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        run_sync(ops::connect(st))?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_connect_async(
    client: *mut fg_client,
    cb: fg_callback,
    user_data: *mut c_void,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        run_async(
            async move { ops::connect(st).await.map(|_| b"{}".to_vec()) },
            cb,
            user_data,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_shutdown(client: *mut fg_client) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        st.shutdown();
        Ok(())
    })
}

/// In-flight async calls keep their own reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_client_free(client: *mut fg_client) {
    if client.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let st = Arc::from_raw(client as *const ClientState);
        st.shutdown();
        drop(st);
    }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_call(
    client: *mut fg_client,
    method: *const c_char,
    args_json: *const c_char,
    out: *mut fg_buf,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        let m = unsafe { cstr(method, "method")? }.to_owned();
        let a = args_str(args_json)?;
        let v = run_sync(ops::call(st, m, a))?;
        unsafe { put_out(out, v, true) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_call_async(
    client: *mut fg_client,
    method: *const c_char,
    args_json: *const c_char,
    cb: fg_callback,
    user_data: *mut c_void,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        let m = unsafe { cstr(method, "method")? }.to_owned();
        let a = args_str(args_json)?;
        run_async(ops::call(st, m, a), cb, user_data)
    })
}

fn args_str(p: *const c_char) -> Result<String, FgError> {
    if p.is_null() {
        Ok("{}".to_owned())
    } else {
        Ok(unsafe { cstr(p, "args_json")? }.to_owned())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_invoke(
    client: *mut fg_client,
    req: *const u8,
    req_len: usize,
    out: *mut fg_buf,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        let body = raw_req(req, req_len)?;
        let v = run_sync(ops::invoke_raw(st, body))?;
        unsafe { put_out(out, v, false) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_invoke_async(
    client: *mut fg_client,
    req: *const u8,
    req_len: usize,
    cb: fg_callback,
    user_data: *mut c_void,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        let body = raw_req(req, req_len)?;
        run_async(ops::invoke_raw(st, body), cb, user_data)
    })
}

fn raw_req(req: *const u8, len: usize) -> Result<Vec<u8>, FgError> {
    if req.is_null() || len < 4 {
        return Err(FgError::new(
            FG_ERR_INVALID_ARG,
            "req must hold at least a 4-byte constructor id",
        ));
    }
    Ok(unsafe { std::slice::from_raw_parts(req, len) }.to_vec())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_tl_encode(function_json: *const c_char, out: *mut fg_buf) -> i32 {
    guard(|| {
        let s = unsafe { cstr(function_json, "function_json")? };
        let v: serde_json::Value = serde_json::from_str(s)
            .map_err(|e| FgError::new(FG_ERR_INVALID_ARG, format!("bad json: {e}")))?;
        let name = v
            .get("_")
            .and_then(|n| n.as_str())
            .ok_or_else(|| FgError::new(FG_ERR_INVALID_ARG, "missing \"_\" function name"))?;
        let bytes = schema::schema()
            .encode_call(name, &v)
            .map_err(|e| FgError::new(FG_ERR_INVALID_ARG, e))?;
        unsafe { put_out(out, bytes, false) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_tl_decode(
    function: *const c_char,
    data: *const u8,
    len: usize,
    out: *mut fg_buf,
) -> i32 {
    guard(|| {
        let name = unsafe { cstr(function, "function")? };
        if data.is_null() {
            return Err(FgError::new(FG_ERR_INVALID_ARG, "data is null"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let v = schema::schema()
            .decode_reply(name, bytes)
            .map_err(|e| FgError::new(FG_ERR_DESERIALIZE, e))?;
        let json = serde_json::to_vec(&v).map_err(|e| FgError::new(FG_ERR_OTHER, e.to_string()))?;
        unsafe { put_out(out, json, true) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_next_update(
    client: *mut fg_client,
    timeout_ms: i64,
    out: *mut fg_buf,
) -> i32 {
    let r = catch_unwind(AssertUnwindSafe(|| -> Result<i32, FgError> {
        let st = unsafe { client_arc(client)? };
        match run_sync(ops::next_update(st, timeout_ms))? {
            Some(v) => {
                unsafe { put_out(out, v, true)? };
                Ok(FG_OK)
            }
            None => Ok(FG_TIMEOUT),
        }
    }));
    match r {
        Ok(Ok(code)) => {
            clear_last();
            code
        }
        Ok(Err(e)) => set_last(e),
        Err(_) => set_last(FgError::new(FG_ERR_PANIC, "panic")),
    }
}

/// Do not mix with `fg_next_update` on the same client.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fg_set_update_callback(
    client: *mut fg_client,
    cb: fg_callback,
    user_data: *mut c_void,
) -> i32 {
    guard(|| {
        let st = unsafe { client_arc(client)? };
        ops::set_update_pump(st, cb.map(|f| (f, SendPtr(user_data))))
    })
}

pub(crate) type PumpCb = (
    unsafe extern "C" fn(*mut c_void, i32, *const u8, usize),
    SendPtr,
);
