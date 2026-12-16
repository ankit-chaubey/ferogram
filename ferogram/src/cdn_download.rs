/*
 * Copyright (c) 2026 Ankit Chaubey <ankitchaubey.dev@gmail.com>
 * https://github.com/ankit-chaubey
 *
 * Project: ferogram
 * Website: https://ferogram.dev
 *
 * Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
 * https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
 * <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your option.
 * This file may not be copied, modified, or distributed except according
 * to those terms.
 */

//! Telegram CDN DC file downloads.
//!
//! Large files can be served from CDN DCs. A CDN download differs from a
//! regular one in these ways, all handled here:
//!
//! 1. **Redirect.** `upload.getFile` with `cdn_supported: true` may answer with
//!    `upload.fileCdnRedirect` (CDN DC id, `file_token`, AES key and IV, and the
//!    first SHA-256 part hashes).
//! 2. **Handshake.** The CDN DC runs its own DH handshake. It is signed with the
//!    CDN public keys from `help.getCdnConfig` (not the built-in keys), uses the
//!    dc-tagged `p_q_inner_data_dc`, and afterwards speaks ordinary encrypted
//!    MTProto. See [`CdnDownloader::connect`].
//! 3. **Init.** The connection starts uninitialised, so the first request is
//!    wrapped in `invokeWithLayer(initConnection(..))`. The device model and
//!    system version are sent as `n/a`, because the CDN is not trusted with
//!    them. Later requests are sent bare, and the wrapper is used again if the
//!    server asks for it.
//! 4. **Encryption.** File bytes are additionally encrypted with AES-256-CTR.
//!    The counter is the last four IV bytes, set to `offset / 16`.
//! 5. **Verification.** Every 128 KB part must match the SHA-256 hash the main
//!    DC supplied, because the CDN is not trusted. Missing hashes are fetched
//!    with `upload.getCdnFileHashes`, and `cdnFileReuploadNeeded` is answered
//!    with `upload.reuploadCdnFile`, both on the **main** DC.
//! 6. **Token refresh.** `FILE_TOKEN_INVALID` and `REQUEST_TOKEN_INVALID` mean
//!    the CDN no longer accepts the token. The download goes back to the main
//!    DC at the current offset, which may redirect again with a fresh token.
//!
//! [`Client::download_file_cdn`] runs the whole flow. [`CdnDownloader`] is the
//! building block if you want to drive it yourself.
//!
//! The regular `download*` / `iter_download` helpers do not use this module:
//! they send `cdn_supported: false`.

use std::collections::HashMap;
use std::sync::Arc;

use ferogram_crypto::aes::{ctr_crypt, ctr_iv_at_offset};
use ferogram_tl_types as tl;
use ferogram_tl_types::{Cursor, Deserializable};

pub use ferogram_connect::CdnKey;

use crate::{
    Client, InvocationError, MtProxyConfig, TransportKind, dc_pool::DcConnection,
    socks5::Socks5Config,
};

/// Chunk size for `upload.getCdnFile`.
///
/// CDN DCs serve fixed 128 KB parts so that the offset to hash mapping used by
/// `upload.getCdnFileHashes` stays consistent. It divides 1 MiB, so a chunk
/// never crosses a megabyte boundary.
pub const CDN_CHUNK_SIZE: i32 = 128 * 1024;

/// How many times one chunk may trigger a reupload or a hash fetch before the
/// download gives up.
const MAX_MAIN_DC_ROUNDTRIPS: u8 = 3;

/// How many times a download may go back to the main DC for a fresh CDN token.
const MAX_TOKEN_REFRESHES: u8 = 3;

/// `upload.getCdnFile` offsets and limits are multiples of this.
const CDN_ALIGN: i64 = 4096;

/// A request may not cross a boundary of this size.
const CDN_WINDOW: i64 = 1024 * 1024;

fn err(msg: impl Into<String>) -> InvocationError {
    InvocationError::Deserialize(msg.into())
}

fn rpc_name_is(e: &InvocationError, names: &[&str]) -> bool {
    matches!(e, InvocationError::Rpc(r) if names.contains(&r.name.as_str()))
}

/// The CDN rejected the file token or the reupload request token.
fn is_token_invalid(e: &InvocationError) -> bool {
    rpc_name_is(e, &["FILE_TOKEN_INVALID", "REQUEST_TOKEN_INVALID"])
}

/// The server has no `initConnection` state for this connection.
fn is_not_inited(e: &InvocationError) -> bool {
    rpc_name_is(e, &["CONNECTION_NOT_INITED", "CONNECTION_LAYER_INVALID"])
}

/// Client identity for the `initConnection` on a CDN connection.
///
/// The device model and system version are always sent as `n/a`.
#[derive(Debug, Clone)]
pub struct CdnInit {
    pub api_id: i32,
    pub app_version: String,
    pub system_lang_code: String,
    pub lang_pack: String,
    pub lang_code: String,
}

impl CdnInit {
    fn wrap(
        &self,
        query: tl::functions::upload::GetCdnFile,
    ) -> tl::functions::InvokeWithLayer<
        tl::functions::InitConnection<tl::functions::upload::GetCdnFile>,
    > {
        tl::functions::InvokeWithLayer {
            layer: tl::LAYER,
            query: tl::functions::InitConnection {
                api_id: self.api_id,
                device_model: "n/a".into(),
                system_version: "n/a".into(),
                app_version: self.app_version.clone(),
                system_lang_code: self.system_lang_code.clone(),
                lang_pack: self.lang_pack.clone(),
                lang_code: self.lang_code.clone(),
                proxy: None,
                params: None,
                query,
            },
        }
    }
}

/// Sends `upload.getCdnFile`. A trait so the download loop can be tested
/// without a network.
trait CdnTransport {
    async fn get_cdn_file(
        &mut self,
        req: &tl::functions::upload::GetCdnFile,
    ) -> Result<tl::enums::upload::CdnFile, InvocationError>;
}

