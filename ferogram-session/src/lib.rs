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

#![deny(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_root_url = "https://docs.rs/ferogram-session/0.7.0-rc1")]
//! Session persistence types and storage backends for ferogram.
//!
//! This crate is part of [ferogram](https://crates.io/crates/ferogram), an async Rust
//! MTProto client built by [Ankit Chaubey](https://github.com/ankit-chaubey).
//!
//! - Channel: [t.me/Ferogram](https://t.me/Ferogram)
//! - Chat: [t.me/FerogramChat](https://t.me/FerogramChat)
//!
//! Most users do not use this crate directly. The `ferogram` crate wires it up
//! automatically when you call `Client::builder().session(...)` or
//! `.session_string(...)`.
//!
//! # What it stores
//!
//! - DC address table with per-DC auth keys, salts, and capability flags
//!   ([`DcFlags`]: IPv6, media-only, TCP-obfuscated-only, CDN, static). Both
//!   IPv4 and IPv6 entries can be kept for the same DC; [`PersistedSession::dc_for`]
//!   picks the right one for a given `prefer_ipv6`.
//! - MTProto update counters: pts, qts, seq, date, and per-channel pts.
//! - Peer access-hash cache for users, channels, groups, and Communities.
//!   Communities are tracked separately via `is_community` so they are never
//!   mistaken for a supergroup on reload.
//! - Min-user message contexts for `InputPeerUserFromMessage`.
//!
//! Call [`PersistedSession::stats`] for a [`SessionStats`] breakdown, peer
//! counts by kind, DCs with a negotiated auth key, approximate serialized
//! size, useful for spotting a bloated `min_peers` cache before it needs
//! pruning.
//!
//! # What's in here
//!
//! - [`PersistedSession`]: the serializable session struct. Holds the DC table,
//!   update sequence counters, and the peer access-hash cache.
//! - [`SessionBackend`]: the trait all backends implement: `save`, `load`,
//!   `delete`, `name`.
//! - [`BinaryFileBackend`]: stores the session as a binary file on disk.
//!   Default backend. Saves are atomic, written to a `.tmp` file then renamed.
//! - [`InMemoryBackend`]: keeps everything in memory. Nothing survives process
//!   exit. Used for tests and ephemeral tasks.
//! - [`StringSessionBackend`]: serializes the session to a base64 string.
//!   Useful for serverless environments where you store state in an env var or
//!   database column. Load it with `Client::builder().session_string(s)`.
//! - `SqliteBackend`: SQLite-backed storage via rusqlite, behind the
//!   `sqlite-session` feature. `open` for a file, `in_memory` for tests.
//! - `LibSqlBackend`: libSQL storage, behind `libsql-session`. `open_local` and
//!   `in_memory` work with no remote server. `open_remote` (a live Turso
//!   connection) and `open_replica` (a local file kept synced with Turso) need
//!   `libsql-remote-session` on top, and can't be combined with
//!   `sqlite-session`, both link a sqlite3 C source and the build fails at
//!   link time.
//!
//! You can also implement `SessionBackend` yourself for Redis, PostgreSQL, or
//! anything else.
//!
//! # String sessions
//!
//! Two formats, both accepted by `Client::builder().session_string("...")`,
//! which auto-detects which one it got.
//!
//! - **Compact** (`export_session_string()`): dc_id, ip, port, user_id, and
//!   auth key only. Good for serverless or portable deployments.
//! - **Native** (`export_native_session_string()`): full DC table, update
//!   counters, and peer cache. Use it when you need to resume update
//!   processing from exactly where you left off.
//!
//! # Binary format
//!
//! The file backends start with a version byte:
//! - `0x01`: legacy (DC table only, no update state or peer cache).
//! - `0x02`: current (DC table + update state + peer cache).
//! - `0x06`: adds per-channel `ChannelKind` byte to each peer entry.
//! - `0x07`: adds `future_auth_token` for fast re-login after `sign_out()`.
//! - `0x08`: adds a per-peer `is_community` byte, marking Telegram Community
//!   entities so they no longer collapse into a plain channel on reload.
//!
//! `load()` handles all versions. `save()` always writes v8.
//!
//! # Example: export and re-import a session
//!
//! ```rust,ignore
//! # async fn example(client: ferogram::Client) -> anyhow::Result<()> {
//! // Export
//! let s = client.export_session_string().await?;
//!
//! // Later, in another process or after a restart:
//! let (client, _) = ferogram::Client::builder()
//!     .api_id(12345)
//!     .api_hash("api_hash")
//!     .session_string(s)
//!     .connect()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;

#[cfg(feature = "serde")]
mod auth_key_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    /// `serde(with = "auth_key_serde")` shim: `[u8; 256]` has no built-in
    /// `Serialize`, so this writes it as a plain byte sequence.
    pub fn serialize<S>(value: &Option<[u8; 256]>, s: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(k) => s.serialize_some(k.as_slice()),
            None => s.serialize_none(),
        }
    }

    /// Read side of [`serialize`]: decodes a byte sequence back into the
    /// fixed-size array, rejecting anything that isn't exactly 256 bytes.
    pub fn deserialize<'de, D>(d: D) -> Result<Option<[u8; 256]>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt: Option<Vec<u8>> = Option::deserialize(d)?;
        match opt {
            None => Ok(None),
            Some(v) => {
                let arr: [u8; 256] = v
                    .try_into()
                    .map_err(|_| serde::de::Error::custom("auth_key must be exactly 256 bytes"))?;
                Ok(Some(arr))
            }
        }
    }
}

/// Per-DC option flags.
///
/// Stored in the session (v3+) so media DCs survive restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DcFlags(pub u8);

impl DcFlags {
    pub const NONE: DcFlags = DcFlags(0);
    pub const IPV6: DcFlags = DcFlags(1 << 0);
    pub const MEDIA_ONLY: DcFlags = DcFlags(1 << 1);
    pub const TCPO_ONLY: DcFlags = DcFlags(1 << 2);
    pub const CDN: DcFlags = DcFlags(1 << 3);
    pub const STATIC: DcFlags = DcFlags(1 << 4);

    /// Whether every bit set in `other` is also set in `self`.
    pub fn contains(self, other: DcFlags) -> bool {
        self.0 & other.0 == other.0
    }

    /// OR `flag`'s bit(s) into `self` in place.
    pub fn set(&mut self, flag: DcFlags) {
        self.0 |= flag.0;
    }
}

impl std::ops::BitOr for DcFlags {
    type Output = DcFlags;
    fn bitor(self, rhs: DcFlags) -> DcFlags {
        DcFlags(self.0 | rhs.0)
    }
}

/// One entry in the DC address table.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DcEntry {
    pub dc_id: i32,
    pub addr: String,
    #[cfg_attr(feature = "serde", serde(with = "auth_key_serde"))]
    pub auth_key: Option<[u8; 256]>,
    pub first_salt: i64,
    pub time_offset: i32,
    /// DC capability flags (IPv6, media-only, CDN, ...).
    pub flags: DcFlags,
}

impl DcEntry {
    /// Returns `true` when this entry represents an IPv6 address.
    #[inline]
    pub fn is_ipv6(&self) -> bool {
        self.flags.contains(DcFlags::IPV6)
    }

    /// Parse the stored `"ip:port"` / `"[ipv6]:port"` address into a
    /// [`std::net::SocketAddr`].
    ///
    /// Both formats are valid:
    /// - IPv4: `"149.154.175.53:443"`
    /// - IPv6: `"[2001:b28:f23d:f001::a]:443"`
    pub fn socket_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.addr.parse::<std::net::SocketAddr>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid DC address: {:?}", self.addr),
            )
        })
    }

    /// Construct a `DcEntry` from separate IP string, port, and flags.
    ///
    /// IPv6 addresses are automatically wrapped in brackets so that
    /// `socket_addr()` can round-trip them correctly:
    ///
    /// ```text
    /// DcEntry::from_parts(2, "2001:b28:f23d:f001::a", 443, DcFlags::IPV6)
    /// // addr = "[2001:b28:f23d:f001::a]:443"
    /// ```
    ///
    /// This is the preferred constructor when processing `help.getConfig`
    /// `DcOption` objects from the Telegram API.
    pub fn from_parts(dc_id: i32, ip: &str, port: u16, flags: DcFlags) -> Self {
        // IPv6 addresses contain colons; wrap in brackets for SocketAddr compat.
        let addr = if ip.contains(':') {
            format!("[{ip}]:{port}")
        } else {
            format!("{ip}:{port}")
        };
        Self {
            dc_id,
            addr,
            auth_key: None,
            first_salt: 0,
            time_offset: 0,
            flags,
        }
    }
}

/// Snapshot of the MTProto update-sequence state that we persist so that
/// `catch_up: true` can call `updates.getDifference` with the *pre-shutdown* pts.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UpdatesStateSnap {
    /// Main persistence counter (messages, non-channel updates).
    pub pts: i32,
    /// Secondary counter for secret chats.
    pub qts: i32,
    /// Date of the last received update (Unix timestamp).
    pub date: i32,
    /// Combined-container sequence number.
    pub seq: i32,
    /// Per-channel persistence counters.  `(channel_id, pts)`.
    pub channels: Vec<(i64, i32)>,
}

impl UpdatesStateSnap {
    /// Returns `true` when we have a real state from the server (pts > 0).
    #[inline]
    pub fn is_initialised(&self) -> bool {
        self.pts > 0
    }

    /// Advance (or insert) a per-channel pts value.
    pub fn set_channel_pts(&mut self, channel_id: i64, pts: i32) {
        if let Some(entry) = self.channels.iter_mut().find(|c| c.0 == channel_id) {
            entry.1 = pts;
        } else {
            self.channels.push((channel_id, pts));
        }
    }

    /// Look up the stored pts for a channel, returns 0 if unknown.
    pub fn channel_pts(&self, channel_id: i64) -> i32 {
        self.channels
            .iter()
            .find(|c| c.0 == channel_id)
            .map(|c| c.1)
            .unwrap_or(0)
    }
}

/// The kind of a Telegram channel, persisted in the session so that
/// `is_megagroup()` / `is_broadcast()` work correctly after a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[repr(u8)]
pub enum ChannelKind {
    /// A broadcast channel (posts only).
    Broadcast = 0,
    /// A supergroup / megagroup (all members can post).
    Megagroup = 1,
    /// A gigagroup / broadcast group (large public broadcast supergroup).
    Gigagroup = 2,
}

impl ChannelKind {
    /// Decode from the session byte. Returns `None` for any byte that isn't
    /// a known variant, rather than guessing.
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Broadcast),
            1 => Some(Self::Megagroup),
            2 => Some(Self::Gigagroup),
            _ => None,
        }
    }

    /// Encode for storing in the session: the read side is [`Self::from_byte`].
    pub fn to_byte(self) -> u8 {
        self as u8
    }
}

/// A cached access-hash entry so that the peer can be addressed across restarts
/// without re-resolving it from Telegram.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CachedPeer {
    /// Bare Telegram peer ID (always positive).
    pub id: i64,
    /// Access hash bound to the current session.
    /// Always 0 for regular group chats (they need no access_hash).
    pub access_hash: i64,
    /// `true` → channel / supergroup.  `false` → user or regular group.
    pub is_channel: bool,
    /// `true` → regular group chat (Chat::Chat / ChatForbidden).
    /// When true, access_hash is meaningless (groups need no hash).
    pub is_chat: bool,
    /// For channel peers: the kind (broadcast / megagroup / gigagroup).
    /// `None` for users, regular groups, and channels loaded from a pre-v6 session.
    pub channel_kind: Option<ChannelKind>,
    /// `true` → Telegram Community entity, addressed the same way as a
    /// channel on the wire but tracked separately so it is never mistaken
    /// for one. `false` for every other peer kind, and for any peer loaded
    /// from a pre-v8 session.
    pub is_community: bool,
}

/// A min-user context entry: the user was seen with `min=true` (access_hash
/// not usable directly) so we store the peer+message where they appeared so
/// that `InputPeerUserFromMessage` can be constructed on restart.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CachedMinPeer {
    /// The min user's ID.
    pub user_id: i64,
    /// The channel/chat/user ID of the peer that contained the message.
    pub peer_id: i64,
    /// The message ID within that peer.
    pub msg_id: i32,
}

