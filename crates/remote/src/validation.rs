use crate::{Change, Cursor, Error, InputStatus, Request, Response, Result, SessionId, artifact};

pub(crate) fn unexpected() -> Error {
    Error::Invalid("unexpected terminal response".into())
}

pub(crate) fn invalid_response(safe: bool, error: Error) -> Error {
    if safe {
        error
    } else {
        Error::Uncertain(error.to_string())
    }
}

pub(crate) enum Expected {
    Sessions,
    Attached(SessionId),
    Ok,
    DetachIdle,
    Update(Option<Cursor>),
    Input(Option<u64>),
    Key,
    History,
    Checkpoint,
    Semantic,
    SemanticUpdate(Option<crate::SemanticCursor>),
    Collaboration(Option<crate::collaboration::Cursor>),
    Export(artifact::Kind),
    Artifact(artifact::Id, u64),
    Chunk(u64),
    Uploaded(u64),
}

impl Expected {
    pub(crate) fn validate_call(
        self,
        session: Option<SessionId>,
        response: Response,
        safe: bool,
    ) -> Result<Response> {
        let failure = matches!(
            response,
            Response::Failure(_)
                | Response::Uncertain(_)
                | Response::EngineFailure(_)
                | Response::RemoteFailure(_)
        );
        self.validate(session, response).map_err(|error| {
            if failure {
                error
            } else {
                invalid_response(safe, error)
            }
        })
    }

