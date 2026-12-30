//! Friendly methods and automatic peer resolution for raw calls.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ferogram::{ForwardOptions, InputMessage, PeerRef};
use ferogram_tl_types as tl;
use ferogram_tl_types::Deserializable;
use serde_json::{Map, Value, json};

use crate::error::*;
use crate::ops::{Conn, tl_call};
use crate::schema::schema;
use crate::update_json::{message, tl_json};

const METHODS: &[&str] = &[
    "resolve_peer",
    "send_message",
    "send_file",
    "edit_message",
    "delete_messages",
    "forward_messages",
    "get_history",
    "get_messages",
    "answer_callback",
];

pub fn has(method: &str) -> bool {
    METHODS.contains(&method)
}

fn bad(msg: impl Into<String>) -> FgError {
    FgError::new(FG_ERR_INVALID_ARG, msg)
}

fn req_str<'a>(a: &'a Value, key: &str) -> Result<&'a str, FgError> {
    a.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| bad(format!("missing string argument \"{key}\"")))
}

/// A JSON number, or a decimal string (ids above 2^53 arrive as strings).
fn int_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn req_i64(a: &Value, key: &str) -> Result<i64, FgError> {
    a.get(key)
        .and_then(int_value)
        .ok_or_else(|| bad(format!("missing integer argument \"{key}\"")))
}

fn opt_i64(a: &Value, key: &str) -> Option<i64> {
    a.get(key).and_then(int_value)
}

fn flag(a: &Value, key: &str) -> bool {
    a.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn ids(a: &Value, key: &str) -> Result<Vec<i32>, FgError> {
    a.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| bad(format!("missing array argument \"{key}\"")))?
        .iter()
        .map(|v| {
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| bad(format!("\"{key}\" must hold 32-bit integers")))
        })
        .collect()
}

fn peer_ref(v: &Value) -> Result<PeerRef, FgError> {
    match v {
        Value::String(s) => Ok(PeerRef::from(s.as_str())),
        Value::Number(n) => n
            .as_i64()
            .map(PeerRef::from)
            .ok_or_else(|| bad("peer id must be an integer")),
        _ => Err(bad("peer must be a string or an integer")),
    }
}

fn peer_arg(a: &Value, key: &str) -> Result<PeerRef, FgError> {
    peer_ref(a.get(key).ok_or_else(|| bad(format!("missing argument \"{key}\"")))?)
}

fn buttons_markup(rows: &[Value]) -> Result<Value, FgError> {
    let mut out = Vec::new();
    for row in rows {
        let row = row
            .as_array()
            .ok_or_else(|| bad("buttons must be an array of rows"))?;
        let mut buttons = Vec::new();
        for b in row {
            let text = b
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("a button needs \"text\""))?;
            let kind = if let Some(url) = b.get("url").and_then(Value::as_str) {
                json!({"_": "inlineButtonTypeUrl", "url": url})
            } else if let Some(data) = b.get("data").and_then(Value::as_str) {
                json!({"_": "inlineButtonTypeCallback", "data": B64.encode(data.as_bytes())})
            } else if let Some(url) = b.get("web_app").and_then(Value::as_str) {
                json!({"_": "inlineButtonTypeWebView", "url": url})
            } else if let Some(t) = b.get("copy_text").and_then(Value::as_str) {
                json!({"_": "inlineButtonTypeCopy", "copy_text": t})
            } else {
                return Err(bad("a button needs \"data\", \"url\", \"web_app\" or \"copy_text\""));
            };
            let button = json!({"_": "keyboardInlineButton", "text": text, "type": kind});
            buttons.push(button);
        }
        out.push(json!({"_": "keyboardInlineButtonRow", "buttons": buttons}));
    }
    Ok(json!({"_": "replyInlineMarkup", "rows": out}))
}

fn reply_markup(a: &Value) -> Result<Option<tl::enums::ReplyMarkup>, FgError> {
    let json = if let Some(m) = a.get("reply_markup").filter(|v| !v.is_null()) {
        m.clone()
    } else if let Some(rows) = a.get("buttons").and_then(Value::as_array) {
        buttons_markup(rows)?
    } else {
        return Ok(None);
    };
    let bytes = schema()
        .encode_type("ReplyMarkup", &json)
        .map_err(|e| bad(format!("reply markup: {e}")))?;
    tl::enums::ReplyMarkup::from_bytes(&bytes)
        .map(Some)
        .map_err(|e| bad(format!("reply markup: {e}")))
}

