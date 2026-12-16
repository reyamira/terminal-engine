use super::RevisionGuard;
use crate::capture::SynchronizationState;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use terminal_engine::{SessionId, SessionInfo, TerminalIntelligence, automation};

/// Owned session metadata, with the same wire fields as native `SessionInfo`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SessionSnapshot {
    pub id: SessionId,
    pub kind: String,
    pub pid: Option<u32>,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub columns: u32,
    pub rows: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub revision: u64,
    pub title: String,
    pub cwd: Option<String>,
    pub scrollback_rows: u32,
    pub viewport_offset: u32,
    pub alternate_screen: bool,
    pub synchronized_output: bool,
    pub mouse_shape: String,
    pub preedit: String,
    pub image_count: usize,
    pub placement_count: usize,
}

impl From<SessionInfo> for SessionSnapshot {
    fn from(info: SessionInfo) -> Self {
        Self {
            id: info.id,
            kind: info.kind.into(),
            pid: info.pid,
            alive: info.alive,
            exit_code: info.exit_code,
            columns: info.columns,
            rows: info.rows,
            cell_width: info.cell_width,
            cell_height: info.cell_height,
            revision: info.revision,
            title: info.title,
            cwd: info.cwd,
            scrollback_rows: info.scrollback_rows,
            viewport_offset: info.viewport_offset,
            alternate_screen: info.alternate_screen,
            synchronized_output: info.synchronized_output,
            mouse_shape: info.mouse_shape.into(),
            preedit: info.preedit,
            image_count: info.image_count,
            placement_count: info.placement_count,
        }
    }
}

/// Terminal text and child-reported intelligence remain untrusted data.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    pub session: SessionSnapshot,
    pub visible_text: String,
    pub intelligence: TerminalIntelligence,
    pub output_drained: bool,
    pub revisions: RevisionGuard,
    pub synchronization: SynchronizationState,
}

impl From<automation::Observation> for Snapshot {
    fn from(observation: automation::Observation) -> Self {
        Self {
            session: observation.session.into(),
            visible_text: observation.visible_text,
            intelligence: observation.intelligence,
            output_drained: observation.output_drained,
            revisions: observation.revisions,
            synchronization: SynchronizationState {
                active: observation.synchronization.active,
                epoch: observation.synchronization.epoch,
            },
        }
    }
}
