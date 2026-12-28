<div align="center">

# Ferogram

A Native, Elegant MTProto Framework for Rust

[![Crates.io](https://img.shields.io/crates/v/ferogram?style=flat-square&logo=rust&logoColor=white&color=F97316)](https://crates.io/crates/ferogram)
[![docs.rs](https://img.shields.io/badge/docs.rs-ferogram-5865F2?style=flat-square&logo=docs.rs&logoColor=white)](https://docs.rs/ferogram)
[![Dependencies](https://img.shields.io/badge/Dependencies-Up%20to%20date-14B8A6?style=flat-square)](https://deps.rs/repo/github/ankit-chaubey/ferogram)
[![License](https://img.shields.io/badge/License-MIT%20%7C%20Apache--2.0-64748B?style=flat-square)](https://github.com/ankit-chaubey/ferogram/blob/main/LICENSE-MIT)
[![TL Layer](https://img.shields.io/badge/TL%20Layer-237-8B5CF6?style=flat-square)](https://core.telegram.org/schema)
[![Telegram Channel](https://img.shields.io/badge/Channel-Ferogram-06B6D4?style=flat-square&logo=telegram&logoColor=white)](https://t.me/Ferogram)
[![Telegram Chat](https://img.shields.io/badge/Chat-FerogramChat-06B6D4?style=flat-square&logo=telegram&logoColor=white)](https://t.me/FerogramChat)

Built by **[Ankit Chaubey](https://github.com/ankit-chaubey)**

</div>

## Overview

**Modern APIs.** **Native MTProto.** Ferogram helps you build **fast**, **powerful** Telegram applications for both bots and user accounts without compromising on flexibility.

From messaging and media to transfers, calls, MTProxy, and much more, Ferogram brings everything together in one elegant framework.

This is the main client crate and the recommended starting point for new projects. It brings together the core functionality of Ferogram, while individual workspace crates can also be used independently if you need a specific component.

<details>
<summary><b>Contents</b></summary>

- [Getting started](#getting-started)
- [Quick start](#quick-start)
- [Python support](#python-support)
- [Other languages](#other-languages)
- [Features](#features)
- [Connecting](#connecting)
- [Session backends](#session-backends)
- [Transport and proxy](#transport-and-proxy)
- [Raw API](#raw-api)
- [Error handling](#error-handling)
- [Shutdown](#shutdown)
- [Cargo features](#cargo-features)
- [Secret chats](#secret-chats)
- [Voice and video calls](#voice-and-video-calls)
- [Crates](#crates)
- [AI usage](#ai-usage)
- [Community and links](#community-and-links)
- [Who's Using Ferogram?](#whos-using-ferogram)
- [License](#license)

</details>

---

## Getting started

```toml
[dependencies]
ferogram = "0.7.0-rc1"
tokio    = { version = "1.53", features = ["full"] }
anyhow   = "1"   # used by the examples below, optional
```

Ferogram uses Tokio internally, so your application must run inside an active Tokio runtime. Tokio is not re-exported by Ferogram.

Development on GitHub moves faster than crates.io. If you need something from `main`, you can point directly to a specific commit:

```toml
ferogram = { git = "https://github.com/ankit-chaubey/ferogram", rev = "COMMIT_SHA" }
```

Otherwise, stable from crates.io is the safe default.

---

## Quick start

### User account

```rust
use ferogram::Client;

const API_ID: i32 = 0;      // from https://my.telegram.org
const API_HASH: &str = "";  // from https://my.telegram.org

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (client, _) = Client::quick_connect("my.session", API_ID, API_HASH).await?;

    client.send_message("me", "Hello from ferogram!").await?;
    Ok(())
}
```
<details>
<summary><b>Bot Accounts</b></summary>

```rust
use ferogram::{Client, update::Update};

const API_ID: i32 = 0;
const API_HASH: &str = "";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (client, _) = Client::quick_connect("bot.session", API_ID, API_HASH).await?;

    let mut stream = client.stream_updates();
    while let Some(upd) = stream.next().await {
        if let Update::NewMessage(msg) = upd {
            if !msg.outgoing() {
                msg.reply(msg.text().unwrap_or_default()).await.ok();
            }
        }
    }
    Ok(())
}
```

More in the [examples](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram/examples), from sending a single message to a full FSM order bot. The examples README also explains when to use `quick_connect` and when to use `Client::builder()`.

</details>

---

## Python support

Prefer Python? Ferogram also provides Python bindings with a familiar API, while networking, encryption, transport, and session management remain in the Rust core.

Explore the [ferogram-py](https://github.com/ankit-chaubey/ferogram-py) repository and its [architecture](https://github.com/ankit-chaubey/ferogram-py/blob/main/assets/architecture.svg).

Install it from [PyPI](https://pypi.org/project/ferogram). Pre-built wheels are available for supported platforms, so you don't need a Rust toolchain.

```bash
pip install ferogram
```

---

## Other languages

The [`ferogram-ffi`](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram-ffi) crate exposes ferogram as a small C ABI: one shared library, one header, and a JSON schema of every Telegram function. Any language that can load a shared library can use it, and prebuilt libraries for Linux, macOS, Windows, Android and iOS are published in the [ferogram bindings releases](https://github.com/ferogram-dev/bindings/releases).

Ready-made wrappers for Python, Kotlin, Java, Go, Node.js / TypeScript and C++ live in [ferogram bindings](https://github.com/ferogram-dev/bindings). They are built from the [ferogram repository](https://github.com/ankit-chaubey/ferogram).

---

## Features

- **Rich messaging**: text, media, albums, polls, dice, games, reactions, scheduled messages.
- **HTML & Markdown**: full parse and generate support for both formats.
- **Inline & reply keyboards**: buttons, callbacks, inline mode.
- **Dispatcher & filters**: a flexible update dispatcher with composable filters (`&`, `|`, `!`) for expressive, maintainable handlers.
- **FSM**: type-safe finite state machine for multi-step conversations.
- **Middleware**: rate limiting, tracing, panic recovery.
- **TgCalls**: voice and video calling (group, P2P, conference, screen share, audio and video), wrapping Telegram's native calling stack in a Rust API via the [tgcalls](https://crates.io/crates/tgcalls) crate.
- **Transfers**: concurrent uploads and downloads with pause, resume, cancel and progress tracking, plus checkpointed transfers that survive crashes. CDN downloads are opt-in through `Client::download_file_cdn`.
- **Session backends**: binary file storage by default, with built-in support for SQLite, LibSQL (Turso), in-memory and base64 string sessions. Custom backends can be implemented via `SessionBackend`.
- **MTProxy**: native support for Classic, DD, and FakeTLS transports, via link or manual config.
- **SOCKS5 & transport probing**: SOCKS5 with optional authentication and transport racing to select the fastest available connection.
- **Secret chats**: end-to-end encrypted chats, text and media, behind the `e2e` feature.
- **Raw API**: access the complete Telegram MTProto API by invoking any TL function directly with `client.invoke()`, giving you full control whenever the high-level API doesn't cover a use case.

And much more throughout the codebase. See the [features](https://github.com/ankit-chaubey/ferogram/blob/main/FEATURES.md) for a quick overview of available features and method signatures. If something is missing, feel free to open a feature request or discuss it in [@FerogramChat](https://t.me/FerogramChat).

---

## Connecting

`quick_connect` is the fast path. For more control over the connection, use the builder:

```rust
use ferogram::Client;

let (client, _shutdown) = Client::builder()
    .api_id(12345)
    .api_hash("your_api_hash")
    .session("my.session")
    .catch_up(true)
    .connect()
    .await?;
```

`.catch_up(true)` replays missed updates after a reconnect. `.retry_policy(...)` and `.restart_policy(...)` let you customize retry and reconnect behavior.

## Session backends

Sessions are stored in a binary file by default. SQLite, LibSQL (Turso), in-memory and base64 string backends are built in, and you can plug in your own via `SessionBackend`. See [`ferogram-session`](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram-session) for usage and setup.

## Transport and proxy

Abridged, Obfuscated and FakeTLS transports, MTProxy links, SOCKS5, transport probing and resilient connect are all configured on the builder. See [`ferogram-connect`](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram-connect) for details.

## Raw API

When the high-level API isn't enough, `client.invoke()` takes any TL function directly (the current layer is exposed as `tl::LAYER`). It's the escape hatch, not the normal path, but it's always there.

<details>
<summary><b>Example: Set bot commands</b></summary>

```rust
use ferogram::tl;

let req = tl::functions::bots::SetBotCommands {
    scope: tl::enums::BotCommandScope::Default(tl::types::BotCommandScopeDefault {}),
    lang_code: "en".into(),
    commands: vec![tl::enums::BotCommand::BotCommand(tl::types::BotCommand {
        command: "start".into(),
        description: "Start the bot".into(),
    })],
};
client.invoke(&req).await?;
client.invoke_on_dc(2, &req).await?;  // target a specific DC
```

See [`ferogram-tl-types`](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram-tl-types) for all generated types and functions.

</details>

## Error handling

```rust
use ferogram::{InvocationError, RpcError};

match client.send_message("@peer", "Hi").await {
    Ok(()) => {}
    Err(InvocationError::Rpc(RpcError { code, message, .. })) => {
        eprintln!("Telegram error {code}: {message}");
    }
    Err(InvocationError::Io(e)) => eprintln!("I/O: {e}"),
    Err(e) => eprintln!("{e}"),
}
```

Ferogram handles FLOOD_WAIT errors according to its configured retry policy. You can disable automatic retries by using NoRetries:

```rust
use ferogram::retry::NoRetries;
Client::builder().retry_policy(Arc::new(NoRetries))
```

## Shutdown

```rust
let (client, shutdown) = Client::builder()...connect().await?;

// Graceful shutdown
shutdown.cancel();

// Or disconnect immediately
client.disconnect();
```

---

## Cargo features

Optional features are disabled by default.

| Feature | What it enables |
| --- | --- |
| `derive` | `#[derive(FsmState)]` and related proc-macros |
| `fsm` | Finite-state-machine dispatcher helpers |
| `parsers` / `html` | HTML and Markdown parsing (`ParseMode`, entity building) |
| `html5ever` | Stricter, more spec-compliant HTML parsing |
| `sqlite-session` | SQLite session storage |
| `libsql-session` | LibSQL session storage (local file or embedded replica) |
| `libsql-remote-session` | Remote LibSQL/Turso storage with replication |
| `serde` | `Serialize`/`Deserialize` on session types, for custom backends |
| `e2e` | Secret chats, re-exported as `ferogram::e2e` |
| `socks5` | SOCKS5 proxy support |
| `resilient-connect` | DNS-over-HTTPS and special-config fallback for censored networks |
| `metrics` | RPC and connection instrumentation via the `metrics` crate |
| `metadata` | Read title, artist, duration and cover art from audio on upload |
| `experimental` | Experimental transfer APIs, such as resumable transfers |
| `parser` / `codegen` | Re-export the TL parser or code generator for custom tooling |

## Secret chats

Secret chats (end-to-end encrypted) are available behind the `e2e` feature, built on the [`ferogram-e2e`](https://crates.io/crates/ferogram-e2e) crate:

```toml
ferogram = { version = "0.6", features = ["e2e"] }
```

```rust
use ferogram::e2e::{E2eClient, E2eClientExt};

// Chats are kept in `mybot.e2e` next to the session, so they survive restarts.
let e2e = E2eClient::for_session(client.clone(), "mybot.session")?;
let chat_id = e2e.request_secret_chat("@username").await?;
```

Feed updates in with `e2e.handle_client_update(&update)` and send with `e2e.send_text(chat_id, "hello", 0)`. See the [`secret_chat` example](https://github.com/ankit-chaubey/ferogram/blob/main/ferogram/examples/README.md#secret_chatrs) and the [secret chats guide](https://book.ferogram.dev/advanced/secret-chats.html).

## Voice and video calls

Group, P2P and conference calls with audio and video are handled by the [tgcalls](https://crates.io/crates/tgcalls) crate, which integrates ferogram with the official [ntgcalls](https://crates.io/crates/ntgcalls) Rust bindings.

## Crates

Most users only need the main `ferogram` crate. Individual workspace crates are also independently publishable if you need a specific component.

See [ARCHITECTURE.md](https://github.com/ankit-chaubey/ferogram/blob/main/ARCHITECTURE.md) for the workspace structure and dependency graph.

---

## AI usage

AI tools were used as part of the development process. Architecture, design decisions, implementation, and testing are guided and maintained by the project.

Read [Why Ferogram?](https://github.com/ankit-chaubey/ferogram/wiki/Why-ferogram%3F#why-ferogram) to understand the motivation behind the project.

---

## Community and links

Join the ferogram community! Questions, discussions, bug reports and feedback are always welcome.

- **Channel** (releases & announcements): [@Ferogram](https://t.me/Ferogram)
- **Chat** (questions & discussion): [@FerogramChat](https://t.me/FerogramChat)
- **Docs** (docs & guidance): [docs.ferogram.dev](https://docs.ferogram.dev)
- **Official website** (projects & crates): [ferogram.dev](https://ferogram.dev)
- **GitHub**: [github.com/ankit-chaubey/ferogram](https://github.com/ankit-chaubey/ferogram)
- **Examples**: [ferogram/examples](https://github.com/ankit-chaubey/ferogram/tree/main/ferogram/examples) to see it in action.

---

## Who's using Ferogram?

See projects built with Ferogram in our
[Who's Using Ferogram?](https://github.com/ankit-chaubey/ferogram/wiki/Who's-Using-Ferogram%3F)
wiki.

Using Ferogram in your project? Feel free to add it!

---

## License

This project is dual-licensed under:

- MIT License
- Apache License 2.0

You may choose either license.

You are free to use, modify, and distribute this software, including for commercial use, provided the original license and copyright notice are included.

See [`LICENSE-MIT`](https://github.com/ankit-chaubey/ferogram/blob/main/LICENSE-MIT) and [`LICENSE-APACHE`](https://github.com/ankit-chaubey/ferogram/blob/main/LICENSE-APACHE) for full details.

Usage must comply with Telegram's [API Terms](https://core.telegram.org/api/terms).
