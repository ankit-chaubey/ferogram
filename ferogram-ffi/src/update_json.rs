//! `Update` to JSON.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ferogram::Update;
use ferogram::update::IncomingMessage;
use ferogram_tl_types as tl;
use ferogram_tl_types::Serializable;
use serde_json::{Value, json};

use crate::schema::{long_json, schema};

fn peer_parts(p: &tl::enums::Peer) -> (&'static str, i64) {
    match p {
        tl::enums::Peer::User(u) => ("user", u.user_id),
        tl::enums::Peer::Chat(c) => ("chat", c.chat_id),
        tl::enums::Peer::Channel(c) => ("channel", c.channel_id),
    }
}

fn peer_id(p: &tl::enums::Peer) -> i64 {
    peer_parts(p).1
}

fn peer(p: &tl::enums::Peer) -> Value {
    let (kind, id) = peer_parts(p);
    json!({ "kind": kind, "id": id })
}

fn peer_opt(p: &Option<tl::enums::Peer>) -> Value {
    p.as_ref().map(peer).unwrap_or(Value::Null)
}

pub(crate) fn tl_json<T: Serializable>(v: &T, ty: &str) -> Value {
    schema()
        .decode_type(ty, &v.to_bytes())
        .unwrap_or_else(|e| json!({ "_error": e }))
}

fn tl_opt<T: Serializable>(v: &Option<T>, ty: &str) -> Value {
    v.as_ref().map(|x| tl_json(x, ty)).unwrap_or(Value::Null)
}

fn tl_list<T: Serializable>(v: &[T], ty: &str) -> Value {
    Value::Array(v.iter().map(|x| tl_json(x, ty)).collect())
}

fn bytes(b: &[u8]) -> Value {
    json!({ "base64": B64.encode(b), "text": std::str::from_utf8(b).ok() })
}

fn chat_type(m: &IncomingMessage) -> &'static str {
    if m.is_private() {
        "private"
    } else if m.is_group() {
        "group"
    } else if m.is_channel() {
        "channel"
    } else {
        "unknown"
    }
}

pub fn message(kind: &str, m: &IncomingMessage) -> Value {
    json!({
        "type": kind,
        "id": m.id(),
        "chat_id": m.chat_id(),
        "chat_type": chat_type(m),
        "sender_id": m.effective_sender_id().map(|p| peer_id(&p)),
        "text": m.text(),
        "date": m.date(),
        "outgoing": m.outgoing(),
        "raw": tl_json(&m.raw, "Message"),
    })
}

fn snake(name: &str) -> String {
    let mut s = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                s.push('_');
            }
            s.push(c.to_ascii_lowercase());
        } else {
            s.push(c);
        }
    }
    s
}

