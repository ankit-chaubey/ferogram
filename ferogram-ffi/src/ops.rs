//! Client state and every operation behind the C functions.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64_URL};
use ferogram::{
    Client, LoginToken, PasswordToken, SendCodeOutcome, ShutdownToken, SignInError,
    UpdateStream,
};
use ferogram_tl_types as tl;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::*;
use crate::friendly;
use crate::schema::schema;
use crate::{PumpCb, rt, update_json};

#[derive(Deserialize, Default, Clone)]
pub struct Config {
    pub api_id: i32,
    pub api_hash: String,
    pub session_path: Option<String>,
    pub session_string: Option<String>,
    pub catch_up: Option<bool>,
    pub pfs: Option<bool>,
    pub dc_addr: Option<String>,
    pub socks5: Option<String>,
    pub allow_ipv6: Option<bool>,
    pub device_model: Option<String>,
    pub system_version: Option<String>,
    pub app_version: Option<String>,
    pub lang_code: Option<String>,
    pub update_queue_capacity: Option<usize>,
}

pub(crate) struct Conn {
    pub(crate) client: Client,
    shutdown: ShutdownToken,
    updates: tokio::sync::Mutex<UpdateStream>,
    login: Mutex<Option<LoginToken>>,
    pw: Mutex<Option<PasswordToken>>,
}

pub struct ClientState {
    cfg: Config,
    conn: Mutex<Option<Arc<Conn>>>,
    connecting: tokio::sync::Mutex<()>,
    pump: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ClientState {
    pub fn new(cfg: Config) -> Result<Self, FgError> {
        if cfg.api_id == 0 {
            return Err(FgError::new(FG_ERR_INVALID_ARG, "api_id is required"));
        }
        if cfg.api_hash.is_empty() {
            return Err(FgError::new(FG_ERR_INVALID_ARG, "api_hash is required"));
        }
        Ok(Self {
            cfg,
            conn: Mutex::new(None),
            connecting: tokio::sync::Mutex::new(()),
            pump: Mutex::new(None),
        })
    }

    fn conn(&self) -> Result<Arc<Conn>, FgError> {
        self.conn
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or_else(|| FgError::new(FG_ERR_NOT_CONNECTED, "not connected; call fg_connect"))
    }

    pub fn shutdown(&self) {
        if let Some(p) = self.pump.lock().unwrap_or_else(|p| p.into_inner()).take() {
            p.abort();
        }
        if let Some(c) = self.conn.lock().unwrap_or_else(|p| p.into_inner()).take() {
            c.shutdown.cancel();
        }
    }
}

impl Drop for ClientState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub async fn connect(st: Arc<ClientState>) -> Result<(), FgError> {
    let _g = st.connecting.lock().await;
    if st.conn.lock().unwrap_or_else(|p| p.into_inner()).is_some() {
        return Ok(());
    }
    let c = &st.cfg;
    let mut b = Client::builder().api_id(c.api_id).api_hash(c.api_hash.clone());
    if let Some(s) = &c.session_string {
        b = b.session_string(s.clone());
    } else if let Some(p) = &c.session_path {
        b = b.session(p);
    }
    if let Some(v) = c.catch_up {
        b = b.catch_up(v);
    }
    if let Some(v) = c.pfs {
        b = b.pfs(v);
    }
    if let Some(v) = &c.dc_addr {
        b = b.dc_addr(v.clone());
    }
    if let Some(v) = &c.socks5 {
        b = b.socks5(v.clone());
    }
    if let Some(v) = c.allow_ipv6 {
        b = b.allow_ipv6(v);
    }
    if let Some(v) = &c.device_model {
        b = b.device_model(v.clone());
    }
    if let Some(v) = &c.system_version {
        b = b.system_version(v.clone());
    }
    if let Some(v) = &c.app_version {
        b = b.app_version(v.clone());
    }
    if let Some(v) = &c.lang_code {
        b = b.lang_code(v.clone());
    }
    if let Some(v) = c.update_queue_capacity {
        b = b.update_queue_capacity(v);
    }
    let (client, shutdown) = b
        .connect()
        .await
        .map_err(|e| FgError::new(FG_ERR_CONNECT, e.to_string()))?;
    let updates = client.stream_updates();
    *st.conn.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(Conn {
        client,
        shutdown,
        updates: tokio::sync::Mutex::new(updates),
        login: Mutex::new(None),
        pw: Mutex::new(None),
    }));
    Ok(())
}

fn s<'a>(a: &'a Value, key: &str) -> Result<&'a str, FgError> {
    a.get(key).and_then(Value::as_str).ok_or_else(|| {
        FgError::new(FG_ERR_INVALID_ARG, format!("missing string argument \"{key}\""))
    })
}

fn out(v: Value) -> Result<Vec<u8>, FgError> {
    serde_json::to_vec(&v).map_err(|e| FgError::new(FG_ERR_OTHER, e.to_string()))
}

