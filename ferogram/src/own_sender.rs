use ferogram_tl_types as tl;

pub(crate) fn set_own_sender(update: &mut tl::enums::Update, self_id: i64) {
    if self_id == 0 {
        return;
    }
    let tl::enums::Update::NewMessage(new) = update else {
        return;
    };
    let tl::enums::Message::Message(msg) = &mut new.message else {
        return;
    };
    let tl::enums::Peer::User(peer) = &msg.peer_id else {
        return;
    };
    let peer_id = peer.user_id;
    let from_peer = matches!(&msg.from_id, Some(tl::enums::Peer::User(f)) if f.user_id == peer_id);
    if msg.out && peer_id != self_id && from_peer {
        msg.from_id = Some(tl::enums::Peer::User(tl::types::PeerUser {
            user_id: self_id,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::make_short_dm;

    fn short(out: bool, user_id: i64) -> tl::enums::Update {
        let msg = make_short_dm(tl::types::UpdateShortMessage {
            out,
            mentioned: false,
            media_unread: false,
            silent: false,
            id: 1,
            user_id,
            message: "hi".into(),
            pts: 1,
            pts_count: 1,
            date: 0,
            fwd_from: None,
            via_bot_id: None,
            reply_to: None,
            entities: None,
            ttl_period: None,
        });
        tl::enums::Update::NewMessage(tl::types::UpdateNewMessage {
            message: msg.raw,
            pts: 1,
            pts_count: 1,
        })
    }

    fn sender(update: &tl::enums::Update) -> Option<i64> {
        let tl::enums::Update::NewMessage(new) = update else {
            return None;
        };
        let tl::enums::Message::Message(msg) = &new.message else {
            return None;
        };
        match msg.from_id.as_ref()? {
            tl::enums::Peer::User(u) => Some(u.user_id),
            _ => None,
        }
    }

    #[test]
    fn outgoing_message_gets_the_own_id() {
        let mut update = short(true, 500);
        set_own_sender(&mut update, 42);
        assert_eq!(sender(&update), Some(42));
    }

    #[test]
    fn incoming_message_keeps_the_peer() {
        let mut update = short(false, 500);
        set_own_sender(&mut update, 42);
        assert_eq!(sender(&update), Some(500));
    }

    #[test]
    fn unknown_own_id_changes_nothing() {
        let mut update = short(true, 500);
        set_own_sender(&mut update, 0);
        assert_eq!(sender(&update), Some(500));
    }

    #[test]
    fn saved_messages_stay_the_same() {
        let mut update = short(true, 42);
        set_own_sender(&mut update, 42);
        assert_eq!(sender(&update), Some(42));
    }
}