/// A handshaken CDN connection plus its `initConnection` state.
struct LiveCdn {
    conn: DcConnection,
    init: CdnInit,
    inited: bool,
}

impl LiveCdn {
    async fn call_wrapped(
        &mut self,
        req: &tl::functions::upload::GetCdnFile,
    ) -> Result<Vec<u8>, InvocationError> {
        let raw = self
            .conn
            .rpc_call_serializable(&self.init.wrap(req.clone()))
            .await?;
        self.inited = true;
        Ok(raw)
    }
}

impl CdnTransport for LiveCdn {
    async fn get_cdn_file(
        &mut self,
        req: &tl::functions::upload::GetCdnFile,
    ) -> Result<tl::enums::upload::CdnFile, InvocationError> {
        let raw = if self.inited {
            match self.conn.rpc_call(req).await {
                Err(e) if is_not_inited(&e) => {
                    self.inited = false;
                    self.call_wrapped(req).await?
                }
                other => other?,
            }
        } else {
            self.call_wrapped(req).await?
        };
        let mut cur = Cursor::from_slice(&raw);
        Ok(tl::enums::upload::CdnFile::deserialize(&mut cur)?)
    }
}

/// Everything about the file that does not depend on the connection.
struct CdnState {
    file_token: Vec<u8>,
    encryption_key: [u8; 32],
    encryption_iv: [u8; 16],
    /// Known part hashes: part offset to (part length, SHA-256).
    hashes: HashMap<i64, (i32, Vec<u8>)>,
    start_offset: i64,
}

impl CdnState {
    fn add_hashes(&mut self, hashes: Vec<tl::enums::FileHash>) {
        for h in hashes {
            let tl::enums::FileHash::FileHash(h) = h;
            self.hashes.insert(h.offset, (h.limit, h.hash));
        }
    }
}

/// A download session for a single file on a Telegram CDN DC.
pub struct CdnDownloader {
    transport: LiveCdn,
    state: CdnState,
}

/// Result of [`CdnDownloader::download_chunk_raw`].
#[derive(Debug)]
#[non_exhaustive]
pub enum CdnChunkResult {
    /// Decrypted and hash-verified file bytes for this chunk.
    Data(Vec<u8>),
    /// The CDN needs the file reuploaded first. Call `upload.reuploadCdnFile`
    /// on the main DC with this `request_token`, feed the returned hashes to
    /// [`CdnDownloader::add_hashes`], then retry the same chunk.
    ReuploadNeeded(Vec<u8>),
    /// No hash is known for the part starting at this offset. Call
    /// `upload.getCdnFileHashes` on the main DC for it, feed the result to
    /// [`CdnDownloader::add_hashes`], then retry the same chunk.
    HashesNeeded(i64),
}

/// A request the CDN download loop needs the **main** DC to answer.
#[derive(Debug, Clone)]
pub enum MainDcRequest {
    /// `upload.reuploadCdnFile` with this `request_token`.
    Reupload { request_token: Vec<u8> },
    /// `upload.getCdnFileHashes` starting at this offset.
    Hashes { offset: i64 },
}

/// How [`CdnDownloader::download_into`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CdnOutcome {
    /// The whole file is in the output buffer.
    Complete,
    /// The CDN stopped accepting the token. The buffer holds the file up to
    /// `next_offset`; ask the main DC for the rest with `upload.getFile`, which
    /// may redirect again with a fresh token.
    TokenInvalid { next_offset: i64 },
}

impl CdnDownloader {
    /// Wrap an already-open, handshaken CDN connection (see
    /// [`DcConnection::connect_cdn`]).
    pub fn new(
        conn: DcConnection,
        init: CdnInit,
        file_token: Vec<u8>,
        encryption_key: [u8; 32],
        encryption_iv: [u8; 16],
        file_hashes: Vec<tl::enums::FileHash>,
    ) -> Self {
        let mut state = CdnState {
            file_token,
            encryption_key,
            encryption_iv,
            hashes: HashMap::new(),
            start_offset: 0,
        };
        state.add_hashes(file_hashes);
        Self {
            transport: LiveCdn {
                conn,
                init,
                inited: false,
            },
            state,
        }
    }

