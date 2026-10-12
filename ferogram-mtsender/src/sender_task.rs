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

//! The sender task: a single `tokio::spawn`-ed loop that owns [`MtpSender`]
//! and is the only entity that touches the TCP socket.
//!
//! External callers interact via two channels:
//!
//! - [`RpcEnqueue`]: send a pre-serialised TL body + oneshot::Sender to the task.
//!   The task enqueues it into `MtpSender`, and the oneshot is fulfilled when the
//!   server responds.  This replaces the old `do_rpc_call` + `Mutex<ConnectionWriter>`
//!   + `pending` HashMap pattern.
//!
//! - [`ReconnectRequest`]: send a new `(TcpStream, EncryptedSession, FrameKind,
//!   Option<perm_key>)` to the task after a reconnect completes.  The task calls
//!   `MtpSender::set_stream` and resumes the loop.
//!
//! The task forwards raw update bodies (everything `MtpSender::step()` returns
//! that is not an rpc_result) via [`FrameEvent`] to the client's dispatch path.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ferogram_connect::FrameKind;
use ferogram_mtproto::EncryptedSession;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use crate::errors::InvocationError;
use crate::mtp_sender::MtpSender;

/// A single RPC request sent from any caller to the sender task.
pub struct RpcEnqueue {
    /// Pre-serialised TL body (output of `EncryptedSession::pack_body_with_msg_id`
    /// or any raw TL bytes; the sender task will re-encrypt via MtpSender).
    pub body: Vec<u8>,
    /// Fulfilled with the raw rpc_result body (or an error) when the server responds.
    pub tx: oneshot::Sender<Result<Vec<u8>, InvocationError>>,
}

/// Reconnect request: replace the TCP stream inside the sender task.
pub struct ReconnectRequest {
    pub stream: TcpStream,
    pub enc: EncryptedSession,
    pub frame_kind: FrameKind,
    pub perm_auth_key: Option<[u8; 256]>,
}

/// Events the sender task sends back to the client.
pub enum FrameEvent {
    /// A raw update body (Updates, UpdateShort, etc.) to dispatch.
    Update(Vec<u8>),
    /// The connection failed; the client must reconnect and send a ReconnectRequest.
    Error(InvocationError),
    /// Session info after initial connect or reconnect (for session saving).
    Connected {
        auth_key: Box<[u8; 256]>,
        first_salt: i64,
        time_offset: i32,
        session_id: i64,
    },
}

/// Sender-side handles given to the client after spawning the sender task.
pub struct SenderHandle {
    /// Enqueue RPC requests here.
    pub rpc_tx: mpsc::Sender<RpcEnqueue>,
    /// Send a new stream here after reconnect.
    pub reconnect_tx: mpsc::Sender<ReconnectRequest>,
}

/// Spawn the sender task.  Returns a [`SenderHandle`] for the client and an
/// `mpsc::Receiver<FrameEvent>` for receiving update bodies and errors.
pub fn spawn_sender_task(
    stream: TcpStream,
    enc: EncryptedSession,
    frame_kind: FrameKind,
    perm_auth_key: Option<[u8; 256]>,
) -> (SenderHandle, mpsc::Receiver<FrameEvent>) {
    let (rpc_tx, rpc_rx) = mpsc::channel::<RpcEnqueue>(512);
    let (reconnect_tx, reconnect_rx) = mpsc::channel::<ReconnectRequest>(4);
    let (frame_tx, frame_rx) = mpsc::channel::<FrameEvent>(256);

    let sender = MtpSender::new(stream, enc, frame_kind, perm_auth_key);

    tokio::spawn(sender_loop(sender, rpc_rx, reconnect_rx, frame_tx));

    (
        SenderHandle {
            rpc_tx,
            reconnect_tx,
        },
        frame_rx,
    )
}

