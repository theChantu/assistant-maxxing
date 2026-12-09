//! Live progress of a running turn, for channels that can show it as it happens.
//!
//! A listener subscribes to one turn by the operation id its message was sent with, before it
//! sends the message. While the turn runs, the conversation service publishes text as it streams,
//! and tools as they start and finish. Nothing is stored: the finished reply still arrives the
//! usual way, so a missed event never changes the transcript.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::identity::UserId;

/// Enough room for a burst of text pieces between two reads by a slow listener.
const CAPACITY: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum TurnEvent {
    /// The model has been asked for its next step.
    Thinking,
    /// A piece of reply text.
    Text {
        text: String,
    },
    /// The text so far led up to tool calls, so it is not the reply.
    TextReset,
    ToolStarted {
        name: String,
    },
    ToolFinished {
        name: String,
        ok: bool,
    },
}

type Key = (UserId, String);

/// Turns someone is listening to, by owner and operation id.
#[derive(Clone, Default)]
pub(crate) struct TurnEvents {
    channels: Arc<Mutex<HashMap<Key, broadcast::Sender<TurnEvent>>>>,
}

impl TurnEvents {
    /// Listens to the turn the owner will start with `operation_id`. Drop the returned
    /// subscription to stop listening.
    pub(crate) fn subscribe(&self, user_id: UserId, operation_id: &str) -> TurnSubscription {
        let key = (user_id, operation_id.to_owned());
        let receiver = self
            .lock()
            .entry(key.clone())
            .or_insert_with(|| broadcast::channel(CAPACITY).0)
            .subscribe();
        TurnSubscription {
            events: self.clone(),
            key,
            receiver: Some(receiver),
        }
    }

    /// Whether anyone listens, so a turn only streams when it will be seen.
    pub(crate) fn is_watched(&self, user_id: UserId, operation_id: &str) -> bool {
        self.lock()
            .get(&(user_id, operation_id.to_owned()))
            .is_some_and(|sender| sender.receiver_count() > 0)
    }

    /// Sends an event to the turn's listeners, if any. Never fails the turn.
    pub(crate) fn publish(&self, user_id: UserId, operation_id: &str, event: TurnEvent) {
        if let Some(sender) = self.lock().get(&(user_id, operation_id.to_owned())) {
            let _ = sender.send(event);
        }
    }

    /// Ends the turn's stream: listeners see it close once they have read what was sent.
    pub(crate) fn finish(&self, user_id: UserId, operation_id: &str) {
        self.lock().remove(&(user_id, operation_id.to_owned()));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, broadcast::Sender<TurnEvent>>> {
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One listener's view of a turn. The channel is removed once its last listener leaves.
pub(crate) struct TurnSubscription {
    events: TurnEvents,
    key: Key,
    receiver: Option<broadcast::Receiver<TurnEvent>>,
}

impl TurnSubscription {
    /// The next event, or `None` once the turn has finished. A listener that falls behind skips
    /// what it missed; the finished reply makes up for it.
    pub(crate) async fn next(&mut self) -> Option<TurnEvent> {
        let receiver = self.receiver.as_mut()?;
        loop {
            match receiver.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

impl Drop for TurnSubscription {
    fn drop(&mut self) {
        drop(self.receiver.take());
        let mut channels = self.events.lock();
        if channels
            .get(&self.key)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            channels.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> UserId {
        UserId::from_i64(1)
    }

    #[tokio::test]
    async fn a_listener_sees_its_turn_in_order_until_it_finishes() {
        let events = TurnEvents::default();
        let mut subscription = events.subscribe(owner(), "op-1");
        assert!(events.is_watched(owner(), "op-1"));
        events.publish(owner(), "op-1", TurnEvent::Thinking);
        events.publish(owner(), "op-2", TurnEvent::TextReset);
        events.publish(owner(), "op-1", TurnEvent::Text { text: "Hi".into() });
        events.finish(owner(), "op-1");

        assert_eq!(subscription.next().await, Some(TurnEvent::Thinking));
        assert_eq!(
            subscription.next().await,
            Some(TurnEvent::Text { text: "Hi".into() })
        );
        assert_eq!(subscription.next().await, None);
    }

    #[test]
    fn publishing_without_listeners_does_nothing_and_leaving_cleans_up() {
        let events = TurnEvents::default();
        events.publish(owner(), "op", TurnEvent::Thinking);
        assert!(!events.is_watched(owner(), "op"));
        let subscription = events.subscribe(owner(), "op");
        assert!(!events.is_watched(UserId::from_i64(2), "op"));
        drop(subscription);
        assert!(events.lock().is_empty());
    }

    #[test]
    fn events_serialize_with_a_type_tag() {
        let event = TurnEvent::ToolFinished {
            name: "list_todos".into(),
            ok: true,
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({"type": "tool_finished", "name": "list_todos", "ok": true})
        );
    }
}