pub async fn call(st: Arc<ClientState>, method: String, args: String) -> Result<Vec<u8>, FgError> {
    let a: Value = serde_json::from_str(&args)
        .map_err(|e| FgError::new(FG_ERR_INVALID_ARG, format!("bad args json: {e}")))?;

    // Handled before the connection check.
    match method.as_str() {
        "tl_info" => return out(schema().info()),
        "tl_schema" => return out(schema().dump()),
        "tl_describe" => {
            let name = s(&a, "name")?;
            return match schema().describe(name) {
                Some(d) => out(d),
                None => Err(FgError::new(
                    FG_ERR_UNKNOWN_METHOD,
                    format!("unknown TL function or constructor \"{name}\""),
                )),
            };
        }
        _ => {}
    }

    let conn = st.conn()?;
    let cl = &conn.client;

    match method.as_str() {
        "is_authorized" => out(json!({ "authorized": cl.is_authorized().await? })),

        "bot_sign_in" => {
            let name = cl.bot_sign_in(s(&a, "token")?).await?;
            persist(cl).await;
            out(json!({ "status": "ok", "name": name }))
        }

        "request_login_code" => {
            let outcome = cl.request_login_code(s(&a, "phone")?).await?;
            sent_code(&conn, outcome)
        }

        "resend_code" => {
            let token = login_token(&conn, &a)?;
            let reason = a.get("reason").and_then(Value::as_str);
            let outcome = cl.resend_code(&token, reason).await?;
            sent_code(&conn, outcome)
        }

        "sign_in" => {
            let token = login_token(&conn, &a)?;
            match cl.sign_in(&token, s(&a, "code")?).await {
                Ok(name) => {
                    *conn.login.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    persist(cl).await;
                    out(json!({ "status": "ok", "name": name }))
                }
                Err(SignInError::PasswordRequired(pt)) => password_required(&conn, *pt),
                Err(SignInError::InvalidCode) => {
                    Err(FgError::new(FG_ERR_AUTH, "invalid or expired login code"))
                }
                Err(SignInError::SignUpRequired) => Err(FgError::new(
                    FG_ERR_AUTH,
                    "sign up required: use the official Telegram app first",
                )),
                Err(SignInError::Other(e)) => Err(e.into()),
            }
        }

        "check_password" => {
            let pt = conn
                .pw
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
                .ok_or_else(|| FgError::new(FG_ERR_AUTH, "no pending 2FA; call sign_in first"))?;
            match cl.check_password(pt, s(&a, "password")?).await {
                Ok(name) => {
                    *conn.pw.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    persist(cl).await;
                    out(json!({ "status": "ok", "name": name }))
                }
                Err(e) if e.is("PASSWORD_HASH_INVALID") => {
                    refresh_password(&conn).await;
                    Err(FgError::new(FG_ERR_AUTH, "wrong password"))
                }
                Err(e) => Err(e.into()),
            }
        }

        "qr_login" => {
            let (token, expires) = cl.export_login_token().await?;
            out(json!({
                "url": format!("tg://login?token={}", B64_URL.encode(&token)),
                "expires": expires,
            }))
        }

        "qr_check" => match cl.check_qr_login(Vec::new()).await {
            Ok(Some(name)) => {
                persist(cl).await;
                out(json!({ "status": "ok", "name": name }))
            }
            Ok(None) => out(json!({ "status": "pending" })),
            Err(SignInError::PasswordRequired(pt)) => password_required(&conn, *pt),
            Err(SignInError::InvalidCode) => Err(FgError::new(FG_ERR_AUTH, "login token rejected")),
            Err(SignInError::SignUpRequired) => Err(FgError::new(
                FG_ERR_AUTH,
                "sign up required: use the official Telegram app first",
            )),
            Err(SignInError::Other(e)) => Err(e.into()),
        },

        "get_me" => {
            let u = cl.get_me().await?;
            out(json!({
                "id": u.id,
                "first_name": u.first_name,
                "last_name": u.last_name,
                "username": u.username,
                "phone": u.phone,
                "bot": u.bot,
            }))
        }

        "export_session_string" => {
            out(json!({ "session": cl.export_session_string().await? }))
        }

        "save_session" => {
            cl.save_session().await?;
            out(json!({}))
        }

        "sign_out" => out(json!({ "signed_out": cl.sign_out().await? })),

        m if friendly::has(m) => friendly::run(&conn, m, &a).await.and_then(out),

        // Any TL function: "invoke" with {"_": name, ...}, or the function name itself.
        "invoke" => tl_call(&conn, s(&a, "_")?, &a).await,

        other if schema().has_function(other) => tl_call(&conn, other, &a).await,

        other => Err(FgError::new(
            FG_ERR_UNKNOWN_METHOD,
            format!("unknown method \"{other}\""),
        )),
    }
}

