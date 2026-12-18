//! Permission and scheduling rules shared by every request transport.
use crate::{Access, Error, Request, Result, SessionId};

impl Request {
    pub(crate) fn authorize(&self, access: Access, scope: Option<SessionId>) -> Result<()> {
        let allowed = match self {
            Self::Claim
            | Self::Input { .. }
            | Self::Key { .. }
            | Self::Paste { .. }
            | Self::Mouse { .. }
            | Self::Focus { .. }
            | Self::Receipt { .. }
            | Self::Collaborate(
                crate::collaboration::Command::RequestControl
                | crate::collaboration::Command::DecideControl { .. }
                | crate::collaboration::Command::Handoff { .. },
            )
            | Self::Resize { .. } => access.write,
            Self::History { .. }
            | Self::Checkpoint
            | Self::Semantic
            | Self::SemanticWatch { .. }
            | Self::Export { .. }
            | Self::Artifact { .. } => access.history,
            Self::Upload { .. } | Self::Download { .. } => scope.is_none() && access.files,
            Self::Attach { session } | Self::AttachControlled { session, .. } => {
                scope.is_none_or(|scope| scope == *session)
            }
            Self::List
            | Self::Release
            | Self::DetachIdle
            | Self::Sync { .. }
            | Self::Watch { .. }
            | Self::View { .. }
            | Self::Collaboration
            | Self::CollaborationWatch { .. }
            | Self::Collaborate(_)
            | Self::ViewWatch { .. } => true,
        };
        if allowed { Ok(()) } else { Err(Error::Denied) }
    }

    pub(crate) fn is_subscription(&self) -> bool {
        matches!(
            self,
            Self::Watch { .. }
                | Self::ViewWatch { .. }
                | Self::SemanticWatch { .. }
                | Self::CollaborationWatch { .. }
        )
    }

    pub(crate) fn is_file(&self) -> bool {
        matches!(self, Self::Upload { .. } | Self::Download { .. })
    }

    pub(crate) fn is_independent(&self) -> bool {
        self.is_subscription() || self.is_file()
    }

    pub(crate) fn is_safe_read(&self) -> bool {
        matches!(
            self,
            Self::List
                | Self::Sync { .. }
                | Self::Watch { .. }
                | Self::View { .. }
                | Self::ViewWatch { .. }
                | Self::Receipt { .. }
                | Self::History { .. }
                | Self::Semantic
                | Self::SemanticWatch { .. }
                | Self::Collaboration
                | Self::CollaborationWatch { .. }
                | Self::Checkpoint
                | Self::Download { .. }
                | Self::Artifact { .. }
        )
    }

    pub(crate) fn project_live(self, visible_only: bool) -> Self {
        match self {
            Self::Sync { since } if visible_only => Self::View { since },
            Self::Watch { since } if visible_only => Self::ViewWatch { since },
            other => other,
        }
    }
}
