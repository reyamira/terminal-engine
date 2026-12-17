use crate::contract::Failure;

use super::{
    Result, failure,
    framing::{CountBytes, fits_response},
};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, num::NonZeroUsize};
use terminal_engine::{
    SessionId,
    attachment::{Attachment, AttachmentError, AttachmentRegistry, SyncCursor, WriterLease},
};

pub(super) fn attachment_error(error: AttachmentError) -> Failure {
    failure(
        match error {
            AttachmentError::MissingSession => "missing_session",
            AttachmentError::StaleAttachment => "stale_attachment",
            AttachmentError::WriterOwned => "input_owned",
            AttachmentError::StaleWriter => "input_required",
        },
        error,
    )
}

#[derive(Serialize)]
pub(super) struct Patch {
    set: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remove: Vec<String>,
    #[serde(skip)]
    bytes: usize,
}

pub(super) struct State {
    pub(super) attachments: AttachmentRegistry<Value, Patch>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            attachments: AttachmentRegistry::new(NonZeroUsize::new(64).unwrap()),
        }
    }
}
impl State {
    pub(super) fn publish(&mut self, id: SessionId, snapshot: &Value) -> Result<()> {
        let Some(previous) = self.attachments.state(id) else {
            return Err(failure("missing_session", "The session was terminated."));
        };
        if previous != snapshot {
            let set = snapshot
                .as_object()
                .expect("snapshot object")
                .iter()
                .filter(|(key, value)| previous.get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let remove = previous
                .as_object()
                .expect("snapshot object")
                .keys()
                .filter(|key| snapshot.get(*key).is_none())
                .cloned()
                .collect();
            let mut patch = Patch {
                set,
                remove,
                bytes: 0,
            };
            let mut counter = CountBytes(0);
            serde_json::to_writer(&mut counter, &patch).expect("snapshot patch JSON");
            patch.bytes = counter.0;
            self.attachments
                .publish(id, snapshot.clone(), patch)
                .map_err(attachment_error)?;
            self.attachments
                .limit_history(id, 8 * 1024 * 1024, |patch| patch.bytes)
                .map_err(attachment_error)?;
        }
        Ok(())
    }

    pub(super) fn sync(&self, attached: &Attachment, cursor: Option<SyncCursor>) -> Result<Value> {
        let sync = self
            .attachments
            .sync(attached, cursor)
            .map_err(attachment_error)?;
        if fits_response(&sync) {
            return Ok(serde_json::to_value(sync).expect("state sync JSON"));
        }
        let full = self
            .attachments
            .sync(attached, None)
            .map_err(attachment_error)?;
        if !fits_response(&full) {
            return Err(failure(
                "response_too_large",
                "The full sync snapshot exceeds the 1 MiB JSON-line limit. No cursor or partial state was returned.",
            ));
        }
        Ok(serde_json::to_value(full).expect("full state sync JSON"))
    }
}

pub(super) struct Attached {
    pub(super) handle: Attachment,
    pub(super) writer: Option<WriterLease>,
}

pub(super) fn release(state: &mut State, attached: &mut Option<Attached>) {
    if let Some(attached) = attached.take() {
        let _ = state.attachments.disconnect(&attached.handle);
    }
}