/// Everything that needs to survive a process restart.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistedSession {
    pub home_dc_id: i32,
    pub dcs: Vec<DcEntry>,
    /// Update counters to enable reliable catch-up after a disconnect.
    pub updates_state: UpdatesStateSnap,
    /// Peer access-hash cache so that the client can reach out to any previously
    /// seen user or channel without re-resolving them.
    pub peers: Vec<CachedPeer>,
    /// Min-user message contexts: users seen with `min=true` that can only be
    /// addressed via `InputPeerUserFromMessage`.
    pub min_peers: Vec<CachedMinPeer>,
    /// Future auth token returned by `auth.logOut`, if any.
    ///
    /// Passed back into `auth.sendCode`'s `logout_tokens` on the next login
    /// to skip code entry for this device. `None` until a `sign_out()` call
    /// receives one, or if the account has 2FA enabled (Telegram omits the
    /// token in that case).
    pub future_auth_token: Option<Vec<u8>>,
}

impl PersistedSession {
    /// Encode the session to raw bytes (v8 binary format).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(512);

        b.push(0x08u8); // version

        b.extend_from_slice(&self.home_dc_id.to_le_bytes());

        b.push(self.dcs.len() as u8);
        for d in &self.dcs {
            b.extend_from_slice(&d.dc_id.to_le_bytes());
            match &d.auth_key {
                Some(k) => {
                    b.push(1);
                    b.extend_from_slice(k);
                }
                None => {
                    b.push(0);
                }
            }
            b.extend_from_slice(&d.first_salt.to_le_bytes());
            b.extend_from_slice(&d.time_offset.to_le_bytes());
            let ab = d.addr.as_bytes();
            b.push(ab.len() as u8);
            b.extend_from_slice(ab);
            b.push(d.flags.0);
        }

        b.extend_from_slice(&self.updates_state.pts.to_le_bytes());
        b.extend_from_slice(&self.updates_state.qts.to_le_bytes());
        b.extend_from_slice(&self.updates_state.date.to_le_bytes());
        b.extend_from_slice(&self.updates_state.seq.to_le_bytes());
        let ch = &self.updates_state.channels;
        b.extend_from_slice(&(ch.len() as u16).to_le_bytes());
        for &(cid, cpts) in ch {
            b.extend_from_slice(&cid.to_le_bytes());
            b.extend_from_slice(&cpts.to_le_bytes());
        }

        // Peer encoding: peer_type byte (0=user,1=channel,2=chat), channel_kind
        // byte (v6+), is_community byte (v8+).
        b.extend_from_slice(&(self.peers.len() as u16).to_le_bytes());
        for p in &self.peers {
            b.extend_from_slice(&p.id.to_le_bytes());
            b.extend_from_slice(&p.access_hash.to_le_bytes());
            let peer_type: u8 = if p.is_chat {
                2
            } else if p.is_channel {
                1
            } else {
                0
            };
            b.push(peer_type);
            // channel_kind byte: 0xFF = absent, otherwise ChannelKind::to_byte()
            b.push(p.channel_kind.map(|k| k.to_byte()).unwrap_or(0xFF));
            // v8: is_community byte (1 = community, 0 = not).
            b.push(p.is_community as u8);
        }

        b.extend_from_slice(&(self.min_peers.len() as u16).to_le_bytes());
        for m in &self.min_peers {
            b.extend_from_slice(&m.user_id.to_le_bytes());
            b.extend_from_slice(&m.peer_id.to_le_bytes());
            b.extend_from_slice(&m.msg_id.to_le_bytes());
        }

        // v7: future_auth_token from auth.logOut, for fast re-login.
        match &self.future_auth_token {
            Some(t) => {
                b.push(1);
                b.extend_from_slice(&(t.len() as u16).to_le_bytes());
                b.extend_from_slice(t);
            }
            None => b.push(0),
        }

        b
    }

    /// Atomically save the session to `path`.
    ///
    /// Writes to `<path>.<seq>.tmp` (unique per call) then renames into place.
    /// A fixed `.tmp` extension causes OS error 2 (ERROR_FILE_NOT_FOUND) on
    /// Windows when two concurrent persist_state calls race: thread A renames
    /// `.tmp` away while thread B's rename finds the source gone.
    ///
    /// The file gets the default permissions of the process (its umask). Use
    /// [`save_owner_only`](Self::save_owner_only) to restrict it.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{n}.tmp"));
        std::fs::write(&tmp, self.to_bytes())?;
        std::fs::rename(&tmp, path).inspect_err(|_e| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// Like [`save`](Self::save), but on Unix the file is created with mode
    /// 0600 so only the owning user can read the auth key. The temp file is
    /// created with that mode too, so there is no moment when it is readable
    /// by others. Other platforms use the default permissions.
    ///
    /// Another Unix user will not be able to read the file afterwards, for
    /// example when a bot first ran as root and later runs as a normal user.
    pub fn save_owner_only(&self, path: &Path) -> io::Result<()> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);

        let bytes = self.to_bytes();
        // create_new refuses to reuse a leftover temp file from a crashed run
        // or another process, so move on to the next name instead of failing.
        let mut attempts = 0;
        let (tmp, mut file) = loop {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_extension(format!("{n}.private.tmp"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&tmp) {
                Ok(f) => break (tmp, f),
                Err(e) if e.kind() == ErrorKind::AlreadyExists && attempts < 16 => {
                    attempts += 1;
                }
                Err(e) => return Err(e),
            }
        };
        if let Err(e) = file.write_all(&bytes) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(file);
        std::fs::rename(&tmp, path).inspect_err(|_e| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// Decode a session from raw bytes (v1 or v2 binary format).
    pub fn from_bytes(buf: &[u8]) -> io::Result<Self> {
        if buf.is_empty() {
            return Err(io::Error::new(ErrorKind::InvalidData, "empty session data"));
        }

        let mut p = 0usize;

        macro_rules! r {
            ($n:expr) => {{
                if p + $n > buf.len() {
                    return Err(io::Error::new(ErrorKind::InvalidData, "truncated session"));
                }
                let s = &buf[p..p + $n];
                p += $n;
                s
            }};
        }
        macro_rules! r_i32 {
            () => {
                i32::from_le_bytes(r!(4).try_into().unwrap())
            };
        }
        macro_rules! r_i64 {
            () => {
                i64::from_le_bytes(r!(8).try_into().unwrap())
            };
        }
        macro_rules! r_u8 {
            () => {
                r!(1)[0]
            };
        }
        macro_rules! r_u16 {
            () => {
                u16::from_le_bytes(r!(2).try_into().unwrap())
            };
        }

        let first_byte = r_u8!();

        let (home_dc_id, version) = if first_byte == 0x08 {
            (r_i32!(), 8u8)
        } else if first_byte == 0x07 {
            (r_i32!(), 7u8)
        } else if first_byte == 0x06 {
            (r_i32!(), 6u8)
        } else if first_byte == 0x05 {
            (r_i32!(), 5u8)
        } else if first_byte == 0x04 {
            (r_i32!(), 4u8)
        } else if first_byte == 0x03 {
            (r_i32!(), 3u8)
        } else if first_byte == 0x02 {
            (r_i32!(), 2u8)
        } else {
            let rest = r!(3);
            let mut bytes = [0u8; 4];
            bytes[0] = first_byte;
            bytes[1..4].copy_from_slice(rest);
            (i32::from_le_bytes(bytes), 1u8)
        };

        let dc_count = r_u8!() as usize;
        let mut dcs = Vec::with_capacity(dc_count);
        for _ in 0..dc_count {
            let dc_id = r_i32!();
            let has_key = r_u8!();
            let auth_key = if has_key == 1 {
                let mut k = [0u8; 256];
                k.copy_from_slice(r!(256));
                Some(k)
            } else {
                None
            };
            let first_salt = r_i64!();
            let time_offset = r_i32!();
            let al = r_u8!() as usize;
            let addr = String::from_utf8_lossy(r!(al)).into_owned();
            let flags = if version >= 3 {
                DcFlags(r_u8!())
            } else {
                DcFlags::NONE
            };
            dcs.push(DcEntry {
                dc_id,
                addr,
                auth_key,
                first_salt,
                time_offset,
                flags,
            });
        }

        if version < 2 {
            return Ok(Self {
                home_dc_id,
                dcs,
                updates_state: UpdatesStateSnap::default(),
                peers: Vec::new(),
                min_peers: Vec::new(),
                future_auth_token: None,
            });
        }

        let pts = r_i32!();
        let qts = r_i32!();
        let date = r_i32!();
        let seq = r_i32!();
        let ch_count = r_u16!() as usize;
        let mut channels = Vec::with_capacity(ch_count);
        for _ in 0..ch_count {
            let cid = r_i64!();
            let cpts = r_i32!();
            channels.push((cid, cpts));
        }

        let peer_count = r_u16!() as usize;
        let mut peers = Vec::with_capacity(peer_count);
        for _ in 0..peer_count {
            let id = r_i64!();
            let access_hash = r_i64!();
            // v5+: type byte 0=user, 1=channel, 2=chat; v2-v4: 0=user, 1=channel
            let peer_type = r_u8!();
            let is_channel = peer_type == 1;
            let is_chat = peer_type == 2;
            // v6+: channel_kind byte (0xFF = absent)
            let channel_kind = if version >= 6 {
                let kb = r_u8!();
                if kb == 0xFF {
                    None
                } else {
                    ChannelKind::from_byte(kb)
                }
            } else {
                None
            };
            // v8+: is_community byte. Absent on older sessions, so every peer
            // loaded from a pre-v8 file defaults to `false` and simply isn't
            // a community, which is the correct reading, communities did not
            // exist in any earlier version of this format.
            let is_community = if version >= 8 { r_u8!() != 0 } else { false };
            peers.push(CachedPeer {
                id,
                access_hash,
                is_channel,
                is_chat,
                channel_kind,
                is_community,
            });
        }

        // v4+: min-user contexts
        let min_peers = if version >= 4 {
            let count = r_u16!() as usize;
            let mut v = Vec::with_capacity(count);
            for _ in 0..count {
                let user_id = r_i64!();
                let peer_id = r_i64!();
                let msg_id = r_i32!();
                v.push(CachedMinPeer {
                    user_id,
                    peer_id,
                    msg_id,
                });
            }
            v
        } else {
            Vec::new()
        };

        // v7+: future_auth_token from auth.logOut.
        let future_auth_token = if version >= 7 {
            let has_token = r_u8!();
            if has_token == 1 {
                let tl = r_u16!() as usize;
                Some(r!(tl).to_vec())
            } else {
                None
            }
        } else {
            None
        };
        // Silences a false-positive `unused_assignments` lint: the `r!`
        // macro's final `p += $n` write is never read again after this
        // point, since future_auth_token is now the last field parsed.
        let _ = p;

        Ok(Self {
            home_dc_id,
            dcs,
            updates_state: UpdatesStateSnap {
                pts,
                qts,
                date,
                seq,
                channels,
            },
            peers,
            min_peers,
            future_auth_token,
        })
    }

    /// Decode a session from a URL-safe base64 string produced by `to_string`.
    pub fn from_string(s: &str) -> io::Result<Self> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(s.trim())
            .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
        Self::from_bytes(&bytes)
    }

    /// Read and decode a session from `path` (the binary v2 format written
    /// by [`Self::to_bytes`]).
    pub fn load(path: &Path) -> io::Result<Self> {
        let buf = std::fs::read(path)?;
        Self::from_bytes(&buf)
    }

    // DC address helpers

    /// Find the best DC entry for a given DC ID.
    ///
    /// When `prefer_ipv6` is `true`, returns the IPv6 entry if one is
    /// stored, falling back to IPv4.  When `false`, returns IPv4,
    /// falling back to IPv6.  Returns `None` only when the DC ID is
    /// completely unknown.
    ///
    /// This correctly handles the case where both an IPv4 and an IPv6
    /// `DcEntry` exist for the same `dc_id` (different `flags` bitmask).
    pub fn dc_for(&self, dc_id: i32, prefer_ipv6: bool) -> Option<&DcEntry> {
        let mut candidates = self.dcs.iter().filter(|d| d.dc_id == dc_id).peekable();
        candidates.peek()?;
        // Collect so we can search twice
        let cands: Vec<&DcEntry> = self.dcs.iter().filter(|d| d.dc_id == dc_id).collect();
        // Preferred family first, fall back to whatever is available
        cands
            .iter()
            .copied()
            .find(|d| d.is_ipv6() == prefer_ipv6)
            .or_else(|| cands.first().copied())
    }

    /// Iterate over every stored DC entry for a given DC ID.
    ///
    /// Typically yields one IPv4 and one IPv6 entry per DC ID once
    /// `help.getConfig` has been applied.
    pub fn all_dcs_for(&self, dc_id: i32) -> impl Iterator<Item = &DcEntry> {
        self.dcs.iter().filter(move |d| d.dc_id == dc_id)
    }

    /// A breakdown of what this session currently holds.
    ///
    /// Useful for logging, debugging bloated session files, and deciding
    /// whether to prune stale data (e.g. clear `min_peers` when
    /// `cache_min_peers` is later disabled).
    ///
    /// `approx_bytes` calls `to_bytes()` internally, so avoid calling this
    /// on every hot-path tick, it is intended for diagnostics only.
    pub fn stats(&self) -> SessionStats {
        let users = self
            .peers
            .iter()
            .filter(|p| !p.is_channel && !p.is_chat)
            .count();
        let channels = self.peers.iter().filter(|p| p.is_channel).count();
        let chats = self.peers.iter().filter(|p| p.is_chat).count();

        SessionStats {
            home_dc_id: self.home_dc_id,
            dcs_total: self.dcs.len(),
            dcs_with_auth_key: self.dcs.iter().filter(|d| d.auth_key.is_some()).count(),
            peers_total: self.peers.len(),
            peers_users: users,
            peers_channels: channels,
            peers_chats: chats,
            min_peers: self.min_peers.len(),
            channel_pts_entries: self.updates_state.channels.len(),
            updates_initialised: self.updates_state.is_initialised(),
            approx_bytes: self.to_bytes().len(),
        }
    }
}

