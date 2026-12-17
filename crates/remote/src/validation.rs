use crate::{Change, Cursor, Error, InputStatus, Request, Response, Result, SessionId, artifact};

pub(crate) fn unexpected() -> Error {
    Error::Invalid("unexpected terminal response".into())
}

pub(crate) enum Expected {
    Sessions,
    Attached(SessionId),
    Ok,
    Update(Option<Cursor>),
    Input(Option<u64>),
    Key,
    History,
    Checkpoint,
    Export(artifact::Kind),
    Artifact(artifact::Id, u64),
    Chunk(u64),
    Uploaded(u64),
}

impl Expected {
    pub(crate) fn new(session: Option<SessionId>, request: &Request) -> Result<Self> {
        let expected = match request {
            Request::List => Self::Sessions,
            Request::Attach { session: attached } => {
                if session.is_some_and(|session| session != *attached) {
                    return Err(Error::Invalid(
                        "attachment does not match selected session".into(),
                    ));
                }
                Self::Attached(*attached)
            }
            Request::Claim | Request::Release | Request::Resize { .. } => Self::Ok,
            Request::Sync { since } | Request::View { since } => Self::Update(*since),
            Request::Watch { since } | Request::ViewWatch { since } => Self::Update(Some(*since)),
            Request::Input { bytes, .. } => Self::Input(Some(bytes.len() as u64)),
            Request::Key { .. } => Self::Key,
            Request::Receipt { .. } => Self::Input(None),
            Request::History { .. } => Self::History,
            Request::Checkpoint => Self::Checkpoint,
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
            _ => {}
        }
        let valid = match (&self, &response) {
            (Self::Sessions, Response::Sessions(_))
            | (Self::Ok, Response::Ok)
            | (Self::History, Response::History(_))
            | (Self::Checkpoint, Response::Checkpoint(_)) => true,
            (Self::Attached(expected), Response::Attached(actual)) => expected == actual,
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
                InputStatus::Unknown => true,
                InputStatus::Accepted { receipt, delivery } => {
                    let accepted = receipt.end.checked_sub(receipt.start);
                    session.is_none_or(|session| session == receipt.session_id)
                        && accepted.is_some_and(|accepted| {
                            length.is_none_or(|length| accepted == length)
                                && delivery.accepted_bytes == accepted
                                && delivery.delivered_bytes <= accepted
                        })
                }
            },
            (Self::Key, Response::Input(InputStatus::Accepted { receipt, delivery })) => {
                let accepted = receipt.end.checked_sub(receipt.start);
                session.is_none_or(|session| session == receipt.session_id)
                    && accepted.is_some_and(|accepted| {
                        accepted <= crate::MAX_INPUT as u64
                            && delivery.accepted_bytes == accepted
                            && delivery.delivered_bytes <= accepted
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