    /// Connect to the CDN DC at `cdn_dc_addr` (`"ip:port"`), run the CDN
    /// handshake with `cdn_keys` (from `help.getCdnConfig`), and return a ready
    /// downloader. `file_hashes` come from the `fileCdnRedirect`.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect(
        cdn_dc_addr: &str,
        cdn_dc_id: i16,
        init: CdnInit,
        file_token: Vec<u8>,
        encryption_key: [u8; 32],
        encryption_iv: [u8; 16],
        file_hashes: Vec<tl::enums::FileHash>,
        cdn_keys: &[CdnKey],
        socks5: Option<&Socks5Config>,
        mtproxy: Option<&MtProxyConfig>,
    ) -> Result<Self, InvocationError> {
        tracing::debug!("[cdn] Connecting to CDN DC{cdn_dc_id} at {cdn_dc_addr}");
        let conn = DcConnection::connect_cdn(
            cdn_dc_addr,
            socks5,
            mtproxy,
            &TransportKind::Obfuscated { secret: None },
            cdn_dc_id,
            cdn_keys,
        )
        .await?;
        Ok(Self::new(
            conn,
            init,
            file_token,
            encryption_key,
            encryption_iv,
            file_hashes,
        ))
    }

    /// Start [`Self::download_all`] and friends at `offset` instead of 0. The
    /// offset must be a multiple of [`CDN_CHUNK_SIZE`].
    pub fn start_at(mut self, offset: i64) -> Self {
        self.state.start_offset = offset;
        self
    }

    /// The opaque `file_token` this downloader was created with.
    pub fn file_token(&self) -> &[u8] {
        &self.state.file_token
    }

    /// Register part hashes (from the redirect, `upload.getCdnFileHashes` or
    /// `upload.reuploadCdnFile`).
    pub fn add_hashes(&mut self, hashes: Vec<tl::enums::FileHash>) {
        self.state.add_hashes(hashes);
    }

    /// Download one chunk at `byte_offset` with `limit` bytes, decrypt it and
    /// verify it against the part hashes.
    ///
    /// `byte_offset` must be a multiple of 4096 and `limit` a multiple of 4096
    /// that divides 1 MiB, so the request stays inside one megabyte.
    pub async fn download_chunk_raw(
        &mut self,
        byte_offset: i64,
        limit: i32,
    ) -> Result<CdnChunkResult, InvocationError> {
        fetch_chunk(&self.state, &mut self.transport, byte_offset, limit).await
    }

    /// Download the whole file when no main-DC help is expected. Fails if the
    /// CDN asks for a reupload or if a part has no known hash; use
    /// [`Self::download_all_with_main_dc`] for the general case.
    pub async fn download_all(
        &mut self,
        total_size: Option<i64>,
    ) -> Result<Vec<u8>, InvocationError> {
        self.download_all_with_main_dc(total_size, |req| async move {
            Err(err(format!(
                "CDN needs the main DC ({req:?}); use download_all_with_main_dc"
            )))
        })
        .await
    }

    /// Download the whole file, delegating reuploads and missing hashes to
    /// `main_dc`.
    ///
    /// `main_dc` must perform the request on the **main** DC and return the
    /// `FileHash` list from the answer (use [`fetch_cdn_hashes`] and
    /// [`reupload_cdn_file`]). Fails if the CDN stops accepting the token; use
    /// [`Self::download_into`] to handle that.
    pub async fn download_all_with_main_dc<F, Fut>(
        &mut self,
        total_size: Option<i64>,
        mut main_dc: F,
    ) -> Result<Vec<u8>, InvocationError>
    where
        F: FnMut(MainDcRequest) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<tl::enums::FileHash>, InvocationError>>,
    {
        let mut out = total_size
            .map(|s| Vec::with_capacity(s.max(0) as usize))
            .unwrap_or_default();
        match self
            .download_into(&mut out, total_size, &mut main_dc)
            .await?
        {
            CdnOutcome::Complete => Ok(out),
            CdnOutcome::TokenInvalid { next_offset } => Err(err(format!(
                "CDN token no longer valid at offset {next_offset}; continue on the main DC"
            ))),
        }
    }

    /// Like [`Self::download_all_with_main_dc`], but appends to `out` and
    /// reports an expired CDN token as [`CdnOutcome::TokenInvalid`] instead of
    /// an error, so the caller can continue on the main DC.
    pub async fn download_into<F, Fut>(
        &mut self,
        out: &mut Vec<u8>,
        total_size: Option<i64>,
        main_dc: &mut F,
    ) -> Result<CdnOutcome, InvocationError>
    where
        F: FnMut(MainDcRequest) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<tl::enums::FileHash>, InvocationError>>,
    {
        drive(
            &mut self.state,
            &mut self.transport,
            out,
            total_size,
            main_dc,
        )
        .await
    }
}

/// Reject requests the CDN would refuse: offset and limit are multiples of
/// 4096, the limit divides 1 MiB, and the request stays inside one megabyte.
fn check_request_shape(offset: i64, limit: i32) -> Result<(), InvocationError> {
    let limit = i64::from(limit);
    let ok = offset >= 0
        && offset % CDN_ALIGN == 0
        && limit > 0
        && limit % CDN_ALIGN == 0
        && CDN_WINDOW % limit == 0
        && offset % CDN_WINDOW + limit <= CDN_WINDOW;
    if ok {
        Ok(())
    } else {
        Err(err(format!(
            "invalid CDN request: offset {offset}, limit {limit}"
        )))
    }
}

async fn fetch_chunk<T: CdnTransport>(
    st: &CdnState,
    transport: &mut T,
    byte_offset: i64,
    limit: i32,
) -> Result<CdnChunkResult, InvocationError> {
    check_request_shape(byte_offset, limit)?;
    let req = tl::functions::upload::GetCdnFile {
        file_token: st.file_token.clone(),
        offset: byte_offset,
        limit,
    };
    match transport.get_cdn_file(&req).await? {
        tl::enums::upload::CdnFile::CdnFile(f) => {
            let mut bytes = f.bytes;
            let iv = ctr_iv_at_offset(&st.encryption_iv, byte_offset as u64);
            ctr_crypt(&mut bytes, &st.encryption_key, &iv);
            match verify_parts(&st.hashes, byte_offset, limit, &bytes)? {
                None => Ok(CdnChunkResult::Data(bytes)),
                Some(missing) => Ok(CdnChunkResult::HashesNeeded(missing)),
            }
        }
        tl::enums::upload::CdnFile::ReuploadNeeded(r) => {
            Ok(CdnChunkResult::ReuploadNeeded(r.request_token))
        }
    }
}