/// A breakdown of what a [`PersistedSession`] currently holds.
///
/// Returned by [`PersistedSession::stats`].
#[derive(Clone, Debug)]
pub struct SessionStats {
    /// The DC this session considers home.
    pub home_dc_id: i32,
    /// Total DC entries (may include IPv4 and IPv6 variants per DC).
    pub dcs_total: usize,
    /// DC entries that have an auth key negotiated.
    pub dcs_with_auth_key: usize,
    /// Total cached peer entries (users + channels + chats).
    pub peers_total: usize,
    /// Cached users (have a full access_hash).
    pub peers_users: usize,
    /// Cached channels / supergroups (have a full access_hash).
    pub peers_channels: usize,
    /// Cached regular group chats (no access_hash needed).
    pub peers_chats: usize,
    /// Min-peer entries (`InputPeerUserFromMessage` contexts).
    /// These are the main source of session bloat over time.
    pub min_peers: usize,
    /// Number of per-channel pts counters tracked for gap detection.
    pub channel_pts_entries: usize,
    /// Whether the update state has been initialised from Telegram.
    pub updates_initialised: bool,
    /// Approximate serialized size in bytes (calls `to_bytes()` internally).
    pub approx_bytes: usize,
}

impl std::fmt::Display for PersistedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use base64::Engine as _;
        f.write_str(&base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.to_bytes()))
    }
}

/// Bootstrap DC address table (fallback if GetConfig fails).
pub fn default_dc_addresses() -> HashMap<i32, String> {
    [
        (1, "149.154.175.53:443"),
        (2, "149.154.167.51:443"),
        (3, "149.154.175.100:443"),
        (4, "149.154.167.91:443"),
        (5, "91.108.56.130:443"),
    ]
    .into_iter()
    .map(|(id, addr)| (id, addr.to_string()))
    .collect()
}

// session_backend
//
// Pluggable session storage backend.

use std::path::PathBuf;

// Core trait (unchanged)

/// Synchronous snapshot backend: saves and loads the full session at once.
///
/// All built-in backends implement this. Higher-level code should prefer the
/// extension methods below (`update_dc`, `set_home_dc`, `update_state`) which
/// avoid unnecessary full-snapshot writes.
pub trait SessionBackend: Send + Sync {
    fn save(&self, session: &PersistedSession) -> io::Result<()>;
    fn load(&self) -> io::Result<Option<PersistedSession>>;
    fn delete(&self) -> io::Result<()>;

    /// Human-readable name for logging/debug output.
    fn name(&self) -> &str;

    // Granular helpers (default: load → mutate → save)
    //
    // These default implementations are correct but not optimal.
    // Backends that store data in a database (SQLite, libsql, Redis) should
    // override them to issue single-row UPDATE statements instead.

    /// Update a single DC entry without rewriting the entire session.
    ///
    /// Typically called after:
    /// - completing a DH handshake on a new DC (to persist its auth key)
    /// - receiving updated DC addresses from `help.getConfig`
    ///
    fn update_dc(&self, entry: &DcEntry) -> io::Result<()> {
        let mut s = self.load()?.unwrap_or_default();
        // Replace existing entry or append
        if let Some(existing) = s
            .dcs
            .iter_mut()
            .find(|d| d.dc_id == entry.dc_id && d.is_ipv6() == entry.is_ipv6())
        {
            *existing = entry.clone();
        } else {
            s.dcs.push(entry.clone());
        }
        self.save(&s)
    }

    /// Change the home DC without touching any other session data.
    ///
    /// Called after a successful `*_MIGRATE` redirect: the user's account
    /// now lives on a different DC.
    ///
    fn set_home_dc(&self, dc_id: i32) -> io::Result<()> {
        let mut s = self.load()?.unwrap_or_default();
        s.home_dc_id = dc_id;
        self.save(&s)
    }

    /// Apply a single update-sequence change without a full save/load.
    ///
    ///
    /// `update` is the new partial or full state to merge in.
    fn apply_update_state(&self, update: UpdateStateChange) -> io::Result<()> {
        let mut s = self.load()?.unwrap_or_default();
        update.apply_to(&mut s.updates_state);
        self.save(&s)
    }

    /// Cache a peer access hash without a full session save.
    ///
    /// This is lossy-on-default (full round-trip) but correct.
    /// Override in SQL backends to issue a single `INSERT OR REPLACE`.
    ///
    fn cache_peer(&self, peer: &CachedPeer) -> io::Result<()> {
        let mut s = self.load()?.unwrap_or_default();
        if let Some(existing) = s.peers.iter_mut().find(|p| p.id == peer.id) {
            *existing = peer.clone();
        } else {
            s.peers.push(peer.clone());
        }
        self.save(&s)
    }
}

// UpdateStateChange (mirrors  UpdateState enum)

/// A single update-sequence change, applied via [`SessionBackend::apply_update_state`].
///
/// Single variant constructed:
/// ```text
/// UpdateState::All(updates_state)
/// UpdateState::Primary { pts, date, seq }
/// UpdateState::Secondary { qts }
/// UpdateState::Channel { id, pts }
/// ```
///
/// `All` carries a full [`UpdatesStateSnap`]; the other variants update one
/// field of the existing snapshot in place.
#[derive(Debug, Clone)]
pub enum UpdateStateChange {
    /// Replace the entire state snapshot.
    All(UpdatesStateSnap),
    /// Update main sequence counters only (non-channel).
    Primary { pts: i32, date: i32, seq: i32 },
    /// Update the QTS counter (secret chats).
    Secondary { qts: i32 },
    /// Update the PTS for a specific channel.
    Channel { id: i64, pts: i32 },
}

impl UpdateStateChange {
    /// Apply `self` to `snap` in-place.
    pub fn apply_to(&self, snap: &mut UpdatesStateSnap) {
        match self {
            Self::All(new_snap) => *snap = new_snap.clone(),
            Self::Primary { pts, date, seq } => {
                snap.pts = *pts;
                snap.date = *date;
                snap.seq = *seq;
            }
            Self::Secondary { qts } => {
                snap.qts = *qts;
            }
            Self::Channel { id, pts } => {
                // Replace or insert per-channel pts
                if let Some(existing) = snap.channels.iter_mut().find(|c| c.0 == *id) {
                    existing.1 = *pts;
                } else {
                    snap.channels.push((*id, *pts));
                }
            }
        }
    }
}

// BinaryFileBackend

/// Stores the session in a compact binary file (v2 format).
pub struct BinaryFileBackend {
    path: PathBuf,
    /// Serialises concurrent save() calls within the same process so they
    /// don't interleave on the tmp file even if PersistedSession::save uses
    /// unique names (belt-and-suspenders; also prevents torn reads of the
    /// session file from a concurrent load + save).
    write_lock: std::sync::Mutex<()>,
    owner_only: bool,
}

impl BinaryFileBackend {
    /// Point a backend at `path`. The file doesn't need to exist yet; it's
    /// created on the first save.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            write_lock: std::sync::Mutex::new(()),
            owner_only: false,
        }
    }

    /// Restrict the session file to the owning user (mode 0600 on Unix).
    ///
    /// Off by default, so files are created with the process umask as before.
    /// Turn it on if the host is shared with other users, since the file holds
    /// the auth key. It has no effect on non-Unix platforms. See
    /// [`PersistedSession::save_owner_only`].
    pub fn owner_only(mut self, on: bool) -> Self {
        self.owner_only = on;
        self
    }

    /// The file path this backend reads from and writes to.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl SessionBackend for BinaryFileBackend {
    fn save(&self, session: &PersistedSession) -> io::Result<()> {
        let _guard = self.write_lock.lock().unwrap();
        if self.owner_only {
            session.save_owner_only(&self.path)
        } else {
            session.save(&self.path)
        }
    }

    fn load(&self) -> io::Result<Option<PersistedSession>> {
        if !self.path.exists() {
            return Ok(None);
        }
        match PersistedSession::load(&self.path) {
            Ok(s) => Ok(Some(s)),
            Err(e) => {
                let bak = self.path.with_extension("bak");
                tracing::warn!(
                    "[ferogram::session] session file {:?} could not be read ({e}); \
                     backing it up to {:?} and starting a new session",
                    self.path,
                    bak
                );
                let _ = std::fs::rename(&self.path, &bak);
                Ok(None)
            }
        }
    }

    fn delete(&self) -> io::Result<()> {
        if self.path.exists() {
            std::fs::remove_file(&self.path)?;
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "binary-file"
    }

    // BinaryFileBackend: the default granular impls (load→mutate→save) are
    // fine since the format is a single compact binary blob. No override needed.
}

// InMemoryBackend

/// Ephemeral in-process session: nothing persisted to disk.
///
/// Override the granular methods to skip the clone overhead of the full
/// snapshot path (we're already in memory, so direct field mutations are
/// cheaper than clone→mutate→replace).
#[derive(Default)]
pub struct InMemoryBackend {
    data: std::sync::Mutex<Option<PersistedSession>>,
}

impl InMemoryBackend {
    /// An empty in-memory backend; equivalent to [`Default::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Test helper: get a snapshot of the current in-memory state.
    pub fn snapshot(&self) -> Option<PersistedSession> {
        self.data.lock().unwrap().clone()
    }
}

impl SessionBackend for InMemoryBackend {
    fn save(&self, s: &PersistedSession) -> io::Result<()> {
        *self.data.lock().unwrap() = Some(s.clone());
        Ok(())
    }

    fn load(&self) -> io::Result<Option<PersistedSession>> {
        Ok(self.data.lock().unwrap().clone())
    }

    fn delete(&self) -> io::Result<()> {
        *self.data.lock().unwrap() = None;
        Ok(())
    }

    fn name(&self) -> &str {
        "in-memory"
    }

    // Granular overrides: cheaper than load→clone→save

    fn update_dc(&self, entry: &DcEntry) -> io::Result<()> {
        let mut guard = self.data.lock().unwrap();
        let s = guard.get_or_insert_with(PersistedSession::default);
        if let Some(existing) = s
            .dcs
            .iter_mut()
            .find(|d| d.dc_id == entry.dc_id && d.is_ipv6() == entry.is_ipv6())
        {
            *existing = entry.clone();
        } else {
            s.dcs.push(entry.clone());
        }
        Ok(())
    }

    fn set_home_dc(&self, dc_id: i32) -> io::Result<()> {
        let mut guard = self.data.lock().unwrap();
        let s = guard.get_or_insert_with(PersistedSession::default);
        s.home_dc_id = dc_id;
        Ok(())
    }

