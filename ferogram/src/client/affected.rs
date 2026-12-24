use crate::*;
use ferogram_tl_types::{Cursor, Deserializable};

impl Client {
    pub(crate) async fn drain_history<R>(&self, req: &R) -> Result<(), InvocationError>
    where
        R: tl::RemoteCall<Return = tl::enums::messages::AffectedHistory>,
    {
        loop {
            let body = self.rpc_call_raw(req).await?;
            let mut cur = Cursor::from_slice(&body);
            let tl::enums::messages::AffectedHistory::AffectedHistory(done) =
                tl::enums::messages::AffectedHistory::deserialize(&mut cur)?;
            if done.offset == 0 {
                return Ok(());
            }
        }
    }
}