pub fn update(u: &Update) -> Value {
    match u {
        Update::NewMessage(m) => message("new_message", m),
        Update::MessageEdited(m) => message("message_edited", m),
        Update::MessageDeleted(d) => json!({
            "type": "message_deleted",
            "message_ids": d.message_ids,
            "channel_id": d.channel_id,
        }),
        Update::CallbackQuery(q) => json!({
            "type": "callback_query",
            "query_id": long_json(q.query_id),
            "user_id": q.user_id,
            "chat_id": q.chat_id(),
            "peer": peer_opt(&q.chat_peer),
            "message_id": q.message_id,
            "chat_instance": long_json(q.chat_instance),
            "data": q.data_raw.as_deref().map(bytes),
            "game_short_name": q.game_short_name,
            "inline_msg_id": tl_opt(&q.inline_msg_id, "InputBotInlineMessageId"),
        }),
        Update::InlineQuery(q) => json!({
            "type": "inline_query",
            "query_id": long_json(q.query_id),
            "user_id": q.user_id,
            "query": q.query,
            "offset": q.offset,
            "peer": peer_opt(&q.peer),
        }),
        Update::InlineSend(q) => json!({
            "type": "inline_send",
            "user_id": q.user_id,
            "query": q.query,
            "id": q.id,
            "msg_id": tl_opt(&q.msg_id, "InputBotInlineMessageId"),
        }),
        Update::UserStatus(s) => json!({
            "type": "user_status",
            "user_id": s.user_id,
            "status": tl_json(&s.status, "UserStatus"),
        }),
        Update::UserTyping(a) => json!({
            "type": "user_typing",
            "peer": peer(&a.peer),
            "user_id": a.user_id,
            "action": tl_json(&a.action, "SendMessageAction"),
        }),
        Update::ParticipantUpdate(p) => json!({
            "type": "participant_update",
            "chat_id": p.chat_id,
            "user_id": p.user_id,
            "actor_id": p.actor_id,
            "date": p.date,
            "qts": p.qts,
            "is_channel": p.is_channel,
            "prev_participant": tl_opt(&p.prev_participant, "ChatParticipant"),
            "new_participant": tl_opt(&p.new_participant, "ChatParticipant"),
            "prev_channel_participant": tl_opt(&p.prev_channel_participant, "ChannelParticipant"),
            "new_channel_participant": tl_opt(&p.new_channel_participant, "ChannelParticipant"),
            "invite": tl_opt(&p.invite, "ExportedChatInvite"),
        }),
        Update::JoinRequest(j) => json!({
            "type": "join_request",
            "peer": peer(&j.peer),
            "user_id": j.user_id,
            "about": j.about,
            "invite": tl_json(&j.invite, "ExportedChatInvite"),
            "date": j.date,
            "qts": j.qts,
        }),
        Update::MessageReaction(r) => json!({
            "type": "message_reaction",
            "peer": peer(&r.peer),
            "msg_id": r.msg_id,
            "date": r.date,
            "actor": peer(&r.actor),
            "old_reactions": tl_list(&r.old_reactions, "Reaction"),
            "new_reactions": tl_list(&r.new_reactions, "Reaction"),
            "qts": r.qts,
        }),
        Update::PollVote(v) => json!({
            "type": "poll_vote",
            "poll_id": long_json(v.poll_id),
            "peer": peer(&v.peer),
            "options": v.options.iter().map(|o| bytes(o)).collect::<Vec<_>>(),
            "positions": v.positions,
            "qts": v.qts,
        }),
        Update::BotStopped(b) => json!({
            "type": "bot_stopped",
            "user_id": b.user_id,
            "date": b.date,
            "stopped": b.stopped,
            "qts": b.qts,
        }),
        Update::ShippingQuery(q) => json!({
            "type": "shipping_query",
            "query_id": long_json(q.query_id),
            "user_id": q.user_id,
            "payload": bytes(&q.payload),
            "shipping_address": tl_json(&q.shipping_address, "PostAddress"),
        }),
        Update::PreCheckoutQuery(q) => json!({
            "type": "pre_checkout_query",
            "query_id": long_json(q.query_id),
            "user_id": q.user_id,
            "payload": bytes(&q.payload),
            "info": tl_opt(&q.info, "PaymentRequestedInfo"),
            "shipping_option_id": q.shipping_option_id,
            "currency": q.currency,
            "total_amount": q.total_amount,
        }),
        Update::ChatBoost(b) => json!({
            "type": "chat_boost",
            "peer": peer(&b.peer),
            "boost": tl_json(&b.boost, "Boost"),
            "qts": b.qts,
        }),
        Update::GuestChatQuery(g) => json!({
            "type": "guest_chat_query",
            "query_id": long_json(g.query_id),
            "message": message("message", &g.message),
            "reference_messages": g.reference_messages.iter().map(|m| message("message", m)).collect::<Vec<_>>(),
            "qts": g.qts,
        }),
        Update::Raw(r) => {
            let raw = tl_json(&r.inner, "Update");
            json!({
                "type": "raw",
                "name": raw.get("_").cloned().unwrap_or(Value::Null),
                "raw": raw,
            })
        }
        other => {
            // Variants added to the library after this mapping was written.
            let dbg = format!("{other:?}");
            let name = dbg
                .split(|c: char| c == '(' || c == ' ' || c == '{')
                .next()
                .unwrap_or("unknown");
            let mut debug = dbg.clone();
            if debug.len() > 4096 {
                let mut cut = 4096;
                while !debug.is_char_boundary(cut) {
                    cut -= 1;
                }
                debug.truncate(cut);
            }
            json!({ "type": snake(name), "debug": debug })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_update_becomes_full_json() {
        let inner = tl::enums::Update::DeleteMessages(tl::types::UpdateDeleteMessages {
            messages: vec![1, 2],
            pts: 3,
            pts_count: 1,
        });
        let u = Update::Raw(Box::new(ferogram::update::RawUpdate { constructor_id: 0, inner }));
        let v = update(&u);
        assert_eq!(v["type"], "raw");
        assert_eq!(v["name"], "updateDeleteMessages");
        assert_eq!(v["raw"]["messages"], json!([1, 2]));
        assert_eq!(v["raw"]["pts"], 3);
    }

    #[test]
    fn tl_values_convert_by_type_name() {
        let status = tl::enums::UserStatus::Empty;
        assert_eq!(tl_json(&status, "UserStatus")["_"], "userStatusEmpty");
        let bad = tl_json(&status, "NoSuchType");
        assert!(bad.get("_error").is_some());
    }

    #[test]
    fn ids_above_2_pow_53_are_strings() {
        assert_eq!(long_json(7), json!(7));
        assert_eq!(long_json(9_007_199_254_740_992), json!(9_007_199_254_740_992_i64));
        assert_eq!(long_json(9_007_199_254_740_993), json!("9007199254740993"));
        assert_eq!(long_json(-9_007_199_254_740_993), json!("-9007199254740993"));
    }

    #[test]
    fn peers_and_bytes() {
        let p = tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 9 });
        assert_eq!(peer(&p), json!({"kind": "channel", "id": 9}));
        assert_eq!(bytes(b"hi")["text"], "hi");
        assert_eq!(bytes(&[0xff])["text"], Value::Null);
    }
}