    fn apply_update_state(&self, update: UpdateStateChange) -> io::Result<()> {
        let mut guard = self.data.lock().unwrap();
        let s = guard.get_or_insert_with(PersistedSession::default);
        update.apply_to(&mut s.updates_state);
        Ok(())
    }

    fn cache_peer(&self, peer: &CachedPeer) -> io::Result<()> {
        let mut guard = self.data.lock().unwrap();
        let s = guard.get_or_insert_with(PersistedSession::default);
        if let Some(existing) = s.peers.iter_mut().find(|p| p.id == peer.id) {
            *existing = peer.clone();
        } else {
            s.peers.push(peer.clone());
        }
        Ok(())
    }
}

// StringSessionBackend

/// Portable base64 string session backend.
pub struct StringSessionBackend {
    data: std::sync::Mutex<String>,
}

impl StringSessionBackend {
    /// Seed the backend with an existing session string (as produced by
    /// [`Self::current`]), or an empty string to start fresh.
    pub fn new(s: impl Into<String>) -> Self {
        Self {
            data: std::sync::Mutex::new(s.into()),
        }
    }

    /// The current session, base64-encoded. Updates after every [`save`](SessionBackend::save).
    pub fn current(&self) -> String {
        self.data.lock().unwrap().clone()
    }
}

impl SessionBackend for StringSessionBackend {
    fn save(&self, session: &PersistedSession) -> io::Result<()> {
        *self.data.lock().unwrap() = session.to_string();
        Ok(())
    }

    fn load(&self) -> io::Result<Option<PersistedSession>> {
        let s = self.data.lock().unwrap().clone();
        if s.trim().is_empty() {
            return Ok(None);
        }
        PersistedSession::from_string(&s).map(Some)
    }

    fn delete(&self) -> io::Result<()> {
        *self.data.lock().unwrap() = String::new();
        Ok(())
    }

    fn name(&self) -> &str {
        "string-session"
    }
}

// Tests

/// Portable compact string-session encoding/decoding (V1/V2 binary base64).
///
/// Use via `Client::builder().session_string("ABC...")` which auto-detects
/// the format. Use this module directly only when you need to inspect or
/// construct a [`StringSession`] manually.
pub mod string_session;
pub use string_session::{FullSession, Session, StringSession, StringSessionError};

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dc(id: i32) -> DcEntry {
        DcEntry {
            dc_id: id,
            addr: format!("1.2.3.{id}:443"),
            auth_key: None,
            first_salt: 0,
            time_offset: 0,
            flags: DcFlags::NONE,
        }
    }

    fn make_peer(id: i64, hash: i64) -> CachedPeer {
        CachedPeer {
            id,
            access_hash: hash,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: false,
        }
    }

    // InMemoryBackend: basic save/load

    #[test]
    fn inmemory_load_returns_none_when_empty() {
        let b = InMemoryBackend::new();
        assert!(b.load().unwrap().is_none());
    }

    #[test]
    fn inmemory_save_then_load_round_trips() {
        let b = InMemoryBackend::new();
        let mut s = PersistedSession {
            home_dc_id: 3,
            ..Default::default()
        };
        s.dcs.push(make_dc(3));
        b.save(&s).unwrap();

        let loaded = b.load().unwrap().unwrap();
        assert_eq!(loaded.home_dc_id, 3);
        assert_eq!(loaded.dcs.len(), 1);
    }

    #[test]
    fn inmemory_delete_clears_state() {
        let b = InMemoryBackend::new();
        let s = PersistedSession {
            home_dc_id: 2,
            ..Default::default()
        };
        b.save(&s).unwrap();
        b.delete().unwrap();
        assert!(b.load().unwrap().is_none());
    }

    // InMemoryBackend: granular methods

    #[test]
    fn inmemory_update_dc_inserts_new() {
        let b = InMemoryBackend::new();
        b.update_dc(&make_dc(4)).unwrap();
        let s = b.snapshot().unwrap();
        assert_eq!(s.dcs.len(), 1);
        assert_eq!(s.dcs[0].dc_id, 4);
    }

    #[test]
    fn inmemory_update_dc_replaces_existing() {
        let b = InMemoryBackend::new();
        b.update_dc(&make_dc(2)).unwrap();
        let mut updated = make_dc(2);
        updated.addr = "9.9.9.9:443".to_string();
        b.update_dc(&updated).unwrap();

        let s = b.snapshot().unwrap();
        assert_eq!(s.dcs.len(), 1);
        assert_eq!(s.dcs[0].addr, "9.9.9.9:443");
    }

    #[test]
    fn inmemory_set_home_dc() {
        let b = InMemoryBackend::new();
        b.set_home_dc(5).unwrap();
        assert_eq!(b.snapshot().unwrap().home_dc_id, 5);
    }

    #[test]
    fn inmemory_cache_peer_inserts() {
        let b = InMemoryBackend::new();
        b.cache_peer(&make_peer(100, 0xdeadbeef)).unwrap();
        let s = b.snapshot().unwrap();
        assert_eq!(s.peers.len(), 1);
        assert_eq!(s.peers[0].id, 100);
    }

    #[test]
    fn inmemory_cache_peer_updates_existing() {
        let b = InMemoryBackend::new();
        b.cache_peer(&make_peer(100, 111)).unwrap();
        b.cache_peer(&make_peer(100, 222)).unwrap();
        let s = b.snapshot().unwrap();
        assert_eq!(s.peers.len(), 1);
        assert_eq!(s.peers[0].access_hash, 222);
    }

    // UpdateStateChange

    #[test]
    fn update_state_primary() {
        let mut snap = UpdatesStateSnap {
            pts: 0,
            qts: 0,
            date: 0,
            seq: 0,
            channels: vec![],
        };
        UpdateStateChange::Primary {
            pts: 10,
            date: 20,
            seq: 30,
        }
        .apply_to(&mut snap);
        assert_eq!(snap.pts, 10);
        assert_eq!(snap.date, 20);
        assert_eq!(snap.seq, 30);
        assert_eq!(snap.qts, 0); // untouched
    }

    #[test]
    fn update_state_secondary() {
        let mut snap = UpdatesStateSnap {
            pts: 5,
            qts: 0,
            date: 0,
            seq: 0,
            channels: vec![],
        };
        UpdateStateChange::Secondary { qts: 99 }.apply_to(&mut snap);
        assert_eq!(snap.qts, 99);
        assert_eq!(snap.pts, 5); // untouched
    }

    #[test]
    fn update_state_channel_inserts() {
        let mut snap = UpdatesStateSnap {
            pts: 0,
            qts: 0,
            date: 0,
            seq: 0,
            channels: vec![],
        };
        UpdateStateChange::Channel { id: 12345, pts: 42 }.apply_to(&mut snap);
        assert_eq!(snap.channels, vec![(12345, 42)]);
    }

    #[test]
    fn update_state_channel_updates_existing() {
        let mut snap = UpdatesStateSnap {
            pts: 0,
            qts: 0,
            date: 0,
            seq: 0,
            channels: vec![(12345, 10), (67890, 5)],
        };
        UpdateStateChange::Channel { id: 12345, pts: 99 }.apply_to(&mut snap);
        // First channel updated, second untouched
        assert_eq!(snap.channels[0], (12345, 99));
        assert_eq!(snap.channels[1], (67890, 5));
    }

    #[test]
    fn apply_update_state_via_backend() {
        let b = InMemoryBackend::new();
        b.apply_update_state(UpdateStateChange::Primary {
            pts: 7,
            date: 8,
            seq: 9,
        })
        .unwrap();
        let s = b.snapshot().unwrap();
        assert_eq!(s.updates_state.pts, 7);
    }

    // Default impl (BinaryFileBackend trait shape via InMemory smoke)

    #[test]
    fn default_update_dc_via_trait_object() {
        let b: Box<dyn SessionBackend> = Box::new(InMemoryBackend::new());
        b.update_dc(&make_dc(1)).unwrap();
        b.update_dc(&make_dc(2)).unwrap();
        // Can't call snapshot() on trait object, but save/load must be consistent
        let loaded = b.load().unwrap().unwrap();
        assert_eq!(loaded.dcs.len(), 2);
    }

    // IPv6 tests

    fn make_dc_v6(id: i32) -> DcEntry {
        DcEntry {
            dc_id: id,
            addr: format!("[2001:b28:f23d:f00{}::a]:443", id),
            auth_key: None,
            first_salt: 0,
            time_offset: 0,
            flags: DcFlags::IPV6,
        }
    }

    #[test]
    fn dc_entry_from_parts_ipv4() {
        let dc = DcEntry::from_parts(1, "149.154.175.53", 443, DcFlags::NONE);
        assert_eq!(dc.addr, "149.154.175.53:443");
        assert!(!dc.is_ipv6());
        let sa = dc.socket_addr().unwrap();
        assert_eq!(sa.port(), 443);
    }

    #[test]
    fn dc_entry_from_parts_ipv6() {
        let dc = DcEntry::from_parts(2, "2001:b28:f23d:f001::a", 443, DcFlags::IPV6);
        assert_eq!(dc.addr, "[2001:b28:f23d:f001::a]:443");
        assert!(dc.is_ipv6());
        let sa = dc.socket_addr().unwrap();
        assert_eq!(sa.port(), 443);
    }

    #[test]
    fn persisted_session_dc_for_prefers_ipv6() {
        let mut s = PersistedSession::default();
        s.dcs.push(make_dc(2)); // IPv4
        s.dcs.push(make_dc_v6(2)); // IPv6

        let v6 = s.dc_for(2, true).unwrap();
        assert!(v6.is_ipv6());

        let v4 = s.dc_for(2, false).unwrap();
        assert!(!v4.is_ipv6());
    }

    #[test]
    fn persisted_session_dc_for_falls_back_when_only_ipv4() {
        let mut s = PersistedSession::default();
        s.dcs.push(make_dc(3)); // IPv4 only

        // Asking for IPv6 should fall back to IPv4
        let dc = s.dc_for(3, true).unwrap();
        assert!(!dc.is_ipv6());
    }

    #[test]
    fn persisted_session_all_dcs_for_returns_both() {
        let mut s = PersistedSession::default();
        s.dcs.push(make_dc(1));
        s.dcs.push(make_dc_v6(1));
        s.dcs.push(make_dc(2));

        assert_eq!(s.all_dcs_for(1).count(), 2);
        assert_eq!(s.all_dcs_for(2).count(), 1);
        assert_eq!(s.all_dcs_for(5).count(), 0);
    }

    #[test]
    fn inmemory_ipv4_and_ipv6_coexist() {
        let b = InMemoryBackend::new();
        b.update_dc(&make_dc(2)).unwrap(); // IPv4
        b.update_dc(&make_dc_v6(2)).unwrap(); // IPv6

        let s = b.snapshot().unwrap();
        // Both entries must survive they have different flags
        assert_eq!(s.dcs.iter().filter(|d| d.dc_id == 2).count(), 2);
    }

    #[test]
    fn binary_roundtrip_ipv4_and_ipv6() {
        let mut s = PersistedSession {
            home_dc_id: 2,
            ..Default::default()
        };
        s.dcs.push(make_dc(2));
        s.dcs.push(make_dc_v6(2));

        let bytes = s.to_bytes();
        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.dcs.len(), 2);
        assert_eq!(loaded.dcs.iter().filter(|d| d.is_ipv6()).count(), 1);
        assert_eq!(loaded.dcs.iter().filter(|d| !d.is_ipv6()).count(), 1);
    }

    #[test]
    fn v6_channel_kind_roundtrip_all_variants() {
        let mut s = PersistedSession {
            home_dc_id: 1,
            ..Default::default()
        };
        s.peers.push(CachedPeer {
            id: 1001,
            access_hash: 0xaaaa,
            is_channel: true,
            is_chat: false,
            channel_kind: Some(ChannelKind::Broadcast),
            is_community: false,
        });
        s.peers.push(CachedPeer {
            id: 1002,
            access_hash: 0xbbbb,
            is_channel: true,
            is_chat: false,
            channel_kind: Some(ChannelKind::Megagroup),
            is_community: false,
        });
        s.peers.push(CachedPeer {
            id: 1003,
            access_hash: 0xcccc,
            is_channel: true,
            is_chat: false,
            channel_kind: Some(ChannelKind::Gigagroup),
            is_community: false,
        });
        s.peers.push(CachedPeer {
            id: 1004,
            access_hash: 0xdddd,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: false,
        });

        let bytes = s.to_bytes();
        assert_eq!(bytes[0], 0x08, "version byte must be 8");

        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.peers.len(), 4);

        let p = &loaded.peers[0];
        assert_eq!(p.id, 1001);
        assert_eq!(p.channel_kind, Some(ChannelKind::Broadcast));

        let p = &loaded.peers[1];
        assert_eq!(p.id, 1002);
        assert_eq!(p.channel_kind, Some(ChannelKind::Megagroup));

        let p = &loaded.peers[2];
        assert_eq!(p.id, 1003);
        assert_eq!(p.channel_kind, Some(ChannelKind::Gigagroup));

        let p = &loaded.peers[3];
        assert_eq!(p.id, 1004);
        assert_eq!(p.channel_kind, None);
    }

    #[test]
    fn v7_future_auth_token_roundtrip() {
        let s = PersistedSession {
            home_dc_id: 2,
            future_auth_token: Some(vec![1, 2, 3, 4, 5]),
            ..Default::default()
        };

        let bytes = s.to_bytes();
        assert_eq!(bytes[0], 0x08, "version byte must be 8");

        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.future_auth_token, Some(vec![1, 2, 3, 4, 5]));
    }

    #[test]
    fn v7_future_auth_token_absent() {
        let s = PersistedSession {
            home_dc_id: 2,
            ..Default::default()
        };

        let bytes = s.to_bytes();
        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.future_auth_token, None);
    }

    #[test]
    fn v6_file_without_token_loads_as_none() {
        // Simulate an old v6 file (no future_auth_token bytes at all) by
        // building one by hand and confirming it still loads cleanly.
        let s = PersistedSession {
            home_dc_id: 3,
            ..Default::default()
        };
        let mut bytes = s.to_bytes();
        bytes[0] = 0x06; // downgrade the version byte
        bytes.truncate(bytes.len() - 1); // drop the v7 presence byte we appended

        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.home_dc_id, 3);
        assert_eq!(loaded.future_auth_token, None);
    }

    #[test]
    fn v6_channel_kind_absent_sentinel_roundtrip() {
        // A user peer (not a channel) must survive a v6 encode/decode with kind=None.
        let mut s = PersistedSession {
            home_dc_id: 1,
            ..Default::default()
        };
        s.peers.push(CachedPeer {
            id: 555,
            access_hash: 0x1234,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: false,
        });
        let loaded = PersistedSession::from_bytes(&s.to_bytes()).unwrap();
        assert_eq!(loaded.peers[0].channel_kind, None);
    }

    #[test]
    fn v8_community_flag_roundtrip() {
        let mut s = PersistedSession {
            home_dc_id: 1,
            ..Default::default()
        };
        s.peers.push(CachedPeer {
            id: 2001,
            access_hash: 0xeeee,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: true,
        });
        s.peers.push(CachedPeer {
            id: 2002,
            access_hash: 0xffff,
            is_channel: true,
            is_chat: false,
            channel_kind: Some(ChannelKind::Megagroup),
            is_community: false,
        });

        let bytes = s.to_bytes();
        assert_eq!(bytes[0], 0x08, "version byte must be 8");

        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.peers.len(), 2);
        assert!(loaded.peers[0].is_community);
        assert!(!loaded.peers[1].is_community);
    }

    #[test]
    fn v7_file_without_community_byte_defaults_false() {
        // Hand-build a v7 peer entry (id, access_hash, peer_type, channel_kind)
        // with no is_community byte at all, this is exactly what a genuine
        // pre-v8 session file looks like on disk. Loading it must not fail,
        // and the missing flag must default to `false` rather than garbage.
        let mut bytes = Vec::new();
        bytes.push(0x07u8); // version
        bytes.extend_from_slice(&4i32.to_le_bytes()); // home_dc_id
        bytes.push(0); // dc_count
        bytes.extend_from_slice(&0i32.to_le_bytes()); // pts
        bytes.extend_from_slice(&0i32.to_le_bytes()); // qts
        bytes.extend_from_slice(&0i32.to_le_bytes()); // date
        bytes.extend_from_slice(&0i32.to_le_bytes()); // seq
        bytes.extend_from_slice(&0u16.to_le_bytes()); // channel pts count
        bytes.extend_from_slice(&1u16.to_le_bytes()); // peer count
        bytes.extend_from_slice(&777i64.to_le_bytes()); // id
        bytes.extend_from_slice(&0x99i64.to_le_bytes()); // access_hash
        bytes.push(0); // peer_type: user
        bytes.push(0xFF); // channel_kind: absent
        // no is_community byte here, that's the point of this test
        bytes.extend_from_slice(&0u16.to_le_bytes()); // min_peers count
        bytes.push(0); // future_auth_token: absent

        let loaded = PersistedSession::from_bytes(&bytes).unwrap();
        assert_eq!(loaded.peers.len(), 1);
        assert_eq!(loaded.peers[0].id, 777);
        assert!(!loaded.peers[0].is_community);

        // And the automatic-migration guarantee: the very next save writes v8.
        let resaved = loaded.to_bytes();
        assert_eq!(resaved[0], 0x08, "resave must upgrade to v8");
    }
}

