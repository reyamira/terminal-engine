use crate::{SessionId, Uuid};
use serde::{Deserialize, Serialize};
use terminal_engine::{InputDelivery, InputReceipt, document::Output};

pub const MAX_INPUT: usize = 65536;
pub const CHUNK: usize = 65536;
pub const MAX_FRAME: usize = 32 * 1024 * 1024;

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

/// Requests operate on one connection's current attachment. `Input` and `Key`
/// identifiers must be fresh for each intentional write. On uncertainty only query `Receipt`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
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
}

impl Request {
    pub fn is_artifact(&self) -> bool {
        matches!(self, Self::Export { .. } | Self::Artifact { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
}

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
pub enum Change {
    /// A full, host-produced persistence checkpoint. Restore only from trusted peers.
    Full(#[serde(with = "binary")] Vec<u8>),
    Delta(Vec<Delta>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
