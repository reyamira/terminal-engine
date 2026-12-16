use super::Error;
use crate::{Scheduler, Session, SessionId};
use serde::{Deserialize, Serialize};

/// Omitted domains are unconstrained. Revisions are equality tokens, not ordering claims.
///
/// Capture a guard from the session that supplied the observation. Check it with
/// [`conditional_action`] on the same owner thread before submitting input.
/// A guard detects changed observations; it does not grant permission to act.
///
/// ```
/// # #[cfg(feature = "automation")] {
/// use terminal_engine::{Scheduler, Session, SessionOptions};
/// use terminal_engine::automation::{conditional_action, Error, RevisionGuard};
///
/// let mut scheduler = Scheduler::default();
/// let id = scheduler.insert(Session::replay(SessionOptions::default())?)?;
/// let guard = RevisionGuard::capture(scheduler.session(id).unwrap());
/// scheduler.with_session(id, |session| session.feed(b"new output")).unwrap().1?;
/// let mut called = false;
/// let result = conditional_action(&mut scheduler, id, guard, |_session| {
///     called = true;
///     Ok(())
/// });
/// assert!(matches!(result, Err(Error::StaleRevision { .. })));
/// assert!(!called);
/// # }
/// # Ok::<(), terminal_engine::Error>(())
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RevisionGuard {
    pub frame: Option<u64>,
    pub output: Option<u64>,
    pub signal: Option<u64>,
}

impl RevisionGuard {
    /// Capture all three revision domains from the current applied session state.
    /// Received output can still be pending; [`conditional_action`] checks that boundary separately.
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
///
/// ```no_run
/// use terminal_engine::{InputReceipt, Scheduler, SessionId};
/// use terminal_engine::automation::{conditional_action, Error, RevisionGuard};
///
/// fn submit_reviewed_input(
///     scheduler: &mut Scheduler,
///     id: SessionId,
///     reviewed: RevisionGuard,
///     bytes: &[u8],
/// ) -> Result<Option<InputReceipt>, Error> {
///     // The host must authorize the action separately.
///     conditional_action(scheduler, id, reviewed, |session| session.send_tracked(bytes))
/// }
/// ```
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
