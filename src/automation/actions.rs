use super::Error;
use crate::{Scheduler, Session, SessionId};
use serde::{Deserialize, Serialize};

/// Omitted domains are unconstrained. Revisions are equality tokens, not ordering claims.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RevisionGuard {
    pub frame: Option<u64>,
    pub output: Option<u64>,
    pub signal: Option<u64>,
}

impl RevisionGuard {
    pub fn capture(session: &Session) -> Self {
        let (output, signal) = session.activity_revisions();
        Self {
            frame: Some(session.revision()),
            output: Some(output),
            signal: Some(signal),
        }
    }

    pub(super) fn matches(self, actual: Self) -> bool {
        self.frame.is_none_or(|value| actual.frame == Some(value))
            && self.output.is_none_or(|value| actual.output == Some(value))
            && self.signal.is_none_or(|value| actual.signal == Some(value))
    }
}

/// Check and execute on the scheduler owner thread, without an intervening service turn.
/// A rejected guard never calls `action`. An action error may have delivered a prefix.
/// The caller must not retry input after an uncertain delivery failure.
/// Received but unapplied output rejects the action with `PendingOutput`,
/// even when every supplied revision still matches.
pub fn conditional_action<T>(
    scheduler: &mut Scheduler,
    id: SessionId,
    expected: RevisionGuard,
    action: impl FnOnce(&mut Session) -> crate::Result<T>,
) -> Result<T, Error> {
    let (_, result) = scheduler
        .with_session(id, |session| {
            let actual = RevisionGuard::capture(session);
            if !expected.matches(actual) {
                return Err(Error::StaleRevision { expected, actual });
            }
            if !session.automation_input_ready().map_err(Error::Session)? {
                return Err(Error::PendingOutput);
            }
            action(session).map_err(Error::Session)
        })
        .ok_or(Error::MissingSession(id))?;
    result
}

#[cfg(test)]
mod tests {
    use super::RevisionGuard;

    #[test]
    fn guard_deserialization_rejects_unknown_revision_domains() {
        let guard: RevisionGuard = serde_json::from_str(r#"{"frame":7,"signal":9}"#).unwrap();
        assert_eq!(
            guard,
            RevisionGuard {
                frame: Some(7),
                output: None,
                signal: Some(9),
            }
        );
        assert!(serde_json::from_str::<RevisionGuard>(r#"{"frame_revision":7}"#).is_err());
        assert_eq!(
            serde_json::from_str::<RevisionGuard>("{}").unwrap(),
            RevisionGuard::default()
        );
    }
}