// SqliteBackend

/// SQLite-backed session (via `rusqlite`).
///
/// Enabled with the `sqlite-session` Cargo feature.
///
/// # Schema
///
/// Six tables are created on first open (idempotent):
///
/// | Table          | Purpose                                          |
/// |----------------|--------------------------------------------------|
/// | `meta`         | `home_dc_id` and future scalar values            |
/// | `dcs`          | One row per DC (auth key, address, flags, ...)     |
/// | `update_state` | Single-row pts / qts / date / seq                |
/// | `channel_pts`  | Per-channel pts                                  |
/// | `peers`        | Access-hash cache (includes is_chat flag)        |
/// | `min_peers`    | Min-user message contexts                        |
///
/// # Granular writes
///
/// All [`SessionBackend`] extension methods (`update_dc`, `set_home_dc`,
/// `apply_update_state`, `cache_peer`) issue **single-row SQL statements**
/// instead of the default load-mutate-save round-trip, so they are safe to
/// call frequently (e.g. on every update batch) without performance concerns.
#[cfg(feature = "sqlite-session")]
pub struct SqliteBackend {
    conn: std::sync::Mutex<rusqlite::Connection>,
    label: String,
}

#[cfg(feature = "sqlite-session")]
impl SqliteBackend {
    const SCHEMA: &'static str = "
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous  = NORMAL;

        CREATE TABLE IF NOT EXISTS meta (
            key   TEXT    PRIMARY KEY,
            value INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS dcs (
            dc_id       INTEGER NOT NULL,
            flags       INTEGER NOT NULL DEFAULT 0,
            addr        TEXT    NOT NULL,
            auth_key    BLOB,
            first_salt  INTEGER NOT NULL DEFAULT 0,
            time_offset INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (dc_id, flags)
        );

        CREATE TABLE IF NOT EXISTS update_state (
            id   INTEGER PRIMARY KEY CHECK (id = 1),
            pts  INTEGER NOT NULL DEFAULT 0,
            qts  INTEGER NOT NULL DEFAULT 0,
            date INTEGER NOT NULL DEFAULT 0,
            seq  INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS channel_pts (
            channel_id INTEGER PRIMARY KEY,
            pts        INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS peers (
            id           INTEGER PRIMARY KEY,
            access_hash  INTEGER NOT NULL,
            is_channel   INTEGER NOT NULL DEFAULT 0,
            is_chat      INTEGER NOT NULL DEFAULT 0,
            channel_kind INTEGER,
            is_community INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS min_peers (
            user_id INTEGER PRIMARY KEY,
            peer_id INTEGER NOT NULL,
            msg_id  INTEGER NOT NULL
        );
    ";

    /// Open (or create) the SQLite database at `path`.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let label = path.display().to_string();
        let conn = rusqlite::Connection::open(&path).map_err(io::Error::other)?;
        conn.execute_batch(Self::SCHEMA).map_err(io::Error::other)?;
        Self::migrate_legacy_sqlite_schema(&conn)?;
        Ok(Self {
            conn: std::sync::Mutex::new(conn),
            label,
        })
    }

    /// Open an in-process SQLite database (useful for tests).
    pub fn in_memory() -> io::Result<Self> {
        let conn = rusqlite::Connection::open_in_memory().map_err(io::Error::other)?;
        conn.execute_batch(Self::SCHEMA).map_err(io::Error::other)?;
        Self::migrate_legacy_sqlite_schema(&conn)?;
        Ok(Self {
            conn: std::sync::Mutex::new(conn),
            label: ":memory:".into(),
        })
    }

    fn map_err(e: rusqlite::Error) -> io::Error {
        io::Error::other(e)
    }

    /// Migrate an older database that is missing the is_chat column or the
    /// min_peers table. Safe to call on a fresh database; both operations
    /// are no-ops if the schema is already current.
    fn migrate_legacy_sqlite_schema(conn: &rusqlite::Connection) -> io::Result<()> {
        let mut has_is_chat = false;
        let mut stmt = conn
            .prepare("PRAGMA table_info(peers)")
            .map_err(Self::map_err)?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(Self::map_err)?;
        for col in cols.filter_map(|r| r.ok()) {
            if col == "is_chat" {
                has_is_chat = true;
                break;
            }
        }
        if !has_is_chat {
            conn.execute_batch("ALTER TABLE peers ADD COLUMN is_chat INTEGER NOT NULL DEFAULT 0;")
                .map_err(Self::map_err)?;
        }
        // v6 migration: channel_kind column (NULL = absent/unknown).
        let mut has_channel_kind = false;
        let mut stmt2 = conn
            .prepare("PRAGMA table_info(peers)")
            .map_err(Self::map_err)?;
        let cols2 = stmt2
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(Self::map_err)?;
        for col in cols2.filter_map(|r| r.ok()) {
            if col == "channel_kind" {
                has_channel_kind = true;
                break;
            }
        }
        if !has_channel_kind {
            conn.execute_batch("ALTER TABLE peers ADD COLUMN channel_kind INTEGER;")
                .map_err(Self::map_err)?;
        }
        // v8 migration: is_community column (0 = not a community).
        let mut has_is_community = false;
        let mut stmt3 = conn
            .prepare("PRAGMA table_info(peers)")
            .map_err(Self::map_err)?;
        let cols3 = stmt3
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(Self::map_err)?;
        for col in cols3.filter_map(|r| r.ok()) {
            if col == "is_community" {
                has_is_community = true;
                break;
            }
        }
        if !has_is_community {
            conn.execute_batch(
                "ALTER TABLE peers ADD COLUMN is_community INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(Self::map_err)?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS min_peers (
                user_id INTEGER PRIMARY KEY,
                peer_id INTEGER NOT NULL,
                msg_id  INTEGER NOT NULL
            );",
        )
        .map_err(Self::map_err)?;
        Ok(())
    }

    /// Read the full session out of the database.
    fn read_session(conn: &rusqlite::Connection) -> io::Result<PersistedSession> {
        // home_dc_id
        let home_dc_id: i32 = conn
            .query_row("SELECT value FROM meta WHERE key = 'home_dc_id'", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);

        // future_auth_token
        let future_auth_token: Option<Vec<u8>> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'future_auth_token'",
                [],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .ok();

        // dcs
        let mut stmt = conn
            .prepare("SELECT dc_id, flags, addr, auth_key, first_salt, time_offset FROM dcs")
            .map_err(Self::map_err)?;
        let dcs = stmt
            .query_map([], |row| {
                let dc_id: i32 = row.get(0)?;
                let flags_raw: u8 = row.get(1)?;
                let addr: String = row.get(2)?;
                let key_blob: Option<Vec<u8>> = row.get(3)?;
                let first_salt: i64 = row.get(4)?;
                let time_offset: i32 = row.get(5)?;
                Ok((dc_id, addr, key_blob, first_salt, time_offset, flags_raw))
            })
            .map_err(Self::map_err)?
            .filter_map(|r| r.ok())
            .map(
                |(dc_id, addr, key_blob, first_salt, time_offset, flags_raw)| {
                    let auth_key = key_blob.and_then(|b| {
                        if b.len() == 256 {
                            let mut k = [0u8; 256];
                            k.copy_from_slice(&b);
                            Some(k)
                        } else {
                            None
                        }
                    });
                    DcEntry {
                        dc_id,
                        addr,
                        auth_key,
                        first_salt,
                        time_offset,
                        flags: DcFlags(flags_raw),
                    }
                },
            )
            .collect();

        // update_state
        let updates_state = conn
            .query_row(
                "SELECT pts, qts, date, seq FROM update_state WHERE id = 1",
                [],
                |r| {
                    Ok(UpdatesStateSnap {
                        pts: r.get(0)?,
                        qts: r.get(1)?,
                        date: r.get(2)?,
                        seq: r.get(3)?,
                        channels: vec![],
                    })
                },
            )
            .unwrap_or_default();

        // channel_pts
        let mut ch_stmt = conn
            .prepare("SELECT channel_id, pts FROM channel_pts")
            .map_err(Self::map_err)?;
        let channels: Vec<(i64, i32)> = ch_stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?)))
            .map_err(Self::map_err)?
            .filter_map(|r| r.ok())
            .collect();

        // peers
        let mut peer_stmt = conn
            .prepare(
                "SELECT id, access_hash, is_channel, is_chat, channel_kind, is_community FROM peers",
            )
            .map_err(Self::map_err)?;
        let peers: Vec<CachedPeer> = peer_stmt
            .query_map([], |r| {
                let kind_raw: Option<i32> = r.get(4)?;
                Ok(CachedPeer {
                    id: r.get(0)?,
                    access_hash: r.get(1)?,
                    is_channel: r.get::<_, i32>(2)? != 0,
                    is_chat: r.get::<_, i32>(3)? != 0,
                    channel_kind: kind_raw.and_then(|k| ChannelKind::from_byte(k as u8)),
                    is_community: r.get::<_, i32>(5)? != 0,
                })
            })
            .map_err(Self::map_err)?
            .filter_map(|r| r.ok())
            .collect();

        // min_peers
        let mut min_stmt = conn
            .prepare("SELECT user_id, peer_id, msg_id FROM min_peers")
            .map_err(Self::map_err)?;
        let min_peers: Vec<CachedMinPeer> = min_stmt
            .query_map([], |r| {
                Ok(CachedMinPeer {
                    user_id: r.get(0)?,
                    peer_id: r.get(1)?,
                    msg_id: r.get(2)?,
                })
            })
            .map_err(Self::map_err)?
            .filter_map(|r| r.ok())
            .collect();

        Ok(PersistedSession {
            home_dc_id,
            dcs,
            updates_state: UpdatesStateSnap {
                channels,
                ..updates_state
            },
            peers,
            min_peers,
            future_auth_token,
        })
    }