    pub(crate) fn new(session: Option<SessionId>, request: &Request) -> Result<Self> {
        let expected = match request {
            Request::List => Self::Sessions,
            Request::Attach { session: attached }
            | Request::AttachControlled {
                session: attached, ..
            } => {
                if session.is_some_and(|session| session != *attached) {
                    return Err(Error::Invalid(
                        "attachment does not match selected session".into(),
                    ));
                }
                Self::Attached(*attached)
            }
            Request::Claim | Request::Release | Request::Resize { .. } => Self::Ok,
            Request::DetachIdle => Self::DetachIdle,
            Request::Sync { since } | Request::View { since } => Self::Update(*since),
            Request::Watch { since } | Request::ViewWatch { since } => Self::Update(Some(*since)),
            Request::Input { bytes, .. } => Self::Input(Some(bytes.len() as u64)),
            Request::Key { .. }
            | Request::Paste { .. }
            | Request::Mouse { .. }
            | Request::Focus { .. } => Self::Key,
            Request::Receipt { .. } => Self::Input(None),
            Request::History { .. } => Self::History,
            Request::Checkpoint => Self::Checkpoint,
            Request::Semantic => Self::Semantic,
            Request::SemanticWatch { since } => Self::SemanticUpdate(*since),
            Request::Collaboration | Request::Collaborate(_) => Self::Collaboration(None),
            Request::CollaborationWatch { since } => Self::Collaboration(*since),
            Request::Export { kind } => Self::Export(*kind),
            Request::Artifact { id, offset } => Self::Artifact(*id, *offset),
            Request::Download { offset, .. } => Self::Chunk(*offset),
            Request::Upload { offset, bytes, .. } => Self::Uploaded(
                offset
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| Error::Invalid("upload offset overflow".into()))?,
            ),
        };
        if let Self::Update(Some(since)) = &expected
            && session.is_some_and(|session| session != since.session)
        {
            return Err(Error::Invalid("cursor belongs to another session".into()));
        }
        if let Self::SemanticUpdate(Some(since)) = &expected
            && session.is_some_and(|session| session != since.session)
        {
            return Err(Error::Invalid(
                "semantic cursor belongs to another session".into(),
            ));
        }
        if let Self::Collaboration(Some(since)) = &expected
            && session.is_some_and(|session| session != since.session)
        {
            return Err(Error::Invalid(
                "collaboration cursor belongs to another session".into(),
            ));
        }
        Ok(expected)
    }

    pub(crate) fn validate(
        self,
        session: Option<SessionId>,
        response: Response,
    ) -> Result<Response> {
        match response {
            Response::Failure(message) => return Err(Error::Remote(message)),
            Response::Uncertain(message) => return Err(Error::Uncertain(message)),
            Response::EngineFailure(failure) => return Err(failure.into_error()),
            Response::RemoteFailure(failure) => return Err(failure.into_error()),
            _ => {}
        }
        let valid = match (&self, &response) {
            (Self::Sessions, Response::Sessions(_))
            | (Self::Ok, Response::Ok)
            | (Self::History, Response::History(_))
            | (Self::Checkpoint, Response::Checkpoint(_)) => true,
            (Self::Attached(expected), Response::Attached(actual)) => expected == actual,
            (Self::DetachIdle, Response::Ok) => true,
            (Self::DetachIdle, Response::Attached(actual)) => session == Some(*actual),
            (Self::Collaboration(since), Response::Collaboration(snapshot)) => {
                session == Some(snapshot.cursor.session)
                    && snapshot.participants.len() <= crate::collaboration::MAX_PARTICIPANTS
                    && snapshot.annotations.len() <= crate::collaboration::MAX_ANNOTATIONS
                    && snapshot.events.len() <= crate::collaboration::MAX_EVENTS
                    && snapshot.participants.iter().any(|p| p.id == snapshot.you)
                    && snapshot.writer.is_none_or(|id| {
                        snapshot
                            .participants
                            .iter()
                            .any(|p| p.id == id && p.can_control)
                    })
                    && since.is_none_or(|c| {
                        snapshot.cursor.incarnation == c.incarnation
                            && snapshot.cursor.revision > c.revision
                    })
                    && snapshot.events.iter().all(|event| {
                        event.revision <= snapshot.cursor.revision
                            && since.is_some_and(|c| event.revision > c.revision)
                    })
            }
            (
                Self::Semantic,
                Response::Semantic {
                    session: actual, ..
                },
            ) => session.is_some_and(|expected| expected == *actual),
            (Self::SemanticUpdate(since), Response::SemanticUpdate(update)) => {
                let timeline = &update.timeline;
                let after = since.map_or(update.cursor.revision, |cursor| cursor.revision);
                let mut previous = after;
                session == Some(update.cursor.session)
                    && update.cursor.revision == timeline.next_revision
                    && update.cursor.enabled == timeline.enabled
                    && timeline.entries.len() <= crate::MAX_SEMANTIC_ENTRIES
                    && update.cursor.revision >= after
                    && since.is_none_or(|since| {
                        update.cursor.revision > since.revision
                            || update.cursor.enabled != since.enabled
                    })
                    && (timeline.enabled || timeline.entries.is_empty())
                    && timeline.oldest_revision <= timeline.next_revision.saturating_add(1)
                    && (since.is_some() && !timeline.gap || update.snapshot.is_some())
                    && timeline.entries.iter().all(|entry| {
                        let valid = entry.revision > previous
                            && entry.revision <= timeline.next_revision
                            && entry.revision >= timeline.oldest_revision;
                        previous = entry.revision;
                        valid
                    })
            }
            (Self::Update(since), Response::Update(update)) => {
                if session.is_some_and(|session| session != update.cursor.session) {
                    return Err(Error::Invalid("update belongs to another session".into()));
                }
                match &update.change {
                    // A full checkpoint can switch between visible-only and full cursors.
                    // Replica::apply also checks the checkpoint's embedded session identity.
                    Change::Full(_) => true,
                    Change::Delta(events) => since.is_some_and(|since| {
                        since.session == update.cursor.session
                            && since.sequence.checked_add(events.len() as u64)
                                == Some(update.cursor.sequence)
                    }),
                }
            }
            (Self::Input(length), Response::Input(status)) => match status {
                InputStatus::Unknown => length.is_none(),
                InputStatus::Accepted { receipt, delivery } => {
                    let accepted = receipt.end.checked_sub(receipt.start);
                    session.is_none_or(|session| session == receipt.session_id)
                        && accepted.is_some_and(|accepted| {
                            length.is_none_or(|length| accepted == length)
                                && delivery.accepted_bytes == accepted
                                && valid_delivery(delivery)
                        })
                }
            },
            (Self::Key, Response::Input(InputStatus::Accepted { receipt, delivery })) => {
                let accepted = receipt.end.checked_sub(receipt.start);
                session.is_none_or(|session| session == receipt.session_id)
                    && accepted.is_some_and(|accepted| {
                        delivery.accepted_bytes == accepted && valid_delivery(delivery)
                    })
            }
            (Self::Export(kind), Response::Export(manifest)) => {
                manifest.validate()?;
                manifest.kind == *kind && session.is_none_or(|session| session == manifest.session)
            }
            (Self::Artifact(id, offset), Response::Artifact(range)) => {
                range.id == *id && range.offset == *offset && range.bytes.len() <= crate::CHUNK
            }
            (Self::Chunk(expected), Response::Chunk { offset, bytes, eof }) => {
                expected == offset
                    && bytes.len() <= crate::CHUNK
                    && (!bytes.is_empty() || *eof)
                    && offset.checked_add(bytes.len() as u64).is_some()
            }
            (Self::Uploaded(expected), Response::Uploaded { offset }) => expected == offset,
            _ => false,
        };
        if !valid {
            return Err(unexpected());
        }
        Ok(response)
    }
}