/// The download loop shared by every entry point.
async fn drive<T, F, Fut>(
    st: &mut CdnState,
    transport: &mut T,
    out: &mut Vec<u8>,
    total_size: Option<i64>,
    main_dc: &mut F,
) -> Result<CdnOutcome, InvocationError>
where
    T: CdnTransport,
    F: FnMut(MainDcRequest) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<tl::enums::FileHash>, InvocationError>>,
{
    let mut offset = st.start_offset;
    let mut trips = 0u8;
    loop {
        let step = match fetch_chunk(st, transport, offset, CDN_CHUNK_SIZE).await {
            Ok(step) => step,
            Err(e) if is_token_invalid(&e) => {
                return Ok(CdnOutcome::TokenInvalid {
                    next_offset: offset,
                });
            }
            Err(e) => return Err(e),
        };
        let request = match step {
            CdnChunkResult::Data(chunk) => {
                trips = 0;
                if chunk.is_empty() {
                    return Ok(CdnOutcome::Complete);
                }
                let len = chunk.len() as i64;
                out.extend_from_slice(&chunk);
                offset += len;
                if total_size.is_some_and(|t| offset >= t) || len < CDN_CHUNK_SIZE as i64 {
                    return Ok(CdnOutcome::Complete);
                }
                continue;
            }
            CdnChunkResult::ReuploadNeeded(request_token) => {
                tracing::debug!("[cdn] cdnFileReuploadNeeded at {offset}");
                if trips >= MAX_MAIN_DC_ROUNDTRIPS {
                    return Err(err("CDN kept asking for reupload"));
                }
                MainDcRequest::Reupload { request_token }
            }
            CdnChunkResult::HashesNeeded(at) => {
                tracing::debug!("[cdn] fetching part hashes from {at}");
                if trips >= MAX_MAIN_DC_ROUNDTRIPS {
                    return Err(err(format!("no CDN hash available for offset {at}")));
                }
                MainDcRequest::Hashes { offset: at }
            }
        };
        trips += 1;
        match main_dc(request).await {
            Ok(hashes) => st.add_hashes(hashes),
            Err(e) if is_token_invalid(&e) => {
                return Ok(CdnOutcome::TokenInvalid {
                    next_offset: offset,
                });
            }
            Err(e) => return Err(e),
        }
    }
}

/// Check `data` (the decrypted bytes starting at `offset`, answering a request
/// for `requested` bytes) against the known part hashes. `Ok(None)` means
/// verified; `Ok(Some(o))` means the part starting at offset `o` has no hash
/// yet.
///
/// The hash of the final part covers only the bytes that exist, so a response
/// shorter than requested may end inside a part. That tail is hashed as is. A
/// full-size response that cuts a part is refused.
fn verify_parts(
    hashes: &HashMap<i64, (i32, Vec<u8>)>,
    offset: i64,
    requested: i32,
    data: &[u8],
) -> Result<Option<i64>, InvocationError> {
    let end = offset + data.len() as i64;
    let short = (data.len() as i64) < i64::from(requested);
    let mut pos = offset;
    while pos < end {
        let Some((limit, expected)) = hashes.get(&pos) else {
            return Ok(Some(pos));
        };
        if *limit <= 0 {
            return Err(err(format!("CDN hash part at {pos} has length {limit}")));
        }
        let part_end = pos + i64::from(*limit);
        let covered_end = if part_end <= end {
            part_end
        } else if short {
            end
        } else {
            return Err(err(format!(
                "CDN chunk at {offset} does not line up with the hash part at {pos} \
                 (part length {limit}, chunk ends at {end})"
            )));
        };
        let from = (pos - offset) as usize;
        let to = (covered_end - offset) as usize;
        let actual = ferogram_crypto::sha256!(&data[from..to]);
        if actual.as_slice() != expected.as_slice() {
            return Err(err(format!(
                "CDN hash mismatch for the part at offset {pos}"
            )));
        }
        pos = covered_end;
    }
    Ok(None)
}

/// `upload.getCdnFileHashes` on the main DC connection `main`.
pub async fn fetch_cdn_hashes(
    main: &mut DcConnection,
    file_token: &[u8],
    offset: i64,
) -> Result<Vec<tl::enums::FileHash>, InvocationError> {
    let raw = main
        .rpc_call(&tl::functions::upload::GetCdnFileHashes {
            file_token: file_token.to_vec(),
            offset,
        })
        .await?;
    let mut cur = Cursor::from_slice(&raw);
    Vec::<tl::enums::FileHash>::deserialize(&mut cur).map_err(Into::into)
}

/// `upload.reuploadCdnFile` on the main DC connection `main`.
pub async fn reupload_cdn_file(
    main: &mut DcConnection,
    file_token: &[u8],
    request_token: Vec<u8>,
) -> Result<Vec<tl::enums::FileHash>, InvocationError> {
    let raw = main
        .rpc_call(&tl::functions::upload::ReuploadCdnFile {
            file_token: file_token.to_vec(),
            request_token,
        })
        .await?;
    let mut cur = Cursor::from_slice(&raw);
    Vec::<tl::enums::FileHash>::deserialize(&mut cur).map_err(Into::into)
}

impl Client {
    /// Fetch the CDN public keys for `cdn_dc_id` (`help.getCdnConfig`).
    ///
    /// Keys that fail to parse are skipped.
    pub async fn cdn_public_keys(&self, cdn_dc_id: i32) -> Result<Vec<CdnKey>, InvocationError> {
        let tl::enums::CdnConfig::CdnConfig(cfg) =
            self.invoke(&tl::functions::help::GetCdnConfig {}).await?;
        Ok(cfg
            .public_keys
            .into_iter()
            .filter_map(|k| {
                let tl::enums::CdnPublicKey::CdnPublicKey(k) = k;
                (k.dc_id == cdn_dc_id)
                    .then(|| CdnKey::from_pem(&k.public_key))
                    .flatten()
            })
            .collect())
    }

    async fn cdn_dc_addr(&self, dc_id: i32) -> Option<String> {
        self.inner
            .media_dc_options
            .lock()
            .await
            .get(&dc_id)
            .filter(|e| e.flags.contains(crate::DcFlags::CDN))
            .map(|e| e.addr.clone())
    }

    fn cdn_init(&self) -> CdnInit {
        CdnInit {
            api_id: self.inner.api_id,
            app_version: self.inner.app_version.clone(),
            system_lang_code: self.inner.system_lang_code.clone(),
            lang_pack: self.inner.lang_pack.clone(),
            lang_code: self.inner.lang_code.clone(),
        }
    }

