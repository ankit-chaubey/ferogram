# ABI reference

## Rules

- Strings are UTF-8. Input strings are NUL-terminated.
- A negative return value is an error. `fg_last_error_code()`, `fg_last_error_message()` and `fg_last_rpc_code()` describe it, for the calling thread only. In an async callback the error is JSON: `{"code", "rpc_code", "message"}`.
- Free anything returned in an `fg_buf` with `fg_buf_free`. Text results end with a NUL that `len` does not count. Pointers passed to a callback are only valid during the callback.
- Every function is thread-safe. Callbacks run on a library thread. Keep them short, and do not call the blocking functions from them: that returns `FG_ERR_WRONG_THREAD`. Use the `_async` versions there.
- `fg_client_free` is safe while async calls are still running. Do not use the handle afterwards.
- Read updates with `fg_next_update` or `fg_set_update_callback`, not both on one client.
- `fg_init(threads)` is optional. It sets the size of the shared runtime and has to come before any other call, otherwise it returns `FG_ERR_ALREADY_INIT`.

## Client config

`fg_client_new` takes a JSON object. `api_id` and `api_hash` are required. The rest is optional.

| Key | Meaning |
|---|---|
| `session_path` | File the session is stored in. |
| `session_string` | A session from `export_session_string`. Used instead of `session_path` if both are set. |
| `catch_up` | Fetch the updates missed while offline. |
| `pfs` | Perfect forward secrecy. |
| `dc_addr` | Address of the data center to connect to first. |
| `socks5` | SOCKS5 proxy address. |
| `allow_ipv6` | Allow IPv6 connections. |
| `device_model`, `system_version`, `app_version`, `lang_code` | Client details shown in the list of sessions. |
| `update_queue_capacity` | Size of the update queue. |

## Calling Telegram methods

`fg_call` takes any Telegram function by its TL name, with the parameters as JSON, and returns the reply as JSON. `args_json` is a JSON object, or `NULL` for `{}`.

```c
fg_call(c, "messages.getHistory", "{\"peer\":\"@someone\",\"limit\":10}", &out);
```

- An object names its constructor in `"_"`, like `{"_":"inputPeerUser","user_id":1,"access_hash":2}`. Leave `"_"` out when the type has only one constructor. A plain string names a constructor with no fields.
- `flags` fields are never sent. They are worked out from which optional fields are present. Fields of type `true` are booleans.
- `long` values above 2^53 are decimal strings. On input a number or a string is accepted.
- `bytes`, `int128` and `int256` are standard base64 with padding. `Vector<T>` is an array. A missing `random_id` is generated.
- A parameter of type `InputPeer`, `InputUser` or `InputChannel`, or a list of them, can be `"@name"`, `"me"`, a numeric id, a phone number or a `t.me` link. It is resolved for you. Objects nested inside other objects are not resolved, so build those yourself.
- `invoke` is the same call with the function name in `"_"`: `{"_": "messages.getHistory", ...}`.
- `tl_describe {"name": "messages.sendMessage"}` returns a function's parameters, `tl_info` the layer and `tl_schema` everything. They work before `fg_connect`, but still need a client handle.
- `fg_tl_encode` and `fg_tl_decode` convert between JSON and TL without a client, for use with `fg_invoke`.

## Built-in methods

These also go through `fg_call`. Login state is kept in the client. A wrong code or password returns `FG_ERR_AUTH` and can be tried again. The session is saved after every successful login.

