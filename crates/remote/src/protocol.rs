use crate::{SessionId, Uuid};
use serde::{Deserialize, Serialize};
use terminal_engine::{InputDelivery, InputReceipt, document::Output};

pub const MAX_INPUT: usize = 65536;
pub const CHUNK: usize = 65536;
pub const MAX_FRAME: usize = 32 * 1024 * 1024;

/// Application wire version, independent of the crate release version.
pub const PROTOCOL_VERSION: u16 = 2;

/// Optional operations. Unknown names remain readable for future upgrades.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub operations: std::collections::BTreeSet<String>,
}

impl Capabilities {
    pub fn supports(&self, operation: &str) -> bool {
        self.operations.contains(operation)
    }

    pub(crate) fn native(files: bool) -> Self {
        let mut operations = [
            "physical_key",
            "typed_paste",
            "typed_mouse",
            "typed_focus",
            "artifacts",
            "visible_view",
            "connection_replacement",
            "semantic_snapshot",
            "semantic_subscription",
            "collaboration",
            "engine_errors",
            "remote_errors",
            "controlled_attachments",
            "session_images",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
        if files {
            operations.insert("files".into());
        }
        if cfg!(feature = "blobs") {
            operations.insert("artifact_blobs".into());
        }
        Self { operations }
    }
}

/// Result of optional negotiation. Legacy 0.2.1 connections retain their wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedProtocol {
    pub version: u16,
    pub legacy: bool,
    pub capabilities: Capabilities,
}

impl NegotiatedProtocol {
    pub(crate) fn legacy() -> Self {
        Self {
            version: PROTOCOL_VERSION,
            legacy: true,
            // The legacy wire supports these requests, but not optional blob streams.
            capabilities: {
                let mut capabilities = Capabilities::native(true);
                capabilities.operations.remove("artifact_blobs");
                capabilities.operations.remove("session_images");
                capabilities.operations.remove("typed_paste");
                capabilities.operations.remove("typed_mouse");
                capabilities.operations.remove("typed_focus");
                capabilities.operations.remove("semantic_snapshot");
                capabilities.operations.remove("semantic_subscription");
                capabilities.operations.remove("collaboration");
                capabilities.operations.remove("controlled_attachments");
                capabilities.operations.remove("engine_errors");
                capabilities.operations.remove("remote_errors");
                capabilities
            },
        }
    }

    /// Reject an unavailable operation before any command bytes are sent.
    /// This checks implementation support, not peer permissions or writer authority.
    pub fn preflight(&self, request: &Request) -> crate::Result<()> {
        let operation = match request {
            Request::Key { .. } => Some("physical_key"),
            Request::Paste { .. } => Some("typed_paste"),
            Request::Mouse { .. } => Some("typed_mouse"),
            Request::Focus { .. } => Some("typed_focus"),
            Request::Export { .. } | Request::Artifact { .. } => Some("artifacts"),
            Request::View { .. } | Request::ViewWatch { .. } => Some("visible_view"),
            Request::Download { .. } | Request::Upload { .. } => Some("files"),
            Request::Semantic => Some("semantic_snapshot"),
            Request::SemanticWatch { .. } => Some("semantic_subscription"),
            Request::AttachControlled { .. } | Request::DetachIdle => {
                Some("controlled_attachments")
            }
            Request::Collaboration
            | Request::CollaborationWatch { .. }
            | Request::Collaborate(_) => Some("collaboration"),
            _ => None,
        };
        if let Some(operation) = operation {
            self.require(operation)?;
        }
        Ok(())
    }