fn sent_code(conn: &Conn, outcome: SendCodeOutcome) -> Result<Vec<u8>, FgError> {
    match outcome {
        SendCodeOutcome::CodeRequired(t) => {
            let v = json!({
                "status": "code_required",
                "phone": t.phone,
                "phone_code_hash": t.phone_code_hash,
            });
            *conn.login.lock().unwrap_or_else(|p| p.into_inner()) = Some(t);
            out(v)
        }
        SendCodeOutcome::AlreadyAuthorized(name) => {
            out(json!({ "status": "authorized", "name": name }))
        }
        SendCodeOutcome::PasswordRequired(pt) => password_required(conn, *pt),
    }
}

fn login_token(conn: &Conn, a: &Value) -> Result<LoginToken, FgError> {
    let phone = a.get("phone").and_then(Value::as_str);
    let hash = a.get("phone_code_hash").and_then(Value::as_str);
    if let (Some(phone), Some(hash)) = (phone, hash) {
        return Ok(LoginToken {
            phone: phone.to_owned(),
            phone_code_hash: hash.to_owned(),
        });
    }
    conn.login
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or_else(|| {
            FgError::new(FG_ERR_AUTH, "no pending login; call request_login_code first")
        })
}

fn password_required(conn: &Conn, pt: PasswordToken) -> Result<Vec<u8>, FgError> {
    let hint = pt.hint().map(str::to_owned);
    *conn.pw.lock().unwrap_or_else(|p| p.into_inner()) = Some(pt);
    out(json!({ "status": "password_required", "hint": hint }))
}

async fn refresh_password(conn: &Conn) {
    let req = tl::functions::account::GetPassword {};
    if let Ok(tl::enums::account::Password::Password(p)) = conn.client.invoke(&req).await {
        *conn.pw.lock().unwrap_or_else(|p| p.into_inner()) = Some(PasswordToken { password: p });
    }
}

async fn persist(cl: &Client) {
    let _ = cl.save_session().await;
}

pub(crate) async fn tl_call(conn: &Conn, name: &str, args: &Value) -> Result<Vec<u8>, FgError> {
    let sch = schema();
    let args = &friendly::auto_resolve(conn, name, args).await?;
    let body = sch
        .encode_call(name, args)
        .map_err(|e| FgError::new(FG_ERR_INVALID_ARG, format!("encode {name}: {e}")))?;
    let reply = conn.client.invoke(&RawCall(body)).await?;
    let v = sch
        .decode_reply(name, &reply.0)
        .map_err(|e| FgError::new(FG_ERR_DESERIALIZE, format!("decode {name}: {e}")))?;
    out(v)
}

struct RawCall(Vec<u8>);

impl tl::Serializable for RawCall {
    fn serialize(&self, buf: &mut impl Extend<u8>) {
        buf.extend(self.0.iter().copied());
    }
}

struct RawReply(Vec<u8>);

impl tl::Deserializable for RawReply {
    fn deserialize(buf: tl::deserialize::Buffer) -> tl::deserialize::Result<Self> {
        let mut v = Vec::new();
        buf.read_to_end(&mut v);
        Ok(RawReply(v))
    }
}

impl tl::RemoteCall for RawCall {
    type Return = RawReply;
}

pub async fn invoke_raw(st: Arc<ClientState>, body: Vec<u8>) -> Result<Vec<u8>, FgError> {
    let conn = st.conn()?;
    let r = conn.client.invoke(&RawCall(body)).await?;
    Ok(r.0)
}

/// `Ok(None)` = timeout.
pub async fn next_update(st: Arc<ClientState>, timeout_ms: i64) -> Result<Option<Vec<u8>>, FgError> {
    let conn = st.conn()?;
    let mut stream = conn.updates.lock().await;
    let next = if timeout_ms < 0 {
        stream.next().await
    } else {
        match tokio::time::timeout(Duration::from_millis(timeout_ms as u64), stream.next()).await {
            Ok(v) => v,
            Err(_) => return Ok(None),
        }
    };
    match next {
        Some(u) => Ok(Some(out(update_json::update(&u))?)),
        None => Err(FgError::new(FG_ERR_CLOSED, "client disconnected")),
    }
}

pub fn set_update_pump(st: Arc<ClientState>, cb: Option<PumpCb>) -> Result<(), FgError> {
    if let Some(old) = st.pump.lock().unwrap_or_else(|p| p.into_inner()).take() {
        old.abort();
    }
    let Some((cb, ud)) = cb else {
        return Ok(());
    };
    let conn = st.conn()?;
    let h = rt::runtime().spawn(async move {
        let ud = ud;
        loop {
            let next = {
                let mut s = conn.updates.lock().await;
                s.next().await
            };
            match next {
                Some(u) => {
                    let Ok(j) = out(update_json::update(&u)) else {
                        continue;
                    };
                    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                        cb(ud.0, FG_OK, j.as_ptr(), j.len())
                    }));
                }
                None => {
                    let e = FgError::new(FG_ERR_CLOSED, "client disconnected").to_json();
                    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                        cb(ud.0, FG_ERR_CLOSED, e.as_ptr(), e.len())
                    }));
                    break;
                }
            }
        }
    });
    *st.pump.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    Ok(())
}