| Method | Arguments | Result |
|---|---|---|
| `is_authorized` | | `{"authorized"}` |
| `bot_sign_in` | `token` | `{"status", "name"}` |
| `request_login_code` | `phone` | `{"status": "code_required", "phone", "phone_code_hash"}` or `{"status": "authorized", "name"}` or `{"status": "password_required", "hint"}` |
| `resend_code` | `reason` (optional), `phone` and `phone_code_hash` to continue a login from another process | like `request_login_code` |
| `sign_in` | `code`, and optionally `phone` and `phone_code_hash` | `{"status": "ok", "name"}` or `{"status": "password_required", "hint"}` |
| `check_password` | `password` | `{"status": "ok", "name"}` |
| `qr_login` | | `{"url", "expires"}` |
| `qr_check` | | `{"status": "pending"}`, `"ok"` or `"password_required"` |
| `get_me` | | `{"id", "first_name", "last_name", "username", "phone", "bot"}` |
| `resolve_peer` | `peer` | `{"kind", "id", "input"}`, where `input` is the TL InputPeer |
| `send_message` | `peer`, `text`; optional `reply_to`, `silent`, `no_webpage`, `noforwards`, `parse_mode`, `buttons`, `reply_markup` | the sent message |
| `send_file` | `peer`, `path`; optional `caption`, `as_photo` and the `send_message` options | the sent message |
| `edit_message` | `peer`, `message_id`, `text` and the `send_message` options | `{"edited": true}` |
| `delete_messages` | `ids`; optional `revoke`; `peer` for channels | `{"deleted": true}` |
| `forward_messages` | `to`, `from`, `ids`; optional `silent`, `drop_author`, `drop_media_captions`, `noforwards`, `reply_to` | `{"messages"}` |
| `get_history` | `peer`; optional `limit`, `offset_id`, `add_offset` | `{"messages", "count", "offset_id_offset"}` |
| `get_messages` | `peer`, `ids` | `{"messages"}` |
| `answer_callback` | `query_id`; optional `text`, `alert` | `{"answered"}` |
| `export_session_string`, `save_session`, `sign_out` | | `{"session"}`, `{}`, `{"signed_out"}` |

`parse_mode` is `"markdown"` or `"html"` and needs a library built with the `parsers` feature. `buttons` is a list of rows, and each button is `{"text", "data"}`, `{"text", "url"}`, `{"text", "web_app"}` or `{"text", "copy_text"}`.

## Updates

Every update is a JSON object with a `type`.

- `new_message` and `message_edited` have `id`, `chat_id`, `chat_type`, `sender_id`, `text`, `date`, `outgoing` and `raw`, which is the full TL message with media, entities and buttons.
- `message_deleted` has `message_ids` and `channel_id`.
- `callback_query`, `inline_query`, `inline_send`, `user_status`, `user_typing`, `participant_update`, `join_request`, `message_reaction`, `poll_vote`, `bot_stopped`, `shipping_query`, `pre_checkout_query`, `chat_boost` and `guest_chat_query` have named fields. Fields that are TL types are TL JSON.
- Any other update arrives as `{"type": "raw", "name": "updateDeleteMessages", "raw": {...}}`.

Peers are `{"kind": "user" | "chat" | "channel", "id"}`. Binary data is `{"base64", "text"}`.

The 64-bit ids that can pass 2^53 (`query_id`, `chat_instance`, `poll_id`) are numbers when they are safe in JavaScript and decimal strings otherwise. Pass the value back as it is, for example as `query_id` in `answer_callback`, which takes either form.

## Writing a binding

From a release you need the shared library, `ferogram.h` and the schema (`ferogram-ffi-<version>-schema.json`, called `schema.json` below).

1. Load the library and compare `fg_abi_version()` with the `FG_ABI_VERSION` you built for.
2. Wrap `fg_client_new`, `fg_connect`, `fg_shutdown` and `fg_client_free`.
3. Wrap `fg_call`: JSON in, JSON out, free the buffer, and turn a negative return value into an exception. It reaches every method, so a small binding can stop at this point.
4. Read updates with `fg_next_update`, or with `fg_set_update_callback` if your language can take callbacks from foreign threads.
5. For typed methods, generate them from `schema.json`.

`schema.json` has `layer`, `functions`, `constructors` and `types`. A function lists its `params` (name, TL type, whether it is optional, and the flag it hangs on), its `returns` type, its constructor `id` and the original `tl` line. `flags` parameters are marked `computed` and are never sent. A generated method only builds a JSON object and calls `fg_call`, so a generated file that is a layer behind keeps working. The newer methods are just not typed.

## Versioning

`ferogram-ffi` has the same version as ferogram. `FG_ABI_VERSION` only changes when an existing C function or struct changes in an incompatible way. Adding functions does not count. JSON methods and fields are only ever added, so ignore keys you do not know. A new Telegram layer changes `schema.json` and nothing in the header.
