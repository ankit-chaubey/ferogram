//! One shared tokio runtime for every client in the process.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::runtime::{Builder, Runtime};

use crate::error::*;

static RT: OnceLock<Runtime> = OnceLock::new();
static THREADS: AtomicUsize = AtomicUsize::new(0);

pub fn runtime() -> &'static Runtime {
    RT.get_or_init(|| {
        let n = THREADS.load(Ordering::Relaxed);
        let mut b = Builder::new_multi_thread();
        if n > 0 {
            b.worker_threads(n);
        }
        b.thread_name("ferogram-ffi")
            .enable_all()
            .build()
            .expect("failed to start the ferogram tokio runtime")
    })
}

pub fn init(worker_threads: u32) -> Result<(), FgError> {
    if RT.get().is_some() {
        return Err(FgError::new(
            FG_ERR_ALREADY_INIT,
            "runtime already started; call fg_init before anything else",
        ));
    }
    THREADS.store(worker_threads as usize, Ordering::Relaxed);
    runtime();
    Ok(())
}
