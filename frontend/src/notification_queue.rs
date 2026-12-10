//! Notification presentation checks and bounded FIFO for account preference writes.
//! Revisions are assigned only when
//! a command leaves the queue, after the preceding server response was applied.
use std::collections::VecDeque;
use thiscord_shared::{
    ids::CallId,
    notifications::{Alert, Kind, Request, Target},
};

pub fn can_present(alert: &Alert, ringing: &[CallId]) -> bool {
    alert.call_id.is_none_or(|id| ringing.contains(&id))
}

/// A message alert for the chat already on screen in a focused, visible app
/// window plays no sound and shows no banner, mentions included. `open` is the
/// server channel or conversation currently shown, if any. Calls still ring.
pub fn already_seen(alert: &Alert, open: Option<Target>, focused: bool) -> bool {
    focused
        && matches!(alert.kind, Kind::DirectMessage | Kind::GuildMessage)
        && alert.call_id.is_none()
        && open == Some(alert.target)
}

#[derive(Clone, Default)]
pub struct PreferenceQueue(VecDeque<Request>);
impl PreferenceQueue {
    pub fn push(&mut self, request: Request) -> Result<(), &'static str> {
        if self.0.len() >= 32 {
            return Err("Too many pending notification changes. Try again after saving.");
        }
        self.0.push_back(request);
        Ok(())
    }
    pub fn next(&mut self, revision: i64) -> Option<Request> {
        let mut request = self.0.pop_front()?;
        match &mut request {
            Request::SetDefault { revision: r, .. }
            | Request::SetSubscription { revision: r, .. }
            | Request::RemoveSubscription { revision: r, .. } => *r = revision,
            _ => {}
        }
        Some(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thiscord_shared::notifications::{Delivery, Snooze};
    fn alert(kind: Kind, target: Target) -> Alert {
        Alert {
            id: "a".into(),
            target,
            kind,
            title: "Source".into(),
            delivery: Delivery::default_for(kind),
            actor: None,
            call_id: None,
            version: None,
            guild_icon_id: None,
        }
    }
    #[test]
    fn open_chat_in_a_focused_window_is_silent_but_calls_and_other_chats_alert() {
        let conversation = Target::Conversation {
            conversation_id: "22222222-2222-4222-8222-222222222222".parse().unwrap(),
        };
        let other = Target::Conversation {
            conversation_id: "33333333-3333-4333-8333-333333333333".parse().unwrap(),
        };
        let channel = Target::Channel {
            guild_id: "44444444-4444-4444-8444-444444444444".parse().unwrap(),
            channel_id: "55555555-5555-4555-8555-555555555555".parse().unwrap(),
        };
        let sibling = Target::Channel {
            guild_id: "44444444-4444-4444-8444-444444444444".parse().unwrap(),
            channel_id: "66666666-6666-4666-8666-666666666666".parse().unwrap(),
        };
        let dm = alert(Kind::DirectMessage, conversation);
        assert!(already_seen(&dm, Some(conversation), true));
        // Unfocused or hidden window, another chat open, or nothing open.
        assert!(!already_seen(&dm, Some(conversation), false));
        assert!(!already_seen(&dm, Some(other), true));
        assert!(!already_seen(&dm, Some(channel), true));
        assert!(!already_seen(&dm, None, true));
        // Server messages, mentions included (same kind and target).
        let message = alert(Kind::GuildMessage, channel);
        assert!(already_seen(&message, Some(channel), true));
        assert!(!already_seen(&message, Some(sibling), true));
        assert!(!already_seen(&message, Some(channel), false));
        // Calls always ring; voice and update alerts are not chat messages.
        let mut call = alert(Kind::IncomingCall, conversation);
        call.call_id = Some("11111111-1111-4111-8111-111111111111".parse().unwrap());
        assert!(!already_seen(&call, Some(conversation), true));
        assert!(!already_seen(
            &alert(Kind::VoiceJoin, channel),
            Some(channel),
            true
        ));
        assert!(!already_seen(
            &alert(Kind::Update, Target::Updates),
            Some(Target::Updates),
            true
        ));
    }
    #[test]
    fn delayed_native_failure_does_not_restore_an_ended_call_in_app() {
        let call = "11111111-1111-4111-8111-111111111111".parse().unwrap();
        let conversation = "22222222-2222-4222-8222-222222222222".parse().unwrap();
        let alert = Alert {
            id: format!("{call}"),
            target: Target::Conversation {
                conversation_id: conversation,
            },
            kind: Kind::IncomingCall,
            title: "Incoming call".into(),
            delivery: Delivery::default_for(Kind::IncomingCall),
            actor: None,
            call_id: Some(call),
            version: None,
            guild_icon_id: None,
        };
        assert!(can_present(&alert, &[call]));
        // Native show has been started; a pushed end arrives before its error.
        assert!(!can_present(&alert, &[]));
    }
    #[test]
    fn snooze_waits_behind_save_and_later_edits_use_returned_revision() {
        let mut queue = PreferenceQueue::default();
        queue
            .push(Request::SetDefault {
                revision: 0,
                kind: Kind::Update,
                delivery: Delivery::default_for(Kind::Update),
            })
            .unwrap();
        assert!(matches!(
            queue.next(7),
            Some(Request::SetDefault { revision: 7, .. })
        ));
        // First command is in flight when a banner snooze and another edit arrive.
        queue
            .push(Request::Snooze {
                target: Target::Updates,
                duration: Snooze::Hour1,
            })
            .unwrap();
        queue
            .push(Request::RemoveSubscription {
                revision: 7,
                target: Target::Updates,
            })
            .unwrap();
        assert!(matches!(
            queue.next(8),
            Some(Request::Snooze {
                duration: Snooze::Hour1,
                ..
            })
        ));
        assert!(matches!(
            queue.next(9),
            Some(Request::RemoveSubscription { revision: 9, .. })
        ));
        assert!(queue.next(10).is_none());
    }
}
