use super::*;
use crate::{InputModes, MouseInput};

/// Structured input for a transport adapter. Encoding belongs to the authoritative host.
#[derive(Debug)]
pub enum RemoteInteractionIntent {
    Keyboard(KeyInput),
    CommitText(String),
    /// Emitted only after explicit approval of this exact bracketed-paste mode.
    Paste {
        bytes: Vec<u8>,
        bracketed: bool,
    },
    Mouse(MouseInput),
    Focus(bool),
}

/// A local observer effect and the ordered input intents produced by one dispatch.
#[derive(Debug)]
pub struct RemoteInteractionResult {
    pub effect: InteractionEffect,
    pub intents: Vec<RemoteInteractionIntent>,
}

/// Host-supplied remote metadata and controller-local composition state.
///
/// Keep one state per observer input stream. Refresh it before every dispatch.
/// `authority` must identify the currently validated writer grant, not terminal output.
/// Use a new generation after every grant, reconnect, or principal change; use `None`
/// while disconnected or read-only. The transport must validate authority again on delivery.
/// No method sends input to the observer's source session or its native replica.
pub struct RemoteInteractionState {
    pub(super) binding: (SessionId, SessionId),
    identity: SessionId,
    pub(super) modes: InputModes,
    pub(super) columns: u32,
    pub(super) rows: u32,
    pub(super) alive: bool,
    pub(super) authority: Option<u64>,
    pub(super) owner: Option<SessionId>,
    pub(super) preedit: String,
}

impl RemoteInteractionState {
    /// Start read-only. A validated host grant is supplied through `update`.
    pub fn new(view: &View, modes: InputModes, columns: u32, rows: u32) -> Result<Self> {
        Self::validate_size(columns, rows)?;
        Ok(Self {
            binding: (view.id(), view.source_id()),
            identity: SessionId(uuid::Uuid::new_v4()),
            modes,
            columns,
            rows,
            alive: true,
            authority: None,
            owner: None,
            preedit: String::new(),
        })
    }

    /// Replace the current host snapshot. Authority changes revoke composition immediately.
    pub fn update(
        &mut self,
        modes: InputModes,
        columns: u32,
        rows: u32,
        alive: bool,
        authority: Option<u64>,
    ) -> Result<()> {
        Self::validate_size(columns, rows)?;
        let authority = authority.filter(|_| alive);
        if self.authority != authority {
            self.owner = None;
            self.preedit.clear();
        }
        self.modes = modes;
        self.columns = columns;
        self.rows = rows;
        self.alive = alive;
        self.authority = authority;
        Ok(())
    }

    /// Local IME text for a frontend overlay; never stored in the terminal replica.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    fn validate_size(columns: u32, rows: u32) -> Result<()> {
        if columns == 0 || rows == 0 || columns > u16::MAX.into() || rows > u16::MAX.into() {
            return Err(Error::invalid(
                "remote interaction grid must fit nonzero u16 dimensions",
            ));
        }
        Ok(())
    }
}

impl InteractionController {
    /// Apply the same local interaction and paste-review policy without writing a replica.
    /// Refresh `state` from the current validated host snapshot before every call.
    /// Deliver returned intents in order through a transport that rechecks writer authority.
    pub fn handle_remote(
        &mut self,
        view: &mut View,
        state: &mut RemoteInteractionState,
        event: InteractionEvent,
        now: Instant,
    ) -> Result<RemoteInteractionResult> {
        let identity = state
            .authority
            .map(|generation| (state.identity, generation));
        let mut intents = Vec::new();
        let mut target = InteractionTarget::Remote {
            view,
            state,
            intents: &mut intents,
        };
        self.check(&mut target)?;
        if self.remote_identity != identity {
            self.remote_identity = None;
            self.lose_focus(&mut target)?;
            self.remote_identity = identity;
        }
        let owned = identity.is_some();
        if owned {
            if !target.is_interaction_owner(self.token_namespace) {
                self.lose_focus(&mut target)?;
            }
            target.claim_interaction(self.token_namespace)?;
            self.writer_active = true;
        }
        let previous = self.ownership;
        self.ownership = if owned {
            InputOwnership::Owned
        } else {
            InputOwnership::ReadOnly
        };
        let result = self.handle(target, event, now);
        self.ownership = previous;
        let effect = result?;
        Ok(RemoteInteractionResult { effect, intents })
    }
}