    /// Write the full session into the database inside a single transaction.
    fn write_session(conn: &rusqlite::Connection, s: &PersistedSession) -> io::Result<()> {
        Self::transact(conn, |conn| Self::write_session_body(conn, s))
    }

    fn transact<T>(
        conn: &rusqlite::Connection,
        f: impl FnOnce(&rusqlite::Connection) -> io::Result<T>,
    ) -> io::Result<T> {
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(Self::map_err)?;
        match f(conn) {
            Ok(v) => {
                conn.execute_batch("COMMIT").map_err(Self::map_err)?;
                Ok(v)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    fn write_session_body(conn: &rusqlite::Connection, s: &PersistedSession) -> io::Result<()> {

        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('home_dc_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![s.home_dc_id],
        )
        .map_err(Self::map_err)?;

        match &s.future_auth_token {
            Some(token) => conn.execute(
                "INSERT INTO meta (key, value) VALUES ('future_auth_token', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![token],
            ),
            None => conn.execute("DELETE FROM meta WHERE key = 'future_auth_token'", []),
        }
        .map_err(Self::map_err)?;

        // Replace all DCs
        conn.execute("DELETE FROM dcs", []).map_err(Self::map_err)?;
        for d in &s.dcs {
            conn.execute(
                "INSERT INTO dcs (dc_id, flags, addr, auth_key, first_salt, time_offset)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    d.dc_id,
                    d.flags.0,
                    d.addr,
                    d.auth_key.as_ref().map(|k| k.as_ref()),
                    d.first_salt,
                    d.time_offset,
                ],
            )
            .map_err(Self::map_err)?;
        }

        // update_state  pts and qts are monotonic: write_session() must never
        // move them backwards. MAX() ensures a stale snapshot cannot overwrite
        // a fresher value committed by apply_update_state().
        let us = &s.updates_state;
        conn.execute(
            "INSERT INTO update_state (id, pts, qts, date, seq) VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
               pts  = MAX(excluded.pts,  update_state.pts),
               qts  = MAX(excluded.qts,  update_state.qts),
               date = excluded.date,
               seq  = excluded.seq",
            rusqlite::params![us.pts, us.qts, us.date, us.seq],
        )
        .map_err(Self::map_err)?;

        conn.execute("DELETE FROM channel_pts", [])
            .map_err(Self::map_err)?;
        for &(cid, cpts) in &us.channels {
            conn.execute(
                "INSERT INTO channel_pts (channel_id, pts) VALUES (?1, ?2)",
                rusqlite::params![cid, cpts],
            )
            .map_err(Self::map_err)?;
        }

        // peers
        conn.execute("DELETE FROM peers", [])
            .map_err(Self::map_err)?;
        for p in &s.peers {
            conn.execute(
                "INSERT INTO peers (id, access_hash, is_channel, is_chat, channel_kind, is_community) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    p.id,
                    p.access_hash,
                    p.is_channel as i32,
                    p.is_chat as i32,
                    p.channel_kind.map(|k| k.to_byte() as i32),
                    p.is_community as i32,
                ],
            )
            .map_err(Self::map_err)?;
        }

        // min_peers
        conn.execute("DELETE FROM min_peers", [])
            .map_err(Self::map_err)?;
        for m in &s.min_peers {
            conn.execute(
                "INSERT INTO min_peers (user_id, peer_id, msg_id) VALUES (?1, ?2, ?3)",
                rusqlite::params![m.user_id, m.peer_id, m.msg_id],
            )
            .map_err(Self::map_err)?;
        }

        Ok(())
    }
}

#[cfg(feature = "sqlite-session")]
impl SessionBackend for SqliteBackend {
    fn save(&self, session: &PersistedSession) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        Self::write_session(&conn, session)
    }

    fn load(&self) -> io::Result<Option<PersistedSession>> {
        let conn = self.conn.lock().unwrap();
        // If meta table is empty, no session has been saved yet.
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM meta", [], |r| r.get(0))
            .map_err(Self::map_err)?;
        if count == 0 {
            return Ok(None);
        }
        Self::read_session(&conn).map(Some)
    }

    fn delete(&self) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        Self::transact(&conn, |conn| {
            conn.execute_batch(
                "DELETE FROM meta;
                 DELETE FROM dcs;
                 DELETE FROM update_state;
                 DELETE FROM channel_pts;
                 DELETE FROM peers;
                 DELETE FROM min_peers;",
            )
            .map_err(Self::map_err)
        })
    }

    fn name(&self) -> &str {
        &self.label
    }

    // Granular overrides (single-row SQL, no full round-trip)

    fn update_dc(&self, entry: &DcEntry) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO dcs (dc_id, flags, addr, auth_key, first_salt, time_offset)
             VALUES (?1, ?6, ?2, ?3, ?4, ?5)
             ON CONFLICT(dc_id, flags) DO UPDATE SET
               addr        = excluded.addr,
               auth_key    = excluded.auth_key,
               first_salt  = excluded.first_salt,
               time_offset = excluded.time_offset",
            rusqlite::params![
                entry.dc_id,
                entry.addr,
                entry.auth_key.as_ref().map(|k| k.as_ref()),
                entry.first_salt,
                entry.time_offset,
                entry.flags.0,
            ],
        )
        .map(|_| ())
        .map_err(Self::map_err)
    }

    fn set_home_dc(&self, dc_id: i32) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('home_dc_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![dc_id],
        )
        .map(|_| ())
        .map_err(Self::map_err)
    }

    fn apply_update_state(&self, update: UpdateStateChange) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        match update {
            UpdateStateChange::All(snap) => {
                conn.execute(
                    "INSERT INTO update_state (id, pts, qts, date, seq) VALUES (1,?1,?2,?3,?4)
                     ON CONFLICT(id) DO UPDATE SET
                       pts=excluded.pts, qts=excluded.qts,
                       date=excluded.date, seq=excluded.seq",
                    rusqlite::params![snap.pts, snap.qts, snap.date, snap.seq],
                )
                .map_err(Self::map_err)?;
                conn.execute("DELETE FROM channel_pts", [])
                    .map_err(Self::map_err)?;
                for &(cid, cpts) in &snap.channels {
                    conn.execute(
                        "INSERT INTO channel_pts (channel_id, pts) VALUES (?1, ?2)",
                        rusqlite::params![cid, cpts],
                    )
                    .map_err(Self::map_err)?;
                }
                Ok(())
            }
            UpdateStateChange::Primary { pts, date, seq } => conn
                .execute(
                    "INSERT INTO update_state (id, pts, qts, date, seq) VALUES (1,?1,0,?2,?3)
                     ON CONFLICT(id) DO UPDATE SET pts=excluded.pts, date=excluded.date,
                     seq=excluded.seq",
                    rusqlite::params![pts, date, seq],
                )
                .map(|_| ())
                .map_err(Self::map_err),
            UpdateStateChange::Secondary { qts } => conn
                .execute(
                    "INSERT INTO update_state (id, pts, qts, date, seq) VALUES (1,0,?1,0,0)
                     ON CONFLICT(id) DO UPDATE SET qts = excluded.qts",
                    rusqlite::params![qts],
                )
                .map(|_| ())
                .map_err(Self::map_err),
            UpdateStateChange::Channel { id, pts } => conn
                .execute(
                    "INSERT INTO channel_pts (channel_id, pts) VALUES (?1, ?2)
                     ON CONFLICT(channel_id) DO UPDATE SET pts = excluded.pts",
                    rusqlite::params![id, pts],
                )
                .map(|_| ())
                .map_err(Self::map_err),
        }
    }

    fn cache_peer(&self, peer: &CachedPeer) -> io::Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO peers (id, access_hash, is_channel, is_chat, channel_kind, is_community) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
               access_hash  = excluded.access_hash,
               is_channel   = excluded.is_channel,
               is_chat      = excluded.is_chat,
               channel_kind = excluded.channel_kind,
               is_community = excluded.is_community",
            rusqlite::params![
                peer.id,
                peer.access_hash,
                peer.is_channel as i32,
                peer.is_chat as i32,
                peer.channel_kind.map(|k| k.to_byte() as i32),
                peer.is_community as i32,
            ],
        )
        .map(|_| ())
        .map_err(Self::map_err)
    }
}

#[cfg(all(test, feature = "sqlite-session"))]
mod sqlite_backend_tests {
    use super::*;

    fn peer(id: i64) -> CachedPeer {
        CachedPeer {
            id,
            access_hash: 1,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: false,
        }
    }

    #[test]
    fn failed_save_rolls_back_and_next_save_works() {
        let b = SqliteBackend::in_memory().unwrap();
        let bad = PersistedSession {
            home_dc_id: 2,
            peers: vec![peer(7), peer(7)],
            ..Default::default()
        };
        assert!(b.save(&bad).is_err());

        let good = PersistedSession {
            home_dc_id: 4,
            ..Default::default()
        };
        b.save(&good).unwrap();
        assert_eq!(b.load().unwrap().unwrap().home_dc_id, 4);
    }

    #[test]
    fn future_auth_token_roundtrip() {
        let b = SqliteBackend::in_memory().unwrap();
        let s = PersistedSession {
            home_dc_id: 2,
            future_auth_token: Some(vec![1, 2, 3, 4, 5]),
            ..Default::default()
        };
        b.save(&s).unwrap();

        let loaded = b.load().unwrap().unwrap();
        assert_eq!(loaded.future_auth_token, Some(vec![1, 2, 3, 4, 5]));
    }

    #[test]
    fn future_auth_token_cleared_on_none() {
        let b = SqliteBackend::in_memory().unwrap();
        let mut s = PersistedSession {
            home_dc_id: 2,
            future_auth_token: Some(vec![9, 9, 9]),
            ..Default::default()
        };
        b.save(&s).unwrap();
        assert_eq!(
            b.load().unwrap().unwrap().future_auth_token,
            Some(vec![9, 9, 9])
        );

        s.future_auth_token = None;
        b.save(&s).unwrap();
        assert_eq!(b.load().unwrap().unwrap().future_auth_token, None);
    }