    /// Check an optional non-command extension, such as `artifact_blobs`.
    pub fn require(&self, operation: &str) -> crate::Result<()> {
        if self.capabilities.supports(operation) {
            Ok(())
        } else {
            Err(terminal_engine::Error::new(
                terminal_engine::ErrorKind::Unsupported,
                format!(
                    "peer does not support {operation}; upgrade the peer or use a supported operation"
                ),
            )
            .into())
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Negotiation {
    pub minimum: u16,
    pub maximum: u16,
    /// Both peers must opt in before sending appended engine-error response tags.
    #[serde(default)]
    pub engine_errors: bool,
    /// Both peers must opt in before sending appended remote-error response tags.
    #[serde(default)]
    pub remote_errors: bool,
    #[serde(default)]
    pub session_images: bool,
}

impl Negotiation {
    pub(crate) fn current() -> Self {
        Self {
            minimum: PROTOCOL_VERSION,
            maximum: PROTOCOL_VERSION,
            engine_errors: true,
            remote_errors: true,
            session_images: true,
        }
    }

    pub(crate) fn select(
        &self,
        mut capabilities: Capabilities,
    ) -> crate::Result<NegotiatedProtocol> {
        if self.minimum > self.maximum
            || self.minimum > PROTOCOL_VERSION
            || self.maximum < PROTOCOL_VERSION
        {
            return Err(crate::Error::Invalid(
                "incompatible remote protocol; upgrade the older peer".into(),
            ));
        }
        if !self.engine_errors {
            capabilities.operations.remove("engine_errors");
        }
        if !self.remote_errors {
            capabilities.operations.remove("remote_errors");
        }
        if !self.session_images {
            capabilities.operations.remove(crate::images::OPERATION);
        }
        Ok(NegotiatedProtocol {
            version: PROTOCOL_VERSION,
            legacy: false,
            capabilities,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum NegotiationReply {
    Supported(NegotiatedProtocol),
    Unsupported,
}

/// Local permissions, never accepted from the wire. Unscoped peers can read
/// live state and scrollback. Session grants without history see only visible text.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Access {
    pub write: bool,
    pub history: bool,
    pub files: bool,
}

impl Access {
    pub const READ_ONLY: Self = Self {
        write: false,
        history: false,
        files: false,
    };
    pub const ALL: Self = Self {
        write: true,
        history: true,
        files: true,
    };
}

/// Requests operate on one connection's current attachment. Input identifiers must
/// be fresh for each intentional write. On uncertainty only query `Receipt`.
// Postcard uses declaration order for local RPC identifiers. Preserve the
// published order and append new variants; JSON names do not pin these tags.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Request {
    List,
    Attach {
        session: SessionId,
    },
    Claim,
    Release,
    Sync {
        since: Option<Cursor>,
    },
    Watch {
        since: Cursor,
    },
    /// Current visible text only; never sends deltas or hidden terminal state.
    View {
        since: Option<Cursor>,
    },
    ViewWatch {
        since: Cursor,
    },
    Input {
        id: Uuid,
        #[serde(with = "binary")]
        bytes: Vec<u8>,
    },
    Receipt {
        id: Uuid,
    },
    Resize {
        columns: u32,
        rows: u32,
    },
    History {
        after: Option<u64>,
        limit: u32,
    },
    Checkpoint,
    /// Freeze an immutable export of the attached session.
    Export {
        kind: crate::artifact::Kind,
    },
    /// Re-fetch one aligned, bounded range. History permission is required.
    Artifact {
        id: crate::artifact::Id,
        offset: u64,
    },
    Download {
        name: String,
        offset: u64,
    },
    Upload {
        name: String,
        offset: u64,
        #[serde(with = "binary")]
        bytes: Vec<u8>,
        finish: bool,
    },
    /// Encode one physical key with the host terminal's current modes.
    Key {
        id: Uuid,
        event: terminal_engine::KeyInput,
    },
    /// Host-side current reports. Requires history permission; never grants authority.
    Semantic,
    /// Incremental host observations on a separate stream. Requires history permission.
    /// `None` starts at current state; a cursor resumes bounded retained evidence.
    SemanticWatch {
        since: Option<SemanticCursor>,
    },
    /// Current connection-scoped presence and collaboration state.
    Collaboration,
    CollaborationWatch {
        since: Option<crate::collaboration::Cursor>,
    },
    Collaborate(crate::collaboration::Command),
    /// Attach with narrower control rights. Limits apply before presence is published.
    /// These limits never enlarge the authenticated transport grant.
    AttachControlled {
        session: SessionId,
        write: bool,
        expires: Option<u64>,
    },
    /// Detach only when this connection is not the writer.
    /// Returns `Ok` when detached, or `Attached` when writer authority prevents eviction.
    DetachIdle,
    /// Paste only after explicit approval for the reviewed bracketed-paste mode.
    /// A mode change rejects the entire paste; obtain new approval before retrying.
    Paste {
        id: Uuid,
        #[serde(with = "binary")]
        bytes: Vec<u8>,
        approved: bool,
        bracketed: bool,
    },
    /// Encode pointer input with the host terminal's current modes and geometry.
    Mouse {
        id: Uuid,
        event: terminal_engine::MouseInput,
    },
    /// Encode focus reporting only when the host terminal requests it.
    Focus {
        id: Uuid,
        focused: bool,
    },
}

impl Request {
    pub fn is_artifact(&self) -> bool {
        matches!(self, Self::Export { .. } | Self::Artifact { .. })
    }

    pub(crate) fn attachment(&self) -> Option<SessionId> {
        match self {
            Self::Attach { session } | Self::AttachControlled { session, .. } => Some(*session),
            _ => None,
        }
    }

    pub(crate) fn input_id(&self) -> Option<Uuid> {
        match self {
            Self::Input { id, .. }
            | Self::Key { id, .. }
            | Self::Paste { id, .. }
            | Self::Mouse { id, .. }
            | Self::Focus { id, .. } => Some(*id),
            _ => None,
        }
    }
}

// Keep published Postcard identifiers stable, as for Request above.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Response {
    Sessions(Vec<SessionId>),
    Attached(SessionId),
    Ok,
    Update(Update),
    Input(InputStatus),
    History(History),
    Checkpoint(#[serde(with = "binary")] Vec<u8>),
    Export(crate::artifact::Manifest),
    Artifact(crate::artifact::Range),
    Chunk {
        offset: u64,
        #[serde(with = "binary")]
        bytes: Vec<u8>,
        eof: bool,
    },
    Uploaded {
        offset: u64,
    },
    Failure(String),
    Uncertain(String),
    Semantic {
        session: SessionId,
        intelligence: terminal_engine::TerminalIntelligence,
        /// Selected shell command, not an inferred foreground process.
        active_command_id: Option<u64>,
        /// Bounded host identities and relationships, without command text or output.
        commands: Vec<terminal_engine::SemanticCommand>,
    },
    SemanticUpdate(SemanticUpdate),
    Collaboration(crate::collaboration::Snapshot),
    /// Sent only when both peers negotiated `engine_errors`.
    EngineFailure(crate::EngineFailure),
    /// Sent only when both peers negotiated `remote_errors`.
    RemoteFailure(crate::RemoteFailure),
}

impl Response {
    pub(crate) fn with_image_support(mut self, supported: bool) -> Self {
        if !supported
            && let Self::Update(update) = &mut self
            && let Change::Delta(events) = &mut update.change
        {
            for event in events {
                if let Delta::OutputWithImages(bytes) = event {
                    *event = Delta::Output(std::mem::take(bytes));
                }
            }
        }
        self
    }
}

/// Semantic revisions are independent of output, frame and signal revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticCursor {
    pub session: SessionId,
    pub revision: u64,
    /// Capture changes are observable even when no report advanced the revision.
    pub enabled: bool,
}

/// Point-in-time host evidence supplied on subscription and after a retention gap.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SemanticSnapshot {
    pub intelligence: terminal_engine::TerminalIntelligence,
    pub active_command_id: Option<u64>,
    pub commands: Vec<terminal_engine::SemanticCommand>,
}

/// A bounded page. A gap never establishes a missing transition.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SemanticUpdate {
    pub cursor: SemanticCursor,
    pub timeline: terminal_engine::SemanticTimelineBatch,
    pub snapshot: Option<SemanticSnapshot>,
}

/// Per-response ceiling, independent of the host's local retention capacity.
pub const MAX_SEMANTIC_ENTRIES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub session: SessionId,
    pub sequence: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Update {
    pub cursor: Cursor,
    pub change: Change,
    pub exit_code: Option<i32>,
    pub drained: bool,
    pub exited: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// A full, host-produced persistence checkpoint. Restore only from trusted peers.
    Full(#[serde(with = "binary")] Vec<u8>),
    Delta(Vec<Delta>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Delta {
    Output(#[serde(with = "binary")] Vec<u8>),
    Resize {
        columns: u32,
        rows: u32,
        cell_width: u32,
        cell_height: u32,
    },
    Exit {
        code: Option<i32>,
    },
    Drained,
    /// The output references acquired pixels on a negotiated image stream.
    OutputWithImages(#[serde(with = "binary")] Vec<u8>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History {
    pub entries: Vec<HistoryEntry>,
    pub evicted: u64,
    pub more: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub sequence: u64,
    pub exit_code: Option<i32>,
    pub output: Output,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum InputStatus {
    /// Missing or expired evidence does not establish that the input was lost.
    Unknown,
    Accepted {
        receipt: InputReceipt,
        delivery: InputDelivery,
    },
}

pub(crate) mod binary {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(crate) fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(data, &STANDARD))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        let data = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        STANDARD.decode(data.as_bytes()).map_err(D::Error::custom)
    }
}

#[cfg(all(test, feature = "device"))]
mod tests;
