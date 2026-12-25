use crate::state::SecretChatState;

const MAX_PENDING_GAP: i32 = 512;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    Next,
    Gap { start: i32, end: i32 },
    Missed,
    Reject,
}

impl SecretChatState {
    pub(crate) fn accept_incoming(&mut self, got: i32) -> Incoming {
        if got < 0 || got % 2 != self.in_seq_no_x {
            return Incoming::Reject;
        }
        let expected = self.wire_in_seq_no();
        if got == expected {
            self.in_seq_no += 1;
            return Incoming::Next;
        }
        if got > expected {
            if (got - expected) / 2 > MAX_PENDING_GAP {
                return Incoming::Reject;
            }
            let end = got - 2;
            self.gaps.extend((expected..=end).step_by(2));
            self.in_seq_no = (got - self.in_seq_no_x) / 2 + 1;
            return Incoming::Gap {
                start: expected,
                end,
            };
        }
        if self.gaps.remove(&got) {
            Incoming::Missed
        } else {
            Incoming::Reject
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(admin: bool) -> SecretChatState {
        SecretChatState::new(1, 0, [0u8; 256], admin, 1)
    }

    #[test]
    fn in_order_messages_advance_the_counter() {
        let mut c = chat(true);
        assert_eq!(c.accept_incoming(0), Incoming::Next);
        assert_eq!(c.accept_incoming(2), Incoming::Next);
        assert_eq!(c.in_seq_no, 2);
    }

    #[test]
    fn parity_follows_the_chat_role() {
        let mut admin = chat(true);
        assert_eq!(admin.accept_incoming(1), Incoming::Reject);
        let mut guest = chat(false);
        assert_eq!(guest.accept_incoming(0), Incoming::Reject);
        assert_eq!(guest.accept_incoming(1), Incoming::Next);
        assert_eq!(guest.in_seq_no, 1);
    }

    #[test]
    fn replayed_message_is_rejected_and_not_counted() {
        let mut c = chat(true);
        assert_eq!(c.accept_incoming(0), Incoming::Next);
        assert_eq!(c.accept_incoming(0), Incoming::Reject);
        assert_eq!(c.in_seq_no, 1);
        assert_eq!(c.accept_incoming(2), Incoming::Next);
    }

    #[test]
    fn gap_requests_the_missing_range_and_accepts_the_resend() {
        let mut c = chat(true);
        assert_eq!(c.accept_incoming(0), Incoming::Next);
        assert_eq!(c.accept_incoming(6), Incoming::Gap { start: 2, end: 4 });
        assert_eq!(c.in_seq_no, 4);
        assert_eq!(c.accept_incoming(2), Incoming::Missed);
        assert_eq!(c.accept_incoming(2), Incoming::Reject);
        assert_eq!(c.accept_incoming(4), Incoming::Missed);
        assert!(c.gaps.is_empty());
        assert_eq!(c.accept_incoming(8), Incoming::Next);
    }

    #[test]
    fn absurd_jump_is_rejected() {
        let mut c = chat(true);
        assert_eq!(c.accept_incoming(i32::MAX - 1), Incoming::Reject);
        assert_eq!(c.in_seq_no, 0);
        assert!(c.gaps.is_empty());
    }

    #[test]
    fn negative_number_is_rejected() {
        let mut c = chat(true);
        assert_eq!(c.accept_incoming(-2), Incoming::Reject);
    }
}