    #[test]
    fn is_community_roundtrip() {
        let b = SqliteBackend::in_memory().unwrap();
        let mut s = PersistedSession {
            home_dc_id: 2,
            ..Default::default()
        };
        s.peers.push(CachedPeer {
            id: 42,
            access_hash: 0x1111,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: true,
        });
        b.save(&s).unwrap();

        let loaded = b.load().unwrap().unwrap();
        assert_eq!(loaded.peers.len(), 1);
        assert!(loaded.peers[0].is_community);
    }

    #[test]
    fn is_community_migrates_from_legacy_schema() {
        // A database created before the is_community column existed must
        // open cleanly and default every existing peer to `false`.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE dcs (
                 dc_id INTEGER NOT NULL, flags INTEGER NOT NULL DEFAULT 0,
                 addr TEXT NOT NULL, auth_key BLOB,
                 first_salt INTEGER NOT NULL DEFAULT 0, time_offset INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (dc_id, flags)
             );
             CREATE TABLE update_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 pts INTEGER NOT NULL DEFAULT 0, qts INTEGER NOT NULL DEFAULT 0,
                 date INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE channel_pts (channel_id INTEGER PRIMARY KEY, pts INTEGER NOT NULL);
             CREATE TABLE peers (
                 id INTEGER PRIMARY KEY, access_hash INTEGER NOT NULL,
                 is_channel INTEGER NOT NULL DEFAULT 0, is_chat INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO meta (key, value) VALUES ('home_dc_id', 5);
             INSERT INTO peers (id, access_hash, is_channel, is_chat) VALUES (9, 123, 0, 0);",
        )
        .unwrap();

        SqliteBackend::migrate_legacy_sqlite_schema(&conn).unwrap();

        let loaded = SqliteBackend::read_session(&conn).unwrap();
        assert_eq!(loaded.peers.len(), 1);
        assert!(!loaded.peers[0].is_community);
    }
}

// LibSqlBackend

/// libSQL-backed session (Turso / embedded replica / in-process).
///
/// Enabled with the `libsql-session` Cargo feature.
///
/// The libSQL API is async; since [`SessionBackend`] methods are sync we
/// block via `tokio::runtime::Handle::current().block_on(...)`.  Always
/// call from inside a Tokio runtime (i.e. the same runtime as the rest of
/// `ferogram`).
///
/// # Connecting
///
/// | Mode              | Constructor                        |
/// |-------------------|------------------------------------|
/// | Local file        | `LibSqlBackend::open_local(path)`  |
/// | In-memory         | `LibSqlBackend::in_memory()`       |
/// | Turso remote      | `LibSqlBackend::open_remote(url, token)` |
/// | Embedded replica  | `LibSqlBackend::open_replica(path, url, token)` |
#[cfg(feature = "libsql-session")]
pub struct LibSqlBackend {
    conn: libsql::Connection,
    label: String,
}