    /// Download a whole file into memory, following CDN redirects.
    ///
    /// Sends `upload.getFile` with `cdn_supported: true` to `dc_id` (the DC that
    /// owns the file). If Telegram answers with the file itself the download
    /// continues on that DC; if it answers with a CDN redirect, the file is
    /// fetched from the CDN DC, decrypted and verified part by part against the
    /// SHA-256 hashes the main DC supplies. If the CDN stops accepting its
    /// token, the download continues on the main DC from the current offset.
    ///
    /// The regular `download*` helpers do not use the CDN; use this when you
    /// want to.
    pub async fn download_file_cdn(
        &self,
        location: tl::enums::InputFileLocation,
        dc_id: i32,
    ) -> Result<Vec<u8>, InvocationError> {
        let main = Arc::new(tokio::sync::Mutex::new(self.open_worker_conn(dc_id).await?));
        let mut req = tl::functions::upload::GetFile {
            precise: true,
            cdn_supported: true,
            location,
            offset: 0,
            limit: CDN_CHUNK_SIZE,
        };
        let mut out: Vec<u8> = Vec::new();
        let mut migrations = 0u8;
        let mut refreshes = 0u8;
        loop {
            let answer = main.lock().await.rpc_call(&req).await;
            let raw = match answer {
                Ok(r) => r,
                Err(InvocationError::Rpc(ref rpc)) if rpc.code == 303 && migrations < 3 => {
                    migrations += 1;
                    let dc = rpc.value.unwrap_or(1) as i32;
                    *main.lock().await = self.open_worker_conn(dc).await?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let mut cur = Cursor::from_slice(&raw);
            match tl::enums::upload::File::deserialize(&mut cur)? {
                tl::enums::upload::File::File(f) => {
                    let n = f.bytes.len();
                    out.extend_from_slice(&f.bytes);
                    if n == 0 || (n as i32) < req.limit {
                        return Ok(out);
                    }
                    req.offset += n as i64;
                }
                tl::enums::upload::File::CdnRedirect(r) => {
                    match self.download_cdn_redirect(&main, r, &mut out).await? {
                        CdnOutcome::Complete => return Ok(out),
                        CdnOutcome::TokenInvalid { next_offset } => {
                            refreshes += 1;
                            if refreshes > MAX_TOKEN_REFRESHES {
                                return Err(err("CDN token kept expiring"));
                            }
                            tracing::debug!(
                                "[cdn] token no longer valid, continuing on the main DC at {next_offset}"
                            );
                            req.offset = next_offset;
                        }
                    }
                }
            }
        }
    }

    /// Download the rest of the file from the CDN named by `redirect`, appending
    /// to `out`. `out` must hold the file up to the redirect's offset.
    async fn download_cdn_redirect(
        &self,
        main: &Arc<tokio::sync::Mutex<DcConnection>>,
        redirect: tl::types::upload::FileCdnRedirect,
        out: &mut Vec<u8>,
    ) -> Result<CdnOutcome, InvocationError> {
        let tl::types::upload::FileCdnRedirect {
            dc_id: cdn_dc,
            file_token,
            encryption_key,
            encryption_iv,
            file_hashes,
        } = redirect;
        let key: [u8; 32] = encryption_key
            .try_into()
            .map_err(|_| err("fileCdnRedirect: encryption_key is not 32 bytes"))?;
        let iv: [u8; 16] = encryption_iv
            .try_into()
            .map_err(|_| err("fileCdnRedirect: encryption_iv is not 16 bytes"))?;
        let addr = self
            .cdn_dc_addr(cdn_dc)
            .await
            .ok_or_else(|| err(format!("no address known for CDN DC{cdn_dc}")))?;
        let keys = self.cdn_public_keys(cdn_dc).await?;
        if keys.is_empty() {
            return Err(err(format!(
                "help.getCdnConfig has no usable key for DC{cdn_dc}"
            )));
        }
        let mut dl = CdnDownloader::connect(
            &addr,
            cdn_dc as i16,
            self.cdn_init(),
            file_token.clone(),
            key,
            iv,
            file_hashes,
            &keys,
            self.inner.socks5.as_ref(),
            self.inner.mtproxy.as_ref(),
        )
        .await?
        .start_at(out.len() as i64);

        let main = Arc::clone(main);
        let mut main_dc = move |req| {
            let main = Arc::clone(&main);
            let token = file_token.clone();
            async move {
                let mut conn = main.lock().await;
                match req {
                    MainDcRequest::Reupload { request_token } => {
                        reupload_cdn_file(&mut conn, &token, request_token).await
                    }
                    MainDcRequest::Hashes { offset } => {
                        fetch_cdn_hashes(&mut conn, &token, offset).await
                    }
                }
            }
        };
        dl.download_into(out, None, &mut main_dc).await
    }
}

// Plain (unencrypted) TL serialization helpers, kept for callers that build
// their own requests. A CDN connection is encrypted, so for normal use prefer
// `tl::functions::upload::GetCdnFile` with `DcConnection::rpc_call`.

/// Serialize `upload.getCdnFile#395f69da`.
pub fn serialize_get_cdn_file(file_token: &[u8], offset: i64, limit: i32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x395f69da_u32.to_le_bytes());
    tl_write_bytes(&mut out, file_token);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&limit.to_le_bytes());
    out
}

/// Serialize `upload.reuploadCdnFile#9b2754a8`.
pub fn serialize_reupload_cdn_file(file_token: &[u8], request_token: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x9b2754a8_u32.to_le_bytes());
    tl_write_bytes(&mut out, file_token);
    tl_write_bytes(&mut out, request_token);
    out
}