fn input_message(a: &Value, text_key: &str, required: bool) -> Result<InputMessage, FgError> {
    let text = match a.get(text_key).and_then(Value::as_str) {
        Some(t) => t,
        None if !required => "",
        None => return Err(bad(format!("missing string argument \"{text_key}\""))),
    };
    let mut m = match a.get("parse_mode").and_then(Value::as_str) {
        None | Some("") | Some("none") => InputMessage::text(text),
        #[cfg(feature = "parsers")]
        Some("markdown") => InputMessage::markdown(text),
        #[cfg(feature = "parsers")]
        Some("html") => InputMessage::html(text),
        Some(other) => {
            return Err(bad(format!("parse_mode \"{other}\" is not available in this build")));
        }
    };
    if let Some(id) = opt_i64(a, "reply_to") {
        m = m.reply_to(Some(id as i32));
    }
    m = m
        .silent(flag(a, "silent"))
        .no_webpage(flag(a, "no_webpage"))
        .noforwards(flag(a, "noforwards"));
    if let Some(rm) = reply_markup(a)? {
        m = m.reply_markup(rm);
    }
    Ok(m)
}

fn messages(list: &[ferogram::update::IncomingMessage]) -> Value {
    Value::Array(list.iter().map(|m| message("message", m)).collect())
}

