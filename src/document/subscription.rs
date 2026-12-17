use super::{Document, Gaps, Query, Reference, Screen, Unavailable};
use crate::Result;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Debug, Default)]
pub(super) struct Notifications {
    state: Mutex<Notice>,
    ready: Condvar,
}

#[derive(Debug, Default)]
struct Notice {
    revision: u64,
    closed: bool,
}

/// Coalesced, event-driven subscription. It retains only references, never output.
/// `Document::changes` consumes the current view; no unbounded event queue exists.
#[derive(Debug)]
pub struct Subscription {
    document: uuid::Uuid,
    query: Query,
    notifications: Arc<Notifications>,
    revision: u64,
    seen: BTreeMap<u64, (Reference, bool)>,
    initialized: bool,
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub revision: u64,
    pub added: Vec<Reference>,
    pub removed: Vec<Reference>,
    /// A retained command's screen capture became available or failed.
    pub updated: Vec<Reference>,
    pub gaps: Gaps,
    pub capturing: bool,
}

impl Subscription {
    /// Wait until a view can have changed. `None` has no deadline.
    /// Returns false on timeout or when the document closes without pending changes.
    /// An initial subscription is ready immediately, including an empty document.
    pub fn wait_for_change(&self, timeout: Option<Duration>) -> bool {
        if !self.initialized {
            return true;
        }
        let state = self.notifications.state.lock().unwrap();
        let unchanged = |state: &mut Notice| state.revision == self.revision && !state.closed;
        let state = if let Some(timeout) = timeout {
            self.notifications
                .ready
                .wait_timeout_while(state, timeout, unchanged)
                .unwrap()
                .0
        } else {
            self.notifications
                .ready
                .wait_while(state, unchanged)
                .unwrap()
        };
        state.revision != self.revision
    }

    pub fn is_closed(&self) -> bool {
        self.notifications.state.lock().unwrap().closed
    }
}

impl Document {
    pub fn subscribe(&self, query: Query) -> Subscription {
        Subscription {
            document: self.id,
            query,
            notifications: self.notifications.get_or_init(Default::default).clone(),
            revision: 0,
            seen: BTreeMap::new(),
            initialized: false,
        }
    }

    /// Added/removed references describe the latest retained query view, not every
    /// transient event. Commands evicted before consumption appear only in gaps.
    pub fn changes(&self, subscription: &mut Subscription) -> Result<Changes> {
        if subscription.document != self.id {
            return Err("subscription belongs to another document".into());
        }
        let revision = subscription.notifications.state.lock().unwrap().revision;
        if subscription.initialized && subscription.revision == revision {
            return Ok(Changes {
                revision,
                added: Vec::new(),
                removed: Vec::new(),
                updated: Vec::new(),
                gaps: self.gaps,
                capturing: self.capture,
            });
        }
        let screen_finished =
            |screen: &Screen| !matches!(screen, Screen::Unavailable(Unavailable::Disabled));
        let current: BTreeMap<_, _> = self
            .query(&subscription.query)
            .map(|command| {
                (
                    command.reference.sequence,
                    (command.reference, screen_finished(&command.screen)),
                )
            })
            .collect();
        let mut added = Vec::new();
        let mut updated = Vec::new();
        for (sequence, (reference, screen)) in &current {
            match subscription.seen.get(sequence) {
                None => added.push(*reference),
                Some((_, previous)) if screen != previous => updated.push(*reference),
                _ => {}
            }
        }
        let removed = subscription
            .seen
            .iter()
            .filter(|(sequence, _)| !current.contains_key(sequence))
            .map(|(_, (reference, _))| *reference)
            .collect();
        subscription.seen = current;
        subscription.revision = revision;
        subscription.initialized = true;
        Ok(Changes {
            revision,
            added,
            removed,
            updated,
            gaps: self.gaps,
            capturing: self.capture,
        })
    }

    pub(super) fn notify(&self) {
        if let Some(notifications) = self.notifications.get() {
            let mut state = notifications.state.lock().unwrap();
            state.revision = state
                .revision
                .checked_add(1)
                .expect("document revisions exhausted");
            notifications.ready.notify_all();
        }
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        if let Some(notifications) = self.notifications.get() {
            notifications.state.lock().unwrap().closed = true;
            notifications.ready.notify_all();
        }
    }
}