fn tl_write_bytes(out: &mut Vec<u8>, data: &[u8]) {
    let len = data.len();
    if len < 254 {
        out.push(len as u8);
        out.extend_from_slice(data);
        let pad = (4 - (1 + len) % 4) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    } else {
        out.push(0xfe);
        out.push((len & 0xff) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push(((len >> 16) & 0xff) as u8);
        out.extend_from_slice(data);
        let pad = (4 - (4 + len) % 4) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(parts: &[(i64, &[u8])]) -> HashMap<i64, (i32, Vec<u8>)> {
        parts
            .iter()
            .map(|(off, data)| {
                (
                    *off,
                    (data.len() as i32, ferogram_crypto::sha256!(*data).to_vec()),
                )
            })
            .collect()
    }

    fn rpc(name: &str) -> InvocationError {
        InvocationError::Rpc(crate::RpcError {
            code: 400,
            name: name.into(),
            value: None,
        })
    }

    // verify_parts

    #[test]
    fn verify_accepts_matching_parts() {
        let a = vec![1u8; 8];
        let b = vec![2u8; 8];
        let hashes = table(&[(0, &a), (8, &b)]);
        let mut data = a.clone();
        data.extend_from_slice(&b);
        assert_eq!(verify_parts(&hashes, 0, 16, &data).unwrap(), None);
        assert_eq!(verify_parts(&hashes, 8, 8, &b).unwrap(), None);
    }

    #[test]
    fn verify_rejects_tampered_data() {
        let a = vec![1u8; 8];
        let hashes = table(&[(0, &a)]);
        let mut bad = a.clone();
        bad[3] ^= 1;
        let e = verify_parts(&hashes, 0, 8, &bad).unwrap_err();
        assert!(e.to_string().contains("hash mismatch"), "{e}");
    }

    #[test]
    fn verify_reports_missing_hash_offset() {
        let a = vec![1u8; 8];
        let hashes = table(&[(0, &a)]);
        let mut data = a.clone();
        data.extend_from_slice(&[9u8; 8]);
        assert_eq!(verify_parts(&hashes, 0, 16, &data).unwrap(), Some(8));
        assert_eq!(
            verify_parts(&HashMap::new(), 0, 16, &data).unwrap(),
            Some(0)
        );
    }

    #[test]
    fn verify_refuses_a_full_chunk_that_cuts_a_part() {
        let a = vec![1u8; 8];
        let hashes = table(&[(0, &a)]);
        // 4 bytes were requested and 4 came back, but the hash part is 8 long.
        assert!(verify_parts(&hashes, 0, 4, &a[..4]).is_err());
    }

    #[test]
    fn verify_hashes_a_short_final_part_as_received() {
        // The last part is 5 bytes, but the hash entry keeps the nominal
        // length of 8. A short response is the end of the file.
        let tail = vec![4u8; 5];
        let mut hashes = HashMap::new();
        hashes.insert(0i64, (8i32, ferogram_crypto::sha256!(&tail).to_vec()));
        assert_eq!(verify_parts(&hashes, 0, 8, &tail).unwrap(), None);
        // The same tail with a wrong hash is still refused.
        let mut bad = tail.clone();
        bad[0] ^= 1;
        assert!(verify_parts(&hashes, 0, 8, &bad).is_err());
    }

    #[test]
    fn verify_accepts_a_short_final_part_with_its_real_length() {
        let tail = vec![4u8; 5];
        let hashes = table(&[(0, &tail)]);
        assert_eq!(verify_parts(&hashes, 0, 8, &tail).unwrap(), None);
    }

    #[test]
    fn verify_rejects_zero_length_part() {
        let mut hashes = HashMap::new();
        hashes.insert(0i64, (0i32, vec![0u8; 32]));
        assert!(verify_parts(&hashes, 0, 4, &[1, 2, 3, 4]).is_err());
    }

    // request shape

    #[test]
    fn request_shape_follows_the_cdn_rules() {
        assert!(check_request_shape(0, CDN_CHUNK_SIZE).is_ok());
        assert!(check_request_shape(CDN_WINDOW, CDN_CHUNK_SIZE).is_ok());
        assert!(check_request_shape(7 * CDN_CHUNK_SIZE as i64, CDN_CHUNK_SIZE).is_ok());
        // offset not a multiple of 4096
        assert!(check_request_shape(100, 4096).is_err());
        // limit does not divide 1 MiB
        assert!(check_request_shape(0, 3 * 4096).is_err());
        // limit not a multiple of 4096
        assert!(check_request_shape(0, 5000).is_err());
        // crosses a megabyte boundary
        assert!(check_request_shape(CDN_WINDOW - 4096, CDN_CHUNK_SIZE).is_err());
        assert!(check_request_shape(-4096, 4096).is_err());
    }

    // error classes

    #[test]
    fn error_classes() {
        assert!(is_token_invalid(&rpc("FILE_TOKEN_INVALID")));
        assert!(is_token_invalid(&rpc("REQUEST_TOKEN_INVALID")));
        assert!(!is_token_invalid(&rpc("FLOOD_WAIT")));
        assert!(is_not_inited(&rpc("CONNECTION_NOT_INITED")));
        assert!(is_not_inited(&rpc("CONNECTION_LAYER_INVALID")));
        assert!(!is_not_inited(&rpc("FILE_TOKEN_INVALID")));
    }

    // initConnection wrapper

    #[test]
    fn init_wrapper_hides_the_device() {
        use ferogram_tl_types::Serializable;
        let init = CdnInit {
            api_id: 7,
            app_version: "1.2.3".into(),
            system_lang_code: "en".into(),
            lang_pack: "".into(),
            lang_code: "en".into(),
        };
        let req = tl::functions::upload::GetCdnFile {
            file_token: vec![1, 2, 3],
            offset: 0,
            limit: 4096,
        };
        let wrapped = init.wrap(req.clone());
        assert_eq!(wrapped.layer, tl::LAYER);
        assert_eq!(wrapped.query.api_id, 7);
        assert_eq!(wrapped.query.device_model, "n/a");
        assert_eq!(wrapped.query.system_version, "n/a");
        assert_eq!(wrapped.query.app_version, "1.2.3");
        assert_eq!(wrapped.query.query, req);
        // invokeWithLayer#da9b0d0d
        assert_eq!(wrapped.to_bytes()[..4], 0xda9b0d0d_u32.to_le_bytes());
    }

    // the download loop, against a scripted CDN

    /// A CDN serving one encrypted file.
    struct MockCdn {
        cipher_at: Box<dyn Fn(i64, i32) -> Vec<u8>>,
        /// `(offset, error)`: fail the first request at `offset` with `error`.
        fail_once: Vec<(i64, &'static str)>,
        /// Offsets at which the first request answers `cdnFileReuploadNeeded`.
        reupload_once: Vec<i64>,
        requests: Vec<i64>,
    }

    impl CdnTransport for MockCdn {
        async fn get_cdn_file(
            &mut self,
            req: &tl::functions::upload::GetCdnFile,
        ) -> Result<tl::enums::upload::CdnFile, InvocationError> {
            self.requests.push(req.offset);
            if let Some(i) = self.fail_once.iter().position(|(o, _)| *o == req.offset) {
                let (_, name) = self.fail_once.remove(i);
                return Err(rpc(name));
            }
            if let Some(i) = self.reupload_once.iter().position(|o| *o == req.offset) {
                self.reupload_once.remove(i);
                return Ok(tl::enums::upload::CdnFile::ReuploadNeeded(
                    tl::types::upload::CdnFileReuploadNeeded {
                        request_token: vec![0xAB],
                    },
                ));
            }
            Ok(tl::enums::upload::CdnFile::CdnFile(
                tl::types::upload::CdnFile {
                    bytes: (self.cipher_at)(req.offset, req.limit),
                },
            ))
        }
    }

    const KEY: [u8; 32] = [0x42; 32];
    // A non-zero tail, so the test fails if the counter is added instead of set.
    const IV: [u8; 16] = [0x11; 16];

    fn plaintext(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn encrypt_at(plain: &[u8], offset: i64, limit: i32) -> Vec<u8> {
        let from = (offset as usize).min(plain.len());
        let to = (from + limit as usize).min(plain.len());
        let mut bytes = plain[from..to].to_vec();
        let iv = ctr_iv_at_offset(&IV, offset as u64);
        ctr_crypt(&mut bytes, &KEY, &iv);
        bytes
    }

    fn hashes_for(plain: &[u8], nominal_tail: bool) -> Vec<tl::enums::FileHash> {
        let part = CDN_CHUNK_SIZE as usize;
        plain
            .chunks(part)
            .enumerate()
            .map(|(i, c)| {
                tl::enums::FileHash::FileHash(tl::types::FileHash {
                    offset: (i * part) as i64,
                    limit: if nominal_tail {
                        part as i32
                    } else {
                        c.len() as i32
                    },
                    hash: ferogram_crypto::sha256!(c).to_vec(),
                })
            })
            .collect()
    }

    fn state(plain: &[u8], hashes: Vec<tl::enums::FileHash>) -> (CdnState, MockCdn) {
        let mut st = CdnState {
            file_token: vec![9],
            encryption_key: KEY,
            encryption_iv: IV,
            hashes: HashMap::new(),
            start_offset: 0,
        };
        st.add_hashes(hashes);
        let owned = plain.to_vec();
        let cdn = MockCdn {
            cipher_at: Box::new(move |o, l| encrypt_at(&owned, o, l)),
            fail_once: Vec::new(),
            reupload_once: Vec::new(),
            requests: Vec::new(),
        };
        (st, cdn)
    }

    type Hashes = Vec<tl::enums::FileHash>;

    fn no_main_dc()
    -> impl FnMut(MainDcRequest) -> std::future::Ready<Result<Hashes, InvocationError>> {
        |req| std::future::ready(Err(err(format!("unexpected main DC request {req:?}"))))
    }

    #[tokio::test]
    async fn downloads_and_verifies_a_file_with_a_short_tail() {
        // Two full parts and a short one.
        let plain = plaintext(2 * CDN_CHUNK_SIZE as usize + 37_856);
        for nominal_tail in [true, false] {
            let (mut st, mut cdn) = state(&plain, hashes_for(&plain, nominal_tail));
            let mut out = Vec::new();
            let r = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
                .await
                .unwrap();
            assert_eq!(r, CdnOutcome::Complete);
            assert_eq!(out, plain, "nominal_tail = {nominal_tail}");
        }
    }

    #[tokio::test]
    async fn downloads_a_file_that_ends_on_a_part_boundary() {
        let plain = plaintext(2 * CDN_CHUNK_SIZE as usize);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        let mut out = Vec::new();
        let r = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap();
        assert_eq!(r, CdnOutcome::Complete);
        assert_eq!(out, plain);
        // The empty answer past the end is what stops the loop.
        assert_eq!(cdn.requests.last(), Some(&(2 * CDN_CHUNK_SIZE as i64)));
    }

    #[tokio::test]
    async fn stops_at_the_known_size_without_an_extra_request() {
        let plain = plaintext(2 * CDN_CHUNK_SIZE as usize);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        let mut out = Vec::new();
        drive(
            &mut st,
            &mut cdn,
            &mut out,
            Some(plain.len() as i64),
            &mut no_main_dc(),
        )
        .await
        .unwrap();
        assert_eq!(cdn.requests.len(), 2);
    }

    #[tokio::test]
    async fn rejects_tampered_cdn_data() {
        let plain = plaintext(CDN_CHUNK_SIZE as usize + 100);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        let honest = std::mem::replace(&mut cdn.cipher_at, Box::new(|_, _| Vec::new()));
        cdn.cipher_at = Box::new(move |o, l| {
            let mut b = honest(o, l);
            if o == 0 {
                b[10] ^= 1;
            }
            b
        });
        let mut out = Vec::new();
        let e = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("hash mismatch"), "{e}");
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn fetches_missing_hashes_from_the_main_dc() {
        let plain = plaintext(CDN_CHUNK_SIZE as usize + 500);
        let all = hashes_for(&plain, true);
        // The redirect only carried the first part's hash.
        let (mut st, mut cdn) = state(&plain, all[..1].to_vec());
        let rest = all[1..].to_vec();
        let asked = std::cell::RefCell::new(Vec::new());
        let mut main_dc = |req: MainDcRequest| {
            asked.borrow_mut().push(req.clone());
            std::future::ready(Ok(rest.clone()))
        };
        let mut out = Vec::new();
        let r = drive(&mut st, &mut cdn, &mut out, None, &mut main_dc)
            .await
            .unwrap();
        assert_eq!(r, CdnOutcome::Complete);
        assert_eq!(out, plain);
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 1);
        assert!(matches!(
            asked[0],
            MainDcRequest::Hashes { offset } if offset == CDN_CHUNK_SIZE as i64
        ));
    }

    #[tokio::test]
    async fn answers_reupload_needed_and_uses_the_new_hashes() {
        let plain = plaintext(CDN_CHUNK_SIZE as usize + 500);
        let all = hashes_for(&plain, true);
        let (mut st, mut cdn) = state(&plain, Vec::new());
        cdn.reupload_once.push(0);
        let mut main_dc = |req: MainDcRequest| {
            assert!(matches!(
                req,
                MainDcRequest::Reupload { ref request_token } if request_token == &[0xAB]
            ));
            std::future::ready(Ok(all.clone()))
        };
        let mut out = Vec::new();
        drive(&mut st, &mut cdn, &mut out, None, &mut main_dc)
            .await
            .unwrap();
        assert_eq!(out, plain);
        // Offset 0 was asked twice: once refused, once served.
        assert_eq!(cdn.requests.iter().filter(|o| **o == 0).count(), 2);
    }

    #[tokio::test]
    async fn gives_up_when_the_cdn_keeps_asking_for_a_reupload() {
        let plain = plaintext(1000);
        let (mut st, mut cdn) = state(&plain, Vec::new());
        cdn.reupload_once = vec![0; 10];
        let mut main_dc = |_| std::future::ready(Ok(Vec::new()));
        let mut out = Vec::new();
        let e = drive(&mut st, &mut cdn, &mut out, None, &mut main_dc)
            .await
            .unwrap_err();
        assert!(e.to_string().contains("reupload"), "{e}");
    }

    #[tokio::test]
    async fn expired_token_hands_the_offset_back_to_the_caller() {
        let plain = plaintext(3 * CDN_CHUNK_SIZE as usize);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        cdn.fail_once
            .push((CDN_CHUNK_SIZE as i64, "FILE_TOKEN_INVALID"));
        let mut out = Vec::new();
        let r = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap();
        assert_eq!(
            r,
            CdnOutcome::TokenInvalid {
                next_offset: CDN_CHUNK_SIZE as i64
            }
        );
        assert_eq!(out, plain[..CDN_CHUNK_SIZE as usize]);

        // The caller goes back to the main DC and resumes on a new session.
        st.start_offset = r_offset(&r);
        let r = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap();
        assert_eq!(r, CdnOutcome::Complete);
        assert_eq!(out, plain);
    }

    fn r_offset(r: &CdnOutcome) -> i64 {
        match r {
            CdnOutcome::TokenInvalid { next_offset } => *next_offset,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_expired_request_token_on_the_main_dc_is_also_a_refresh() {
        let plain = plaintext(1000);
        let (mut st, mut cdn) = state(&plain, Vec::new());
        cdn.reupload_once.push(0);
        let mut main_dc = |_| std::future::ready(Err::<Hashes, _>(rpc("REQUEST_TOKEN_INVALID")));
        let mut out = Vec::new();
        let r = drive(&mut st, &mut cdn, &mut out, None, &mut main_dc)
            .await
            .unwrap();
        assert_eq!(r, CdnOutcome::TokenInvalid { next_offset: 0 });
    }

    #[tokio::test]
    async fn other_cdn_errors_are_returned() {
        let plain = plaintext(1000);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        cdn.fail_once.push((0, "FLOOD_WAIT"));
        let mut out = Vec::new();
        let e = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap_err();
        assert!(matches!(e, InvocationError::Rpc(_)));
    }

    #[tokio::test]
    async fn resumes_at_a_chunk_boundary() {
        let plain = plaintext(3 * CDN_CHUNK_SIZE as usize + 10);
        let (mut st, mut cdn) = state(&plain, hashes_for(&plain, true));
        st.start_offset = 2 * CDN_CHUNK_SIZE as i64;
        let mut out = Vec::new();
        drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap();
        assert_eq!(out, plain[2 * CDN_CHUNK_SIZE as usize..]);
    }

    #[tokio::test]
    async fn refuses_an_unaligned_start() {
        let plain = plaintext(1000);
        let (mut st, mut cdn) = state(&plain, Vec::new());
        st.start_offset = 100;
        let mut out = Vec::new();
        let e = drive(&mut st, &mut cdn, &mut out, None, &mut no_main_dc())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("invalid CDN request"), "{e}");
        assert!(cdn.requests.is_empty());
    }

    // TL helpers

    #[test]
    fn tl_bytes_pads_to_four() {
        let mut out = Vec::new();
        tl_write_bytes(&mut out, b"abcd");
        assert_eq!(out, [4, b'a', b'b', b'c', b'd', 0, 0, 0]);
        let mut out = Vec::new();
        tl_write_bytes(&mut out, &vec![5u8; 300]);
        assert_eq!(&out[..4], [0xfe, 0x2c, 0x01, 0x00]);
        assert_eq!(out.len() % 4, 0);
    }
}
