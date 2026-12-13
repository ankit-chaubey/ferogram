//! Status codes and the JSON error type.

use ferogram::InvocationError;

pub const FG_OK: i32 = 0;
pub const FG_TIMEOUT: i32 = 1;

pub const FG_ERR_INVALID_ARG: i32 = -1;
pub const FG_ERR_PANIC: i32 = -2;
pub const FG_ERR_RPC: i32 = -3;
pub const FG_ERR_IO: i32 = -4;
pub const FG_ERR_DESERIALIZE: i32 = -5;
pub const FG_ERR_NOT_CONNECTED: i32 = -6;
pub const FG_ERR_CLOSED: i32 = -7;
pub const FG_ERR_DROPPED: i32 = -8;
pub const FG_ERR_AUTH: i32 = -9;
pub const FG_ERR_ALREADY_INIT: i32 = -10;
pub const FG_ERR_WRONG_THREAD: i32 = -11;
pub const FG_ERR_CONNECT: i32 = -12;
pub const FG_ERR_UNKNOWN_METHOD: i32 = -13;
pub const FG_ERR_PEER: i32 = -14;
pub const FG_ERR_OTHER: i32 = -100;

#[derive(Debug, Clone)]
pub struct FgError {
    pub code: i32,
    pub rpc_code: i32,
    pub message: String,
}

impl FgError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            rpc_code: 0,
            message: message.into(),
        }
    }

    pub fn none() -> Self {
        Self::new(FG_OK, "")
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "code": self.code,
            "rpc_code": self.rpc_code,
            "message": self.message,
        }))
        .unwrap_or_default()
    }
}

impl From<InvocationError> for FgError {
    fn from(e: InvocationError) -> Self {
        let msg = e.to_string();
        match e {
            InvocationError::Rpc(r) => FgError {
                code: FG_ERR_RPC,
                rpc_code: r.code,
                message: msg,
            },
            InvocationError::Io(_) => FgError::new(FG_ERR_IO, msg),
            InvocationError::Deserialize(_) => FgError::new(FG_ERR_DESERIALIZE, msg),
            InvocationError::Dropped => FgError::new(FG_ERR_DROPPED, msg),
            InvocationError::PeerNotCached(_) | InvocationError::StaleHash => {
                FgError::new(FG_ERR_PEER, msg)
            }
            _ => FgError::new(FG_ERR_OTHER, msg),
        }
    }
}