#[cfg(feature = "libsql-session")]
impl LibSqlBackend {
    const SCHEMA: &'static str = "
        CREATE TABLE IF NOT EXISTS meta (
            key   TEXT    PRIMARY KEY,
            value INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS dcs (
            dc_id       INTEGER NOT NULL,
            flags       INTEGER NOT NULL DEFAULT 0,
            addr        TEXT    NOT NULL,
            auth_key    BLOB,
            first_salt  INTEGER NOT NULL DEFAULT 0,
            time_offset INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (dc_id, flags)
        );
        CREATE TABLE IF NOT EXISTS update_state (
            id   INTEGER PRIMARY KEY CHECK (id = 1),
            pts  INTEGER NOT NULL DEFAULT 0,
            qts  INTEGER NOT NULL DEFAULT 0,
            date INTEGER NOT NULL DEFAULT 0,
            seq  INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS channel_pts (
            channel_id INTEGER PRIMARY KEY,
            pts        INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS peers (
            id          INTEGER PRIMARY KEY,
            access_hash INTEGER NOT NULL,
            is_channel  INTEGER NOT NULL DEFAULT 0,
            is_chat     INTEGER NOT NULL DEFAULT 0,
            channel_kind INTEGER,
            is_community INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS min_peers (
            user_id INTEGER PRIMARY KEY,
            peer_id INTEGER NOT NULL,
            msg_id  INTEGER NOT NULL
        );
    ";

    fn block<F, T>(fut: F) -> io::Result<T>
    where
        F: std::future::Future<Output = Result<T, libsql::Error>>,
    {
        tokio::runtime::Handle::current()
            .block_on(fut)
            .map_err(io::Error::other)
    }

    async fn apply_schema(conn: &libsql::Connection) -> Result<(), libsql::Error> {
        conn.execute_batch(Self::SCHEMA).await?;
        // v6 migration: add channel_kind column to existing databases.
        // libSQL does not support PRAGMA table_info the same way, so we use a
        // best-effort ALTER TABLE that is silently ignored if the column exists.
        let _ = conn
            .execute_batch("ALTER TABLE peers ADD COLUMN channel_kind INTEGER;")
            .await;
        // v8 migration: add is_community column to existing databases.
        let _ = conn
            .execute_batch("ALTER TABLE peers ADD COLUMN is_community INTEGER NOT NULL DEFAULT 0;")
            .await;
        Ok(())
    }

    /// Open a local file database.
    pub fn open_local(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let label = path.display().to_string();
        let db = Self::block(async { libsql::Builder::new_local(path).build().await })?;
        let conn = Self::block(async { db.connect() }).map_err(io::Error::other)?;
        Self::block(Self::apply_schema(&conn))?;
        Ok(Self { conn, label })
    }

    /// Open an in-process in-memory database (useful for tests).
    pub fn in_memory() -> io::Result<Self> {
        let db = Self::block(async { libsql::Builder::new_local(":memory:").build().await })?;
        let conn = Self::block(async { db.connect() }).map_err(io::Error::other)?;
        Self::block(Self::apply_schema(&conn))?;
        Ok(Self {
            conn,
            label: ":memory:".into(),
        })
    }

    /// Connect to a remote Turso database.
    #[cfg(feature = "libsql-remote-session")]
    pub fn open_remote(url: impl Into<String>, auth_token: impl Into<String>) -> io::Result<Self> {
        let url = url.into();
        let label = url.clone();
        let db = Self::block(async {
            libsql::Builder::new_remote(url, auth_token.into())
                .build()
                .await
        })?;
        let conn = Self::block(async { db.connect() }).map_err(io::Error::other)?;
        Self::block(Self::apply_schema(&conn))?;
        Ok(Self { conn, label })
    }

    /// Open an embedded replica (local file + Turso remote sync).
    #[cfg(feature = "libsql-remote-session")]
    pub fn open_replica(
        path: impl Into<PathBuf>,
        url: impl Into<String>,
        auth_token: impl Into<String>,
    ) -> io::Result<Self> {
        let path = path.into();
        let url = url.into();
        let auth_token = auth_token.into();
        let label = format!("{} (replica of {})", path.display(), url);
        let db = Self::block(async {
            libsql::Builder::new_remote_replica(path, url, auth_token)
                .build()
                .await
        })?;
        let conn = Self::block(async { db.connect() }).map_err(io::Error::other)?;
        Self::block(Self::apply_schema(&conn))?;
        Ok(Self { conn, label })
    }

    async fn read_session_async(
        conn: &libsql::Connection,
    ) -> Result<PersistedSession, libsql::Error> {
        // home_dc_id
        let home_dc_id: i32 = conn
            .query("SELECT value FROM meta WHERE key = 'home_dc_id'", ())
            .await?
            .next()
            .await?
            .map(|r| r.get::<i32>(0))
            .transpose()?
            .unwrap_or(0);

        // future_auth_token
        let future_auth_token: Option<Vec<u8>> = conn
            .query("SELECT value FROM meta WHERE key = 'future_auth_token'", ())
            .await?
            .next()
            .await?
            .map(|r| r.get::<Vec<u8>>(0))
            .transpose()?;

        // dcs
        let mut rows = conn
            .query(
                "SELECT dc_id, flags, addr, auth_key, first_salt, time_offset FROM dcs",
                (),
            )
            .await?;
        let mut dcs = Vec::new();
        while let Some(row) = rows.next().await? {
            let dc_id: i32 = row.get(0)?;
            let flags_raw: u8 = row.get::<i64>(1)? as u8;
            let addr: String = row.get(2)?;
            let key_blob: Option<Vec<u8>> = row.get(3)?;
            let first_salt: i64 = row.get(4)?;
            let time_offset: i32 = row.get(5)?;
            let auth_key = match key_blob {
                Some(b) if b.len() == 256 => {
                    let mut k = [0u8; 256];
                    k.copy_from_slice(&b);
                    Some(k)
                }
                Some(b) => {
                    return Err(libsql::Error::Misuse(format!(
                        "auth_key blob must be 256 bytes, got {}",
                        b.len()
                    )));
                }
                None => None,
            };
            dcs.push(DcEntry {
                dc_id,
                addr,
                auth_key,
                first_salt,
                time_offset,
                flags: DcFlags(flags_raw),
            });
        }

        // update_state
        let mut us_row = conn
            .query(
                "SELECT pts, qts, date, seq FROM update_state WHERE id = 1",
                (),
            )
            .await?;
        let updates_state = if let Some(r) = us_row.next().await? {
            UpdatesStateSnap {
                pts: r.get(0)?,
                qts: r.get(1)?,
                date: r.get(2)?,
                seq: r.get(3)?,
                channels: vec![],
            }
        } else {
            UpdatesStateSnap::default()
        };

        // channel_pts
        let mut ch_rows = conn
            .query("SELECT channel_id, pts FROM channel_pts", ())
            .await?;
        let mut channels = Vec::new();
        while let Some(r) = ch_rows.next().await? {
            channels.push((r.get::<i64>(0)?, r.get::<i32>(1)?));
        }

        // peers
        let mut peer_rows = conn
            .query(
                "SELECT id, access_hash, is_channel, is_chat, channel_kind, is_community FROM peers",
                (),
            )
            .await?;
        let mut peers = Vec::new();
        while let Some(r) = peer_rows.next().await? {
            let kind_raw: Option<i32> = r.get(4).ok();
            let is_community: i32 = r.get(5).unwrap_or(0);
            peers.push(CachedPeer {
                id: r.get(0)?,
                access_hash: r.get(1)?,
                is_channel: r.get::<i32>(2)? != 0,
                is_chat: r.get::<i32>(3)? != 0,
                channel_kind: kind_raw.and_then(|k| ChannelKind::from_byte(k as u8)),
                is_community: is_community != 0,
            });
        }

        // min_peers
        let mut min_rows = conn
            .query("SELECT user_id, peer_id, msg_id FROM min_peers", ())
            .await?;
        let mut min_peers = Vec::new();
        while let Some(r) = min_rows.next().await? {
            min_peers.push(CachedMinPeer {
                user_id: r.get(0)?,
                peer_id: r.get(1)?,
                msg_id: r.get(2)?,
            });
        }

        Ok(PersistedSession {
            home_dc_id,
            dcs,
            updates_state: UpdatesStateSnap {
                channels,
                ..updates_state
            },
            peers,
            min_peers,
            future_auth_token,
        })
    }

    async fn write_session_async(
        conn: &libsql::Connection,
        s: &PersistedSession,
    ) -> Result<(), libsql::Error> {
        Self::transact(conn, Self::write_session_body(conn, s)).await
    }

    async fn transact<F>(conn: &libsql::Connection, body: F) -> Result<(), libsql::Error>
    where
        F: std::future::Future<Output = Result<(), libsql::Error>>,
    {
        conn.execute_batch("BEGIN IMMEDIATE").await?;
        match body.await {
            Ok(()) => conn.execute_batch("COMMIT").await.map(|_| ()),
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK").await;
                Err(e)
            }
        }
    }

    async fn write_session_body(
        conn: &libsql::Connection,
        s: &PersistedSession,
    ) -> Result<(), libsql::Error> {

        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('home_dc_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            libsql::params![s.home_dc_id],
        )
        .await?;

        match &s.future_auth_token {
            Some(token) => {
                conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('future_auth_token', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    libsql::params![token.clone()],
                )
                .await?
            }
            None => {
                conn.execute("DELETE FROM meta WHERE key = 'future_auth_token'", ())
                    .await?
            }
        };

        conn.execute("DELETE FROM dcs", ()).await?;
        for d in &s.dcs {
            conn.execute(
                "INSERT INTO dcs (dc_id, flags, addr, auth_key, first_salt, time_offset)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                libsql::params![
                    d.dc_id,
                    d.flags.0 as i64,
                    d.addr.clone(),
                    d.auth_key.map(|k| k.to_vec()),
                    d.first_salt,
                    d.time_offset,
                ],
            )
            .await?;
        }

        let us = &s.updates_state;
        conn.execute(
            "INSERT INTO update_state (id, pts, qts, date, seq) VALUES (1,?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET
               pts  = MAX(excluded.pts,  update_state.pts),
               qts  = MAX(excluded.qts,  update_state.qts),
               date = excluded.date,
               seq  = excluded.seq",
            libsql::params![us.pts, us.qts, us.date, us.seq],
        )
        .await?;

        conn.execute("DELETE FROM channel_pts", ()).await?;
        for &(cid, cpts) in &us.channels {
            conn.execute(
                "INSERT INTO channel_pts (channel_id, pts) VALUES (?1,?2)",
                libsql::params![cid, cpts],
            )
            .await?;
        }

        conn.execute("DELETE FROM peers", ()).await?;
        for p in &s.peers {
            conn.execute(
                "INSERT INTO peers (id, access_hash, is_channel, is_chat, channel_kind, is_community) VALUES (?1,?2,?3,?4,?5,?6)",
                libsql::params![
                    p.id,
                    p.access_hash,
                    p.is_channel as i32,
                    p.is_chat as i32,
                    p.channel_kind.map(|k| k.to_byte() as i32),
                    p.is_community as i32,
                ],
            )
            .await?;
        }

        conn.execute("DELETE FROM min_peers", ()).await?;
        for m in &s.min_peers {
            conn.execute(
                "INSERT INTO min_peers (user_id, peer_id, msg_id) VALUES (?1,?2,?3)",
                libsql::params![m.user_id, m.peer_id, m.msg_id],
            )
            .await?;
        }

        Ok(())
    }
}

#[cfg(feature = "libsql-session")]
impl SessionBackend for LibSqlBackend {
    fn save(&self, session: &PersistedSession) -> io::Result<()> {
        let conn = self.conn.clone();
        let session = session.clone();
        Self::block(async move { Self::write_session_async(&conn, &session).await })
    }

    fn load(&self) -> io::Result<Option<PersistedSession>> {
        let conn = self.conn.clone();
        let count: i64 = Self::block(async move {
            let mut rows = conn.query("SELECT COUNT(*) FROM meta", ()).await?;
            Ok::<i64, libsql::Error>(rows.next().await?.and_then(|r| r.get(0).ok()).unwrap_or(0))
        })?;
        if count == 0 {
            return Ok(None);
        }
        let conn = self.conn.clone();
        Self::block(async move { Self::read_session_async(&conn).await }).map(Some)
    }

    fn delete(&self) -> io::Result<()> {
        let conn = self.conn.clone();
        Self::block(async move {
            Self::transact(&conn, async {
                conn.execute_batch(
                    "DELETE FROM meta;
                     DELETE FROM dcs;
                     DELETE FROM update_state;
                     DELETE FROM channel_pts;
                     DELETE FROM peers;
                     DELETE FROM min_peers;",
                )
                .await
                .map(|_| ())
            })
            .await
        })
    }

    fn name(&self) -> &str {
        &self.label
    }

    // Granular overrides

    fn update_dc(&self, entry: &DcEntry) -> io::Result<()> {
        let conn = self.conn.clone();
        let (dc_id, addr, key, salt, off, flags) = (
            entry.dc_id,
            entry.addr.clone(),
            entry.auth_key.map(|k| k.to_vec()),
            entry.first_salt,
            entry.time_offset,
            entry.flags.0 as i64,
        );
        Self::block(async move {
            conn.execute(
                "INSERT INTO dcs (dc_id, flags, addr, auth_key, first_salt, time_offset)
                 VALUES (?1,?6,?2,?3,?4,?5)
                 ON CONFLICT(dc_id, flags) DO UPDATE SET
                   addr=excluded.addr, auth_key=excluded.auth_key,
                   first_salt=excluded.first_salt, time_offset=excluded.time_offset",
                libsql::params![dc_id, addr, key, salt, off, flags],
            )
            .await
            .map(|_| ())
        })
    }

    fn set_home_dc(&self, dc_id: i32) -> io::Result<()> {
        let conn = self.conn.clone();
        Self::block(async move {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('home_dc_id',?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                libsql::params![dc_id],
            )
            .await
            .map(|_| ())
        })
    }

    fn apply_update_state(&self, update: UpdateStateChange) -> io::Result<()> {
        let conn = self.conn.clone();
        Self::block(async move {
            match update {
                UpdateStateChange::All(snap) => {
                    conn.execute(
                        "INSERT INTO update_state (id,pts,qts,date,seq) VALUES (1,?1,?2,?3,?4)
                         ON CONFLICT(id) DO UPDATE SET pts=excluded.pts,qts=excluded.qts,
                         date=excluded.date,seq=excluded.seq",
                        libsql::params![snap.pts, snap.qts, snap.date, snap.seq],
                    )
                    .await?;
                    conn.execute("DELETE FROM channel_pts", ()).await?;
                    for &(cid, cpts) in &snap.channels {
                        conn.execute(
                            "INSERT INTO channel_pts (channel_id,pts) VALUES (?1,?2)",
                            libsql::params![cid, cpts],
                        )
                        .await?;
                    }
                    Ok(())
                }
                UpdateStateChange::Primary { pts, date, seq } => conn
                    .execute(
                        "INSERT INTO update_state (id,pts,qts,date,seq) VALUES (1,?1,0,?2,?3)
                         ON CONFLICT(id) DO UPDATE SET pts=excluded.pts,date=excluded.date,
                         seq=excluded.seq",
                        libsql::params![pts, date, seq],
                    )
                    .await
                    .map(|_| ()),
                UpdateStateChange::Secondary { qts } => conn
                    .execute(
                        "INSERT INTO update_state (id,pts,qts,date,seq) VALUES (1,0,?1,0,0)
                         ON CONFLICT(id) DO UPDATE SET qts=excluded.qts",
                        libsql::params![qts],
                    )
                    .await
                    .map(|_| ()),
                UpdateStateChange::Channel { id, pts } => conn
                    .execute(
                        "INSERT INTO channel_pts (channel_id,pts) VALUES (?1,?2)
                         ON CONFLICT(channel_id) DO UPDATE SET pts=excluded.pts",
                        libsql::params![id, pts],
                    )
                    .await
                    .map(|_| ()),
            }
        })
    }

    fn cache_peer(&self, peer: &CachedPeer) -> io::Result<()> {
        let conn = self.conn.clone();
        let (id, hash, is_ch, is_ct, kind, is_comm) = (
            peer.id,
            peer.access_hash,
            peer.is_channel as i32,
            peer.is_chat as i32,
            peer.channel_kind.map(|k| k.to_byte() as i32),
            peer.is_community as i32,
        );
        Self::block(async move {
            conn.execute(
                "INSERT INTO peers (id,access_hash,is_channel,is_chat,channel_kind,is_community) VALUES (?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(id) DO UPDATE SET
                   access_hash=excluded.access_hash,
                   is_channel=excluded.is_channel,
                   is_chat=excluded.is_chat,
                   channel_kind=excluded.channel_kind,
                   is_community=excluded.is_community",
                libsql::params![id, hash, is_ch, is_ct, kind, is_comm],
            )
            .await
            .map(|_| ())
        })
    }
}

#[cfg(all(test, feature = "libsql-session"))]
mod libsql_backend_tests {
    use super::*;

    async fn open_in_memory() -> libsql::Connection {
        let db = libsql::Builder::new_local(":memory:")
            .build()
            .await
            .unwrap();
        let conn = db.connect().unwrap();
        LibSqlBackend::apply_schema(&conn).await.unwrap();
        conn
    }

    #[tokio::test]
    async fn failed_save_rolls_back_and_next_save_works() {
        let conn = open_in_memory().await;
        let peer = |id| CachedPeer {
            id,
            access_hash: 1,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: false,
        };
        let bad = PersistedSession {
            home_dc_id: 2,
            peers: vec![peer(7), peer(7)],
            ..Default::default()
        };
        assert!(LibSqlBackend::write_session_async(&conn, &bad).await.is_err());

        let good = PersistedSession {
            home_dc_id: 4,
            ..Default::default()
        };
        LibSqlBackend::write_session_async(&conn, &good).await.unwrap();
        let loaded = LibSqlBackend::read_session_async(&conn).await.unwrap();
        assert_eq!(loaded.home_dc_id, 4);
    }

    #[tokio::test]
    async fn future_auth_token_roundtrip() {
        let conn = open_in_memory().await;
        let mut s = PersistedSession {
            home_dc_id: 2,
            future_auth_token: Some(vec![1, 2, 3, 4, 5]),
            ..Default::default()
        };
        LibSqlBackend::write_session_async(&conn, &s).await.unwrap();

        let loaded = LibSqlBackend::read_session_async(&conn).await.unwrap();
        assert_eq!(loaded.future_auth_token, Some(vec![1, 2, 3, 4, 5]));
    }

    #[tokio::test]
    async fn future_auth_token_cleared_on_none() {
        let conn = open_in_memory().await;
        let mut s = PersistedSession {
            home_dc_id: 2,
            future_auth_token: Some(vec![9, 9, 9]),
            ..Default::default()
        };
        LibSqlBackend::write_session_async(&conn, &s).await.unwrap();
        let loaded = LibSqlBackend::read_session_async(&conn).await.unwrap();
        assert_eq!(loaded.future_auth_token, Some(vec![9, 9, 9]));

        s.future_auth_token = None;
        LibSqlBackend::write_session_async(&conn, &s).await.unwrap();
        let loaded = LibSqlBackend::read_session_async(&conn).await.unwrap();
        assert_eq!(loaded.future_auth_token, None);
    }

    #[tokio::test]
    async fn is_community_roundtrip() {
        let conn = open_in_memory().await;
        let mut s = PersistedSession {
            home_dc_id: 2,
            ..Default::default()
        };
        s.peers.push(CachedPeer {
            id: 42,
            access_hash: 0x1111,
            is_channel: false,
            is_chat: false,
            channel_kind: None,
            is_community: true,
        });
        LibSqlBackend::write_session_async(&conn, &s).await.unwrap();

        let loaded = LibSqlBackend::read_session_async(&conn).await.unwrap();
        assert_eq!(loaded.peers.len(), 1);
        assert!(loaded.peers[0].is_community);
    }
}

#[cfg(test)]
mod save_permission_tests {
    use super::*;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ferogram-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_save_creates_0600_and_keeps_it() {
        let dir = scratch_dir("perm");
        let path = dir.join("s.session");
        PersistedSession::default().save_owner_only(&path).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        PersistedSession::default().save_owner_only(&path).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn backend_is_off_by_default_and_honours_the_option() {
        let dir = scratch_dir("backend");

        let plain = dir.join("plain.session");
        BinaryFileBackend::new(&plain)
            .save(&PersistedSession::default())
            .unwrap();
        let plain_mode = mode_of(&plain);
        // Same result as a bare PersistedSession::save, i.e. the umask decides.
        let reference = dir.join("reference.session");
        PersistedSession::default().save(&reference).unwrap();
        assert_eq!(plain_mode, mode_of(&reference));

        let private = dir.join("private.session");
        BinaryFileBackend::new(&private)
            .owner_only(true)
            .save(&PersistedSession::default())
            .unwrap();
        assert_eq!(mode_of(&private), 0o600);
        assert!(
            BinaryFileBackend::new(&private)
                .owner_only(true)
                .load()
                .unwrap()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_only_save_skips_leftover_temp_files() {
        let dir = scratch_dir("stale");
        let path = dir.join("s.session");
        for n in 0..8 {
            let _ = std::fs::write(path.with_extension(format!("{n}.private.tmp")), b"stale");
        }
        PersistedSession::default().save_owner_only(&path).unwrap();
        assert!(PersistedSession::load(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