pub async fn run(conn: &Conn, method: &str, a: &Value) -> Result<Value, FgError> {
    let cl = &conn.client;
    match method {
        "resolve_peer" => {
            let peer = cl.resolve(peer_arg(a, "peer")?).await?;
            let input = cl.resolve_to_input_peer(&peer).await?;
            let (kind, id) = match &peer {
                tl::enums::Peer::User(u) => ("user", u.user_id),
                tl::enums::Peer::Chat(c) => ("chat", c.chat_id),
                tl::enums::Peer::Channel(c) => ("channel", c.channel_id),
            };
            Ok(json!({"kind": kind, "id": id, "input": tl_json(&input, "InputPeer")}))
        }

        "send_message" => {
            let m = input_message(a, "text", true)?;
            let sent = cl.send_message(peer_arg(a, "peer")?, m).await?;
            Ok(message("message", &sent))
        }

        "send_file" => {
            let path = req_str(a, "path")?;
            let uploaded = cl.upload_file(path).await?;
            let media = if flag(a, "as_photo") {
                uploaded.as_photo_media()
            } else {
                uploaded.as_auto_media()
            };
            let m = input_message(a, "caption", false)?;
            let sent = cl.send_file(peer_arg(a, "peer")?, media, &m).await?;
            Ok(message("message", &sent))
        }

        "edit_message" => {
            let m = input_message(a, "text", true)?;
            let id = req_i64(a, "message_id")?;
            cl.edit_message(peer_arg(a, "peer")?, id as i32, m).await?;
            Ok(json!({"edited": true}))
        }

        "delete_messages" => {
            let list = ids(a, "ids")?;
            let revoke = a.get("revoke").and_then(Value::as_bool).unwrap_or(true);
            if let Some(p) = a.get("peer").filter(|v| !v.is_null()) {
                let peer = cl.resolve(peer_ref(p)?).await?;
                if matches!(peer, tl::enums::Peer::Channel(_)) {
                    let args = json!({"channel": p, "id": list});
                    let out = tl_call(conn, "channels.deleteMessages", &args).await?;
                    return serde_json::from_slice(&out)
                        .map_err(|e| FgError::new(FG_ERR_OTHER, e.to_string()));
                }
            }
            cl.delete_messages(&list, revoke).await?;
            Ok(json!({"deleted": true}))
        }

        "forward_messages" => {
            let opts = ForwardOptions {
                silent: flag(a, "silent"),
                drop_author: flag(a, "drop_author"),
                drop_media_captions: flag(a, "drop_media_captions"),
                noforwards: flag(a, "noforwards"),
                reply_to: opt_i64(a, "reply_to").map(|n| n as i32),
                ..Default::default()
            };
            let sent = cl
                .forward_messages(peer_arg(a, "to")?, &ids(a, "ids")?, peer_arg(a, "from")?, opts)
                .await?;
            Ok(json!({"messages": messages(&sent)}))
        }

        "get_history" => {
            let page = cl
                .get_message_history(
                    peer_arg(a, "peer")?,
                    opt_i64(a, "limit").unwrap_or(20) as i32,
                    opt_i64(a, "offset_id").unwrap_or(0) as i32,
                    opt_i64(a, "add_offset").unwrap_or(0) as i32,
                )
                .await?;
            Ok(json!({
                "messages": messages(&page.messages),
                "count": page.count,
                "offset_id_offset": page.offset_id_offset,
            }))
        }

        "get_messages" => {
            let list = cl.get_messages(peer_arg(a, "peer")?, &ids(a, "ids")?).await?;
            Ok(json!({"messages": messages(&list)}))
        }

        "answer_callback" => {
            let ok = cl
                .answer_callback_query(
                    req_i64(a, "query_id")?,
                    a.get("text").and_then(Value::as_str),
                    flag(a, "alert"),
                )
                .await?;
            Ok(json!({"answered": ok}))
        }

        other => Err(FgError::new(FG_ERR_UNKNOWN_METHOD, format!("unknown method \"{other}\""))),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Peer,
    User,
    Channel,
}

fn kind_of(ty: &ferogram_tl_parser::tl::Type) -> Option<Kind> {
    if !ty.namespace.is_empty() {
        return None;
    }
    match ty.name.as_str() {
        "InputPeer" => Some(Kind::Peer),
        "InputUser" => Some(Kind::User),
        "InputChannel" => Some(Kind::Channel),
        _ => None,
    }
}

fn convert(input: Value, kind: Kind) -> Result<Value, FgError> {
    let name = input.get("_").and_then(Value::as_str).unwrap_or("").to_owned();
    let field = |k: &str| input.get(k).cloned().unwrap_or(Value::Null);
    match (kind, name.as_str()) {
        (Kind::Peer, _) => Ok(input),
        (Kind::User, "inputPeerSelf") => Ok(json!("inputUserSelf")),
        (Kind::User, "inputPeerUser") => Ok(json!({
            "_": "inputUser", "user_id": field("user_id"), "access_hash": field("access_hash"),
        })),
        (Kind::User, "inputPeerUserFromMessage") => Ok(json!({
            "_": "inputUserFromMessage", "peer": field("peer"),
            "msg_id": field("msg_id"), "user_id": field("user_id"),
        })),
        (Kind::Channel, "inputPeerChannel") => Ok(json!({
            "_": "inputChannel", "channel_id": field("channel_id"), "access_hash": field("access_hash"),
        })),
        (Kind::Channel, "inputPeerChannelFromMessage") => Ok(json!({
            "_": "inputChannelFromMessage", "peer": field("peer"),
            "msg_id": field("msg_id"), "channel_id": field("channel_id"),
        })),
        (Kind::User, _) => Err(bad("that peer is not a user")),
        (Kind::Channel, _) => Err(bad("that peer is not a channel")),
    }
}

async fn resolve_one(conn: &Conn, v: &Value, kind: Kind) -> Result<Value, FgError> {
    let plain = match v {
        Value::Number(_) => true,
        Value::String(s) => !schema().is_constructor(s),
        _ => false,
    };
    if !plain {
        return Ok(v.clone());
    }
    let peer = conn.client.resolve(peer_ref(v)?).await?;
    let input = conn.client.resolve_to_input_peer(&peer).await?;
    convert(tl_json(&input, "InputPeer"), kind)
}

/// Replace `"@name"` / numeric ids in InputPeer, InputUser and InputChannel
/// parameters with the resolved TL objects.
pub async fn auto_resolve(conn: &Conn, function: &str, args: &Value) -> Result<Value, FgError> {
    let (Some(params), Some(obj)) = (schema().param_types(function), args.as_object()) else {
        return Ok(args.clone());
    };
    let mut out: Map<String, Value> = obj.clone();
    for (name, ty) in params {
        let Some(v) = obj.get(&name) else { continue };
        if let Some(kind) = kind_of(&ty) {
            out.insert(name, resolve_one(conn, v, kind).await?);
        } else if ty.name == "Vector" {
            let kind = ty.generic_arg.as_deref().and_then(kind_of);
            if let (Some(kind), Some(list)) = (kind, v.as_array()) {
                let mut items = Vec::with_capacity(list.len());
                for item in list {
                    items.push(resolve_one(conn, item, kind).await?);
                }
                out.insert(name, Value::Array(items));
            }
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_become_a_valid_keyboard() {
        let a = json!({"buttons": [[
            {"text": "yes", "data": "y"},
            {"text": "site", "url": "https://example.org"}
        ]]});
        let markup = reply_markup(&a).unwrap().expect("markup");
        let v = schema().decode_type("ReplyMarkup", &tl_bytes(&markup)).unwrap();
        assert_eq!(v["_"], "replyInlineMarkup");
        let row = &v["rows"][0]["buttons"];
        assert_eq!(row[0]["text"], "yes");
        assert_eq!(row[0]["type"]["_"], "inlineButtonTypeCallback");
        assert_eq!(row[1]["type"]["_"], "inlineButtonTypeUrl");
        assert_eq!(row[1]["type"]["url"], "https://example.org");
    }

    fn tl_bytes<T: ferogram_tl_types::Serializable>(v: &T) -> Vec<u8> {
        v.to_bytes()
    }

    #[test]
    fn bad_buttons_are_rejected() {
        assert!(reply_markup(&json!({"buttons": [[{"text": "x"}]]})).is_err());
        assert!(reply_markup(&json!({"buttons": [[{"data": "x"}]]})).is_err());
        assert!(reply_markup(&json!({"buttons": ["nope"]})).is_err());
        assert!(reply_markup(&json!({})).unwrap().is_none());
    }

    #[test]
    fn message_options() {
        let m = input_message(
            &json!({"text": "hi", "silent": true, "reply_to": 7, "no_webpage": true}),
            "text",
            true,
        )
        .unwrap();
        assert_eq!(m.text, "hi");
        assert!(m.silent && m.no_webpage);
        assert!(input_message(&json!({}), "text", true).is_err());
        assert_eq!(input_message(&json!({}), "caption", false).unwrap().text, "");
        let e = input_message(&json!({"text": "x", "parse_mode": "bbcode"}), "text", true);
        assert!(e.is_err());
    }

    #[test]
    fn peer_conversions() {
        let user = json!({"_": "inputPeerUser", "user_id": 1, "access_hash": 2});
        let u = convert(user.clone(), Kind::User).unwrap();
        assert_eq!(u["_"], "inputUser");
        assert_eq!(u["access_hash"], 2);
        assert_eq!(convert(json!({"_": "inputPeerSelf"}), Kind::User).unwrap(), json!("inputUserSelf"));
        assert!(convert(user.clone(), Kind::Channel).is_err());
        let ch = convert(json!({"_": "inputPeerChannel", "channel_id": 5, "access_hash": 6}), Kind::Channel)
            .unwrap();
        assert_eq!(ch["_"], "inputChannel");
        assert_eq!(convert(user.clone(), Kind::Peer).unwrap(), user);
    }

    #[test]
    fn converted_values_encode() {
        let args = json!({
            "id": [convert(json!({"_": "inputPeerUser", "user_id": 1, "access_hash": 2}), Kind::User).unwrap()]
        });
        assert!(schema().encode_call("users.getUsers", &args).is_ok());
    }

    #[test]
    fn param_kinds_come_from_the_schema() {
        let params = schema().param_types("messages.getHistory").unwrap();
        let peer = params.iter().find(|(n, _)| n == "peer").unwrap();
        assert!(kind_of(&peer.1) == Some(Kind::Peer));
        let params = schema().param_types("users.getUsers").unwrap();
        let ids = params.iter().find(|(n, _)| n == "id").unwrap();
        assert!(kind_of(ids.1.generic_arg.as_deref().unwrap()) == Some(Kind::User));
        let params = schema().param_types("channels.deleteMessages").unwrap();
        let ch = params.iter().find(|(n, _)| n == "channel").unwrap();
        assert!(kind_of(&ch.1) == Some(Kind::Channel));
    }

    #[test]
    fn integer_arguments_accept_strings() {
        let a = json!({"query_id": "9007199254740993", "n": 5, "bad": "x"});
        assert_eq!(req_i64(&a, "query_id").unwrap(), 9_007_199_254_740_993);
        assert_eq!(req_i64(&a, "n").unwrap(), 5);
        assert!(req_i64(&a, "bad").is_err());
        assert_eq!(opt_i64(&a, "query_id"), Some(9_007_199_254_740_993));
        assert_eq!(opt_i64(&a, "missing"), None);
    }

    #[test]
    fn method_list_matches_the_dispatcher() {
        for m in METHODS {
            assert!(has(m));
        }
        assert!(!has("get_me"));
    }
}