fn valid_delivery(delivery: &terminal_engine::InputDelivery) -> bool {
    use terminal_engine::InputDeliveryState;
    delivery.accepted_bytes <= crate::MAX_INPUT as u64
        && delivery.delivered_bytes <= delivery.accepted_bytes
        && match delivery.state {
            InputDeliveryState::Delivered => delivery.delivered_bytes == delivery.accepted_bytes,
            InputDeliveryState::Pending | InputDeliveryState::Closed => {
                delivery.delivered_bytes < delivery.accepted_bytes
            }
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_engine::{InputDelivery, InputDeliveryState, InputReceipt};

    #[test]
    fn receipts_require_consistent_delivery_evidence() {
        let session = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        for state in [
            InputDeliveryState::Pending,
            InputDeliveryState::Delivered,
            InputDeliveryState::Closed,
        ] {
            for delivered_bytes in [0, 2, 4, 5] {
                let response = Response::Input(InputStatus::Accepted {
                    receipt: InputReceipt {
                        session_id: session,
                        start: 10,
                        end: 14,
                    },
                    delivery: InputDelivery {
                        accepted_bytes: 4,
                        delivered_bytes,
                        state,
                    },
                });
                let valid = match state {
                    InputDeliveryState::Delivered => delivered_bytes == 4,
                    _ => delivered_bytes < 4,
                };
                assert_eq!(
                    Expected::Input(Some(4))
                        .validate(Some(session), response.clone())
                        .is_ok(),
                    valid,
                );
                assert_eq!(
                    Expected::Key.validate(Some(session), response).is_ok(),
                    valid,
                );
            }
        }
        assert!(
            Expected::Input(Some(4))
                .validate(Some(session), Response::Input(InputStatus::Unknown))
                .is_err()
        );
        assert!(
            Expected::Input(None)
                .validate(Some(session), Response::Input(InputStatus::Unknown))
                .is_ok()
        );
    }

    #[test]
    fn semantic_snapshot_cannot_cross_session_attachments() {
        let session = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let other = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let response = Response::Semantic {
            session,
            intelligence: terminal_engine::TerminalIntelligence::default(),
            active_command_id: None,
            commands: Vec::new(),
        };
        assert!(
            Expected::Semantic
                .validate(Some(session), response.clone())
                .is_ok()
        );
        assert!(
            Expected::Semantic
                .validate(Some(other), response.clone())
                .is_err()
        );
        assert!(Expected::Semantic.validate(None, response).is_err());
    }

    #[test]
    fn semantic_subscription_rejects_cross_session_gaps_and_stale_pages() {
        let session = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let other = serde_json::from_value(serde_json::json!(crate::Uuid::new_v4())).unwrap();
        let initial = crate::SemanticUpdate {
            cursor: crate::SemanticCursor {
                session,
                revision: 0,
                enabled: false,
            },
            timeline: terminal_engine::Intelligence::default().semantic_timeline(0),
            snapshot: Some(crate::SemanticSnapshot {
                intelligence: Default::default(),
                active_command_id: None,
                commands: Vec::new(),
            }),
        };
        assert!(
            Expected::SemanticUpdate(None)
                .validate(Some(session), Response::SemanticUpdate(initial.clone()))
                .is_ok()
        );
        assert!(
            Expected::SemanticUpdate(None)
                .validate(Some(other), Response::SemanticUpdate(initial.clone()))
                .is_err()
        );
        assert!(
            Expected::SemanticUpdate(Some(initial.cursor))
                .validate(Some(session), Response::SemanticUpdate(initial.clone()))
                .is_err()
        );
        let mut gap = initial.clone();
        gap.timeline.gap = true;
        gap.timeline.next_revision = 1;
        gap.cursor.revision = 1;
        gap.snapshot = None;
        assert!(
            Expected::SemanticUpdate(Some(initial.cursor))
                .validate(Some(session), Response::SemanticUpdate(gap.clone()))
                .is_err()
        );
        gap.snapshot = initial.snapshot;
        assert!(
            Expected::SemanticUpdate(Some(initial.cursor))
                .validate(Some(session), Response::SemanticUpdate(gap))
                .is_ok()
        );
        assert!(
            Expected::new(
                Some(other),
                &Request::SemanticWatch {
                    since: Some(initial.cursor)
                }
            )
            .is_err()
        );
    }
}