async fn sender_loop(
    mut sender: MtpSender,
    mut rpc_rx: mpsc::Receiver<RpcEnqueue>,
    mut reconnect_rx: mpsc::Receiver<ReconnectRequest>,
    frame_tx: mpsc::Sender<FrameEvent>,
) {
    // Notify the client that we are connected and ready.
    let _ = frame_tx
        .send(FrameEvent::Connected {
            auth_key: Box::new(sender.auth_key_bytes()),
            first_salt: sender.first_salt(),
            time_offset: sender.time_offset(),
            session_id: sender.session_id(),
        })
        .await;

    loop {
        // Drain all pending RPC enqueues before stepping (non-blocking).
        loop {
            match rpc_rx.try_recv() {
                Ok(enqueue) => sender.enqueue(enqueue.body, enqueue.tx),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    // Client dropped all handles: shut down cleanly.
                    return;
                }
            }
        }

        tokio::select! {
            biased;

            // New RPC enqueue arrived while we were waiting in step().
            enqueue = rpc_rx.recv() => {
                match enqueue {
                    Some(enqueue) => {
                        sender.enqueue(enqueue.body, enqueue.tx);
                        // Loop back immediately so step() can send it.
                        continue;
                    }
                    // Dropping the last PipelinedSender is how callers retire
                    // a timed-out connection. Exit even when step() is still
                    // waiting on that connection so its socket and pending
                    // requests are released before the replacement is used.
                    None => return,
                }
            }

            // Reconnect request: swap the stream.
            Some(req) = reconnect_rx.recv() => {
                tracing::debug!("[ferogram::sender] reconnect: new stream received, swapping");
                sender.set_stream(req.stream, req.enc, req.frame_kind, req.perm_auth_key);
                let _ = frame_tx
                    .send(FrameEvent::Connected {
                        auth_key: Box::new(sender.auth_key_bytes()),
                        first_salt: sender.first_salt(),
                        time_offset: sender.time_offset(),
                        session_id: sender.session_id(),
                    })
                    .await;
                continue;
            }

            // Drive one network event.
            result = sender.step() => {
                match result {
                    Ok(updates) => {
                        for body in updates {
                            if frame_tx.send(FrameEvent::Update(body)).await.is_err() {
                                // Client gone.
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("[ferogram::sender] connection error, failing pending requests and waiting for reconnect: {e}");
                        // Fail all pending requests immediately.
                        sender.fail_all(&e);
                        // Notify the client; it will reconnect and send ReconnectRequest.
                        if frame_tx.send(FrameEvent::Error(e)).await.is_err() {
                            return;
                        }
                        // Wait for a reconnect before driving step() again.
                        match reconnect_rx.recv().await {
                            Some(req) => {
                                tracing::debug!("[ferogram::sender] reconnect received, resuming send loop");
                                sender.set_stream(
                                    req.stream,
                                    req.enc,
                                    req.frame_kind,
                                    req.perm_auth_key,
                                );
                                // Drain RPCs that queued up in rpc_rx while we were
                                // waiting for reconnect. They were submitted against
                                // the dead session and must not go out before
                                // initConnection on the new one. Fail them so callers
                                // resubmit after seeing FrameEvent::Connected.
                                while let Ok(stale) = rpc_rx.try_recv() {
                                    let _ = stale.tx.send(Err(InvocationError::Dropped));
                                }
                                let _ = frame_tx
                                    .send(FrameEvent::Connected {
                                        auth_key: Box::new(sender.auth_key_bytes()),
                                        first_salt: sender.first_salt(),
                                        time_offset: sender.time_offset(),
                                        session_id: sender.session_id(),
                                    })
                                    .await;
                            }
                            None => {
                                // Client dropped reconnect handle: shut down.
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A pipelined transfer connection: multiple chunk requests can be enqueued
/// and in flight simultaneously, instead of a blocking one-at-a-time model.
///
/// Backed by a background sender task (see [`spawn_pipelined`]) that owns
/// the socket; this struct is just a cheap handle (an mpsc sender + a
/// liveness flag) and can be cloned freely if multiple call sites need to
/// share one pipelined connection.
#[derive(Clone)]
pub struct PipelinedSender {
    rpc_tx: mpsc::Sender<RpcEnqueue>,
    /// Flipped to `false` by the background drain task once the sender
    /// task reports a connection error. Callers check this after a failed
    /// `enqueue` to decide whether to open a fresh `PipelinedSender` rather
    /// than keep retrying on a dead connection.
    alive: Arc<AtomicBool>,
}

impl PipelinedSender {
    /// `true` if the underlying sender task is still running. Does not
    /// guarantee the *next* request will succeed (the connection could die
    /// between this check and the next `enqueue`), but is enough to decide
    /// whether to keep using this sender or fall back to opening a new one.
    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Enqueue a pre-serialised TL request body and return a future that
    /// resolves when the server responds. Does **not** wait for the
    /// response itself  - callers can enqueue several of these before
    /// awaiting any of them, which is exactly what gives this connection
    /// X > 1 (multiple chunk requests in flight at once on one socket).
    ///
    /// Returns an error immediately if the sender task has already shut
    /// down (e.g. the connection died); otherwise returns a future that
    /// resolves to the eventual RPC result or a connection-failure error.
    pub async fn enqueue(
        &self,
        body: Vec<u8>,
    ) -> Result<
        impl std::future::Future<Output = Result<Vec<u8>, InvocationError>> + Send + use<>,
        InvocationError,
    > {
        let (tx, rx) = oneshot::channel();
        self.rpc_tx
            .send(RpcEnqueue { body, tx })
            .await
            .map_err(|_| InvocationError::Deserialize("pipelined sender task shut down".into()))?;
        Ok(async move {
            rx.await
                .map_err(|_| InvocationError::Deserialize("pipelined rpc channel closed".into()))?
        })
    }

    /// Enqueue and immediately await a single request  - convenience for
    /// call sites that don't need explicit pipelining (e.g. the final part
    /// of a transfer, or error-recovery paths).
    pub async fn call(&self, body: Vec<u8>) -> Result<Vec<u8>, InvocationError> {
        self.enqueue(body).await?.await
    }
}

/// Spawn the sender task for an already-connected DC and wrap it as a
/// [`PipelinedSender`]: X > 1 chunk requests can be enqueued and in flight
/// simultaneously on the one socket. This is the "X pieces in flight" half
/// of Telegram's documented upload/download performance recommendation
/// (the worker-count axis is "Y queues", handled by the caller opening
/// several of these).
///
/// Reconnect is not supported on pipelined transfer connections: on failure
/// the caller's retry loop should open a fresh `PipelinedSender` from
/// scratch, same as it already does for `DcConnection` failures.
pub fn spawn_pipelined(
    stream: TcpStream,
    enc: EncryptedSession,
    frame_kind: FrameKind,
    perm_auth_key: Option<[u8; 256]>,
) -> PipelinedSender {
    let (handle, mut frame_rx) = spawn_sender_task(stream, enc, frame_kind, perm_auth_key);

    // Dropping reconnect_tx lets the sender task shut down cleanly on error
    // instead of waiting for a reconnect that will never come.
    drop(handle.reconnect_tx);

    let alive = Arc::new(AtomicBool::new(true));
    let alive_for_drain = alive.clone();
    tokio::spawn(async move {
        while let Some(event) = frame_rx.recv().await {
            if let FrameEvent::Error(e) = event {
                tracing::debug!("[ferogram-mtsender] pipelined worker conn dropped: {e}");
                alive_for_drain.store(false, std::sync::atomic::Ordering::Release);
                break;
            }
            // Update / Connected events: transfer connections don't
            // dispatch updates, nothing to do with them.
        }
    });

    PipelinedSender {
        rpc_tx: handle.rpc_tx,
        alive,
    }
}
