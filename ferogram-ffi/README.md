# ferogram-ffi

C ABI for ferogram: one shared library, one header and a JSON schema.

[![License](https://img.shields.io/badge/License-MIT%20%7C%20Apache--2.0-64748B?style=flat-square)](#license)
[![TL Layer](https://img.shields.io/badge/TL%20Layer-237-8B5CF6?style=flat-square)](https://core.telegram.org/schema)
[![Releases](https://img.shields.io/badge/Releases-Native%20libraries-F97316?style=flat-square&logo=github&logoColor=white)](https://github.com/ferogram-dev/bindings/releases)
[![Telegram Channel](https://img.shields.io/badge/Channel-Ferogram-06B6D4?style=flat-square&logo=telegram&logoColor=white)](https://t.me/Ferogram)
[![Telegram Chat](https://img.shields.io/badge/Chat-FerogramChat-06B6D4?style=flat-square&logo=telegram&logoColor=white)](https://t.me/FerogramChat)

Use ferogram from C, C++, Go, C#, Java, Node.js, Zig, Swift or anything else that can load a shared library. Configuration and high-level calls are JSON, so new features don't change the ABI.

If you're writing Rust, use [`ferogram`](https://crates.io/crates/ferogram) directly. If you want a ready-made wrapper for Python, Kotlin, Java, Go, Node.js / TypeScript or C++, see [ferogram bindings](https://github.com/ferogram-dev/bindings), which is built from this crate.

---

## What you get

- About 20 C functions, declared in [`include/ferogram.h`](include/ferogram.h)
- Every Telegram function by name through `fg_call`, or as raw TL bytes through `fg_invoke`
- Blocking calls, with `_async` variants of `fg_connect`, `fg_call` and `fg_invoke` that complete through a callback
- Updates by polling or by callback
- One tokio runtime shared by all clients in the process
- No panic crosses the ABI, client handles are reference counted, and returned buffers are freed with `fg_buf_free`

---

## Quick start (C)

```c
#include "ferogram.h"

fg_client *c;
fg_client_new("{\"api_id\":12345,\"api_hash\":\"...\",\"session_path\":\"bot.session\"}", &c);
fg_connect(c);

fg_buf out = {0};
fg_call(c, "bot_sign_in", "{\"token\":\"123:ABC\"}", &out);
fg_buf_free(&out);

fg_call(c, "send_message", "{\"peer\":\"@someone\",\"text\":\"hi\"}", &out);
printf("%s\n", (const char *)out.data);      /* text results are NUL-terminated */
fg_buf_free(&out);

for (;;) {                                    /* pull updates */
    int32_t rc = fg_next_update(c, 5000, &out);
    if (rc == FG_OK) { puts((const char *)out.data); fg_buf_free(&out); }
    else if (rc < 0) break;                   /* FG_ERR_CLOSED etc. */
}
fg_client_free(c);
```

A complete bot is in [`examples/c/echo_bot.c`](examples/c/echo_bot.c). Build it with
`gcc echo_bot.c -Iinclude -L<dir> -lferogram_ffi` and run with the library on the loader path.

---

## High-level methods

These are built-in names for `fg_call`. Login state is kept in the client. `resend_code` and `sign_in`
also take `phone` and `phone_code_hash`, to continue a login started in another process. A wrong code or password
returns `FG_ERR_AUTH` and can be retried. The session is saved after every successful login.

| method | args | result |
|---|---|---|
| `is_authorized` | | `{"authorized":bool}` |
| `bot_sign_in` | `token` | `{"status":"ok","name"}` |
| `request_login_code` | `phone` | `{"status":"code_required","phone","phone_code_hash"}` or `{"status":"authorized","name"}` or `{"status":"password_required","hint"}` |
| `resend_code` | `reason` (optional) | same as `request_login_code` |
| `sign_in` | `code` | `{"status":"ok","name"}` or `{"status":"password_required","hint"}` |
| `check_password` | `password` | `{"status":"ok","name"}` |
| `qr_login` | | `{"url","expires"}`; show the URL as a QR code and poll `qr_check` |
| `qr_check` | | `{"status":"pending"}`, `{"status":"ok","name"}` or `{"status":"password_required","hint"}` |
| `get_me` | | `{"id","first_name","last_name","username","phone","bot"}` |
| `resolve_peer` | `peer` | `{"kind","id","input"}` where `input` is the TL InputPeer |
| `send_message` | `peer`, `text`, optional `reply_to`, `silent`, `no_webpage`, `parse_mode` (`markdown` or `html`, needs the `parsers` feature), `buttons`, `reply_markup` | `{"type":"message","id","chat_id","chat_type","sender_id","text","date","outgoing","raw"}` |
| `send_file` | `peer`, `path`, optional `caption`, `as_photo`, plus the `send_message` options | the sent message |
| `edit_message` | `peer`, `message_id`, `text`, plus the `send_message` options | `{"edited":true}` |
| `delete_messages` | `ids`, optional `revoke`, `peer` (needed for channels) | `{"deleted":true}` |
| `forward_messages` | `to`, `from`, `ids`, optional `silent`, `drop_author`, `drop_media_captions`, `noforwards`, `reply_to` | `{"messages":[...]}` |
| `get_history` | `peer`, optional `limit`, `offset_id`, `add_offset` | `{"messages","count","offset_id_offset"}` |
| `get_messages` | `peer`, `ids` | `{"messages":[...]}` |
| `answer_callback` | `query_id`, optional `text`, `alert` | `{"answered":bool}` |
| `export_session_string` | | `{"session"}` |
| `save_session` | | `{}` |
| `sign_out` | | `{"signed_out":bool}` |

---

## Raw Telegram methods

Any function in the schema (layer 237, 913 functions) is also a `fg_call` method. Pass its TL
parameters as JSON and get the reply back as JSON:

```c
fg_call(c, "messages.getHistory",
        "{\"peer\":\"inputPeerSelf\",\"limit\":10,\"offset_id\":0,\"offset_date\":0,"
        "\"add_offset\":0,\"max_id\":0,\"min_id\":0,\"hash\":0}", &out);
```

- Objects name their constructor in `"_"` (`{"_":"inputPeerUser","user_id":1,"access_hash":2}`).
  It is optional when the type has one constructor, and a bare string names a parameterless one.
- `flags` fields are computed from which optional fields you pass; `true`-flag fields are booleans.
- `long` values above 2^53 are decimal strings (accepted as numbers or strings on input).
- `bytes`, `int128`, `int256` are standard base64 with padding. `Vector<T>` is an array. A missing
  `random_id` is generated.
- For a function parameter of type `InputPeer`, `InputUser` or `InputChannel` (or a list of them), you can
  pass `"@name"`, `"me"`, a numeric id, a phone or a `t.me` link instead of building the TL object; it is
  resolved for you. Objects nested inside other objects are not resolved, build those yourself.
- `invoke` is the same call with the function name in `"_"`: `{"_":"messages.getHistory", ...}`.
- `buttons` is `[[{"text":"Yes","data":"y"},{"text":"Site","url":"https://..."}]]` for an inline keyboard;
  a button can also use `web_app` (a URL) or `copy_text`.
- `tl_describe {"name":"messages.sendMessage"}` returns the parameters and types; `tl_info` the layer.
  `tl_info`, `tl_describe` and `tl_schema` work before `fg_connect`, but still need a client handle.
- `fg_tl_encode` / `fg_tl_decode` do the same conversion offline, for use with `fg_invoke`.

A `peer` accepts `@username`, `me`, a numeric id, a phone (`+1...`) or an invite link, same as the Rust `PeerRef`.
Anything else: serialize the TL function yourself and use `fg_invoke`.

---

## Updates

Every update has a `type`. Messages (`new_message`, `message_edited`) carry `id`, `chat_id`,
`chat_type`, `sender_id`, `text`, `date`, `outgoing` and `raw`, the complete TL message with
media, entities, reply info and buttons. `message_deleted` has `message_ids` and `channel_id`.

`callback_query`, `inline_query`, `inline_send`, `user_status`, `user_typing`,
`participant_update`, `join_request`, `message_reaction`, `poll_vote`, `bot_stopped`,
`shipping_query`, `pre_checkout_query`, `chat_boost` and `guest_chat_query` have named fields.
Fields that are TL types are TL JSON, like the rest of the API.

64-bit ids that can be larger than 2^53 (`query_id`, `chat_instance`, `poll_id`) follow the same rule
as `long` everywhere else: a number when it is safe in JavaScript, otherwise a decimal string. Hand
the value back unchanged, for example as `query_id` in `answer_callback`, which takes either form.

Any other update arrives as `{"type":"raw","name":"updateDeleteMessages","raw":{...}}` with the
full TL JSON, so no update is lost. Peers are `{"kind":"user|chat|channel","id"}` and binary data
is `{"base64","text"}`.

`tl_schema` returns every function, constructor and type, for code generators and tooling.

---

## Rules

| Topic | Rule |
|---|---|
| Strings | UTF-8, NUL-terminated on input. |
| Errors | Return value `< 0` is an error. `fg_last_error_code/message/rpc_code` describe it **on the calling thread**. Async errors arrive as JSON `{"code","rpc_code","message"}` in the callback. |
| Buffers | Anything returned in an `fg_buf` must be freed with `fg_buf_free`. Callback pointers are valid only during the callback. |
| Threads | Every function is thread-safe. Callbacks run on a library worker thread: keep them short, never call the blocking functions from them (you get `FG_ERR_WRONG_THREAD`). |
| Handles | `fg_client_free` is safe with in-flight async calls (they hold their own reference). Never use a handle after freeing it. |
| Updates | Use **either** `fg_next_update` **or** `fg_set_update_callback` on one client, not both. |
| Runtime | Optional `fg_init(threads)` before the first call sizes the shared runtime. |

---

## Release assets

The libraries are built and published by the
[ferogram bindings](https://github.com/ferogram-dev/bindings/releases) repository, not here.
Each build of a ferogram commit publishes one release named `native-vX.Y.Z`, with one archive per
platform plus the header, schema and checksums, and the same version as ferogram:

| Asset | What it is |
|---|---|
| `ferogram-ffi-<version>-<target>.tar.gz` (`.zip` on Windows) | Shared library, header, this README, licenses. About 5 MB. |
| `libferogram_ffi-static-<version>-<target>.tar.gz` | Static library, for fully static builds. Large (about 55 MB). |
| `ferogram.h` | The C header: the contract. |
| `ferogram-ffi-<version>-schema.json` | Every Telegram function, constructor and type of the layer. |
| `SHA256SUMS.txt` | Checksums of all of the above. |

Targets: Linux glibc and musl (x86_64, aarch64), Android (arm64-v8a, armeabi-v7a, x86_64), macOS and
Windows (x86_64, arm64), and iOS (static library only). Release builds use `--features full`.

---

## Building

```bash
cargo build -p ferogram-ffi --profile dist                 # default features (socks5)
cargo build -p ferogram-ffi --profile dist --features full # everything below
# -> target/dist/libferogram_ffi.{so,dylib,a} / ferogram_ffi.dll
```

Sizes of the `dist` profile on x86_64 Linux: the shared library is 8 MB with default features and
13 MB with `full` (about 3 MB and 5 MB gzipped).

---

## Feature flags

| Flag | What it enables |
|---|---|
| `socks5` (default) | SOCKS5 proxy support |
| `sqlite-session` | SQLite session backend |
| `parsers` | Markdown and HTML, needed for `parse_mode` |
| `e2e` | Builds `ferogram` with secret chats (`ferogram-e2e`) |
| `metadata` | Audio metadata and cover art on upload |
| `resilient-connect` | DNS-over-HTTPS and special-config fallback for censored networks |
| `experimental` | Experimental transfer APIs, such as resumable transfers |
| `full` | All of the above |

---

## Checks

Run from the repo root:

```bash
python3 ferogram-ffi/scripts/check_abi.py target/dist/libferogram_ffi.so       # header and library agree
python3 ferogram-ffi/scripts/export_schema.py target/dist/libferogram_ffi.so schema.json
cargo test -p ferogram-ffi --features parsers                     # unit tests
```

`check_abi.py` fails when the header declares a function the library lacks, when the library exports
an `fg_*` function the header does not declare, or when `fg_abi_version()` differs from
`FG_ABI_VERSION`. CI runs it on every change.

---

## Writing your own binding

You need three files from a release and nothing else: the shared library, `ferogram.h` and the
schema. No Rust toolchain and no ferogram checkout.

1. **Load the library and check `fg_abi_version()`** against the `FG_ABI_VERSION` you built for.
2. **Wrap the lifecycle:** `fg_client_new`, `fg_connect`, `fg_shutdown`, `fg_client_free`.
3. **Wrap `fg_call`**: JSON string in, JSON text out. Free the `fg_buf` every time, and turn a
   negative return value into an exception using `fg_last_error_message()`.
   That one function reaches every Telegram method, so a binding that stops here is already complete.
4. **Updates:** loop on `fg_next_update`, or register `fg_set_update_callback` if your language handles
   callbacks from foreign threads.
5. **Optionally generate typed methods from `schema.json`.** It has four keys: `layer`, `functions`,
   `constructors` and `types`. Each function lists its `params` (name, TL type, whether it is optional,
   and the `flag` it hangs on; `flags` fields are marked `computed` and are never sent), its `returns`
   type, its constructor `id`, and the original `tl` line. A generated method only builds a JSON object
   and calls `fg_call`, so a generated file that lags behind the library never breaks anything. The
   newer functions are just untyped.

The wrappers in the bindings repository are working examples of all five steps in six languages.

---

## Versioning

- `ferogram-ffi` has the same version as ferogram. Pin both to one number.
- `FG_ABI_VERSION` changes only when an existing C function or struct changes incompatibly. Adding
  functions does not change it.
- JSON methods and fields are only ever added. Ignore keys you do not know.
- A new Telegram layer changes `schema.json` and nothing in the C header.

---

## Stack position

```
ferogram-ffi  <-- here
├ ferogram
├ ferogram-tl-types
└ ferogram-tl-parser
```

---

## License

This project is licensed under either the MIT License or Apache License 2.0, at your option. See [`LICENSE-MIT`](https://github.com/ankit-chaubey/ferogram/blob/main/LICENSE-MIT) and [`LICENSE-APACHE`](https://github.com/ankit-chaubey/ferogram/blob/main/LICENSE-APACHE) for details.

**Author:** Ankit Chaubey ([@ankit-chaubey](https://github.com/ankit-chaubey))
