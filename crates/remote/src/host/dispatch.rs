use super::*;

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn recording_permission(&self, session: SessionId) -> Option<Uuid> {
        self.recording_exports
            .as_ref()
            .and_then(|allowed| allowed.get(&session))
            .copied()
    }

    pub(super) fn recording_allowed(&self, session: SessionId) -> bool {
        self.recording_exports.is_none() || self.recording_permission(session).is_some()
    }

    pub(super) fn artifact_guard(&self, handle: Attachment) -> ArtifactGuard {
        ArtifactGuard {
            handle,
            recording_permission: self.recording_permission(handle.session_id()),
        }
    }
    pub(super) fn drain_controls(&mut self) {
        let controls = std::mem::take(&mut *self.controls.lock().unwrap());
        for control in controls {
            if let Some(attached) = self.connections.remove(&control.connection) {
                let _ = self.attachments.disconnect(&attached.handle);
                if let Some(room) = self.collaboration.get_mut(&attached.handle.session_id()) {
                    room.leave(control.connection);
                }
                self.notify(attached.handle.session_id());
            }
            let _ = control.reply.send(());
        }
    }

    pub(super) fn attached(&self, connection: Uuid) -> Result<Attachment> {
        let attached = self
            .connections
            .get(&connection)
            .ok_or_else(|| invalid("attach a session first"))?;
        self.attachments
            .validate(&attached.handle)
            .map_err(remote)?;
        Ok(attached.handle)
    }

    pub(super) fn writer(&self, connection: Uuid, access: Access) -> Result<SessionId> {
        if !access.write {
            return Err(Error::Denied);
        }
        let attached = self
            .connections
            .get(&connection)
            .ok_or_else(|| invalid("attach a session first"))?;
        if !self.collaboration[&attached.handle.session_id()].can_control(connection) {
            return Err(Error::Denied);
        }
        let writer = attached
            .writer
            .as_ref()
            .ok_or_else(|| invalid("claim input first"))?;
        self.attachments.validate_writer(writer).map_err(remote)
    }

    pub(super) fn request(&mut self, call: Call) {
        self.drain_controls();
        if call.reply.is_closed() {
            return;
        }
        #[cfg(feature = "delivery-store")]
        let Some(call) = self.journal_request(call) else {
            return;
        };
        if !call.reply.is_closed() {
            let mut call = call;
            let result = self.dispatch(&mut call);
            let _ = call.reply.send(result);
        }
    }

    pub(super) fn dispatch(&mut self, call: &mut Call) -> Result<Reply> {
        let connection = call.connection;
        let request = match &mut call.request {
            HostRequest::Images(plan) => {
                plan.validate()?;
                let handle = self.attached(connection)?;
                if handle.session_id() != plan.next.session {
                    return Err(invalid("image request attachment mismatch"));
                }
                let batch = self
                    .attachments
                    .state(handle.session_id())
                    .unwrap()
                    .borrow()
                    .images(plan)?;
                return Ok(Reply::Images(batch));
            }
            HostRequest::RevokeControl(session) => {
                self.attachments.revoke_writer(*session).map_err(remote)?;
                for attached in self
                    .connections
                    .values_mut()
                    .filter(|a| a.handle.session_id() == *session)
                {
                    attached.writer = None;
                }
                if let Some(room) = self.collaboration.get_mut(session) {
                    room.set_writer(None);
                }
                return Ok(Reply::Response(Response::Ok));
            }
            HostRequest::Writer(session) => {
                self.expire_control(*session)?;
                if self.attachments.state(*session).is_none() {
                    return Err(invalid("unknown shared session"));
                }
                let writer = self.connections.iter().find_map(|(connection, attached)| {
                    attached
                        .writer
                        .as_ref()
                        .and_then(|lease| self.attachments.validate_writer(lease).ok())
                        .filter(|id| *id == *session)
                        .map(|_| *connection)
                });
                return Ok(Reply::Writer(writer));
            }
            HostRequest::ValidateArtifact(expected) => {
                if !call.access.history {
                    return Err(Error::Denied);
                }
                if self.attached(connection)? != expected.handle
                    || self.recording_permission(expected.handle.session_id())
                        != expected.recording_permission
                {
                    return Err(invalid("attachment changed during artifact work"));
                }
                return Ok(Reply::Response(Response::Ok));
            }
            HostRequest::Remote(request) => request,
        };
        request.authorize(call.access, None)?;
        match &*request {
            Request::List => {
                return Ok(Reply::Response(Response::Sessions(
                    self.attachments.sessions().collect(),
                )));
            }
            Request::Attach { session } | Request::AttachControlled { session, .. } => {
                // Validate the replacement before revoking the current attachment.
                if self.attachments.state(*session).is_none() {
                    return Err(invalid("unknown session"));
                }
                if self
                    .connections
                    .get(&connection)
                    .is_none_or(|a| a.handle.session_id() != *session)
                    && self.collaboration.get(session).is_some_and(|r| {
                        r.participants.len() >= crate::collaboration::MAX_PARTICIPANTS
                    })
                {
                    return Err(Error::Busy);
                }
                if self
                    .connections
                    .get(&connection)
                    .is_none_or(|attached| attached.handle.session_id() != *session)
                {
                    if let Some(previous) = self.connections.remove(&connection) {
                        self.attachments
                            .disconnect(&previous.handle)
                            .map_err(remote)?;
                        if let Some(room) =
                            self.collaboration.get_mut(&previous.handle.session_id())
                        {
                            room.leave(connection);
                        }
                        self.notify(previous.handle.session_id());
                    }
                    let handle = self.attachments.attach(*session).map_err(remote)?;
                    self.connections.insert(
                        connection,
                        Attached {
                            handle,
                            writer: None,
                            control_expires: None,
                        },
                    );
                    self.collaboration.entry(*session).or_default().join(
                        connection,
                        call.peer,
                        call.access,
                    )?;
                }
                if let Request::AttachControlled { write, expires, .. } = &*request {
                    let attached = self.connections.get_mut(&connection).unwrap();
                    attached.control_expires = match (attached.control_expires, *expires) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    self.collaboration
                        .get_mut(session)
                        .unwrap()
                        .restrict_control(connection, *write);
                    if !self.collaboration[session].can_control(connection) {
                        if let Some(writer) =
                            self.connections.get_mut(&connection).unwrap().writer.take()
                        {
                            self.attachments.release_writer(&writer).map_err(remote)?;
                            self.collaboration
                                .get_mut(session)
                                .unwrap()
                                .set_writer(None);
                        }
                    }
                    self.expire_control(*session)?;
                }
                return Ok(Reply::Response(Response::Attached(*session)));
            }
            Request::Download { .. } | Request::Upload { .. } => {
                return Err(invalid("file request requires the file service"));
            }
            _ => {}
        }
        let handle = self.attached(connection)?;
        let session = handle.session_id();
        self.expire_control(session)?;
        let visible_only = matches!(&*request, Request::View { .. } | Request::ViewWatch { .. });
        let response = match request {
            Request::Claim => {
                if !self.collaboration[&session].can_control(connection) {
                    return Err(Error::Denied);
                }
                let lease =
                    self.attachments
                        .claim_writer(&handle)
                        .map_err(|error| match error {
                            terminal_engine::attachment::AttachmentError::WriterOwned => {
                                Error::WriterOwned
                            }
                            other => remote(other),
                        })?;
                self.connections.get_mut(&connection).unwrap().writer = Some(lease);
                self.collaboration
                    .get_mut(&session)
                    .unwrap()
                    .set_writer(Some(connection));
                Response::Ok
            }
            Request::Release => {
                if let Some(writer) = self.connections.get(&connection).unwrap().writer {
                    self.attachments.release_writer(&writer).map_err(remote)?;
                    self.connections.get_mut(&connection).unwrap().writer = None;
                }
                self.collaboration.get_mut(&session).unwrap().set_writer(
                    self.connections.iter().find_map(|(id, a)| {
                        (a.handle.session_id() == session && a.writer.is_some()).then_some(*id)
                    }),
                );
                Response::Ok
            }
            Request::DetachIdle => {
                if self.connections[&connection].writer.is_some() {
                    Response::Attached(session)
                } else {
                    let attached = self.connections.remove(&connection).unwrap();
                    self.attachments
                        .disconnect(&attached.handle)
                        .map_err(remote)?;
                    self.collaboration
                        .get_mut(&session)
                        .unwrap()
                        .leave(connection);
                    self.notify(session);
                    Response::Ok
                }
            }
            Request::Collaboration => Response::Collaboration(
                self.collaboration[&session].snapshot(session, connection, None)?,
            ),
            Request::CollaborationWatch { since } => {
                if call.expected.is_some_and(|expected| expected != handle) {
                    return Err(invalid("attachment changed during collaboration watch"));
                }
                let room = &self.collaboration[&session];
                let changed = room.changed.subscribe();
                let snapshot = room.snapshot(session, connection, *since)?;
                if since.is_some_and(|cursor| cursor == snapshot.cursor) {
                    return Ok(Reply::Pending(handle, changed));
                }
                Response::Collaboration(snapshot)
            }
            Request::Collaborate(command) => {
                self.collaborate(connection, call.access, session, command)?;
                Response::Collaboration(
                    self.collaboration[&session].snapshot(session, connection, None)?,
                )
            }
            Request::Sync { since } | Request::View { since } => {
                Response::Update(if visible_only {
                    self.visible_sync(session)?
                } else {
                    self.sync(session, *since)?
                })
            }
            Request::Watch { since } | Request::ViewWatch { since } => {
                if call.expected.is_some_and(|expected| expected != handle) {
                    return Err(invalid("attachment changed during watch"));
                }
                let journal = self.attachments.state(session).unwrap().borrow();
                // Subscribe before checking the cursor so an update cannot be lost.
                let changed = journal.changed.subscribe();
                let sequence = if visible_only {
                    journal.sequence | journal::PROJECTED_SEQUENCE
                } else {
                    journal.sequence
                };
                if since.session == session && since.sequence == sequence {
                    return Ok(Reply::Pending(handle, changed));
                }
                drop(journal);
                Response::Update(if visible_only {
                    self.visible_sync(session)?
                } else {
                    self.sync(session, Some(*since))?
                })
            }
            Request::Input { .. }
            | Request::Key { .. }
            | Request::Paste { .. }
            | Request::Mouse { .. }
            | Request::Focus { .. } => {
                self.submit_input(connection, call.peer, call.access, session, request)?
            }
            Request::Receipt { id } => {
                let status = self
                    .ledger
                    .peek(&(call.peer, session, *id))
                    .map(|record| self.input_status(session, record))
                    .transpose()?
                    .unwrap_or(InputStatus::Unknown);
                Response::Input(status)
            }
            Request::Resize { columns, rows } => {
                self.writer(connection, call.access)?;
                let info = self
                    .scheduler
                    .session(session)
                    .expect("attached session exists")
                    .info();
                let (cell_width, cell_height) = (info.cell_width, info.cell_height);
                self.scheduler
                    .with_session(session, |session| {
                        session.resize(*columns, *rows, cell_width, cell_height)
                    })
                    .expect("attached session exists")
                    .1?;
                Response::Ok
            }
            Request::History { after, limit } => {
                Response::History(self.history(session, *after, *limit)?)
            }
            Request::Checkpoint => Response::Checkpoint(self.checkpoint(session)?),
            Request::Semantic => {
                self.scheduler
                    .with_session(session, |source| Response::Semantic {
                        session,
                        intelligence: source.activity_intelligence(),
                        active_command_id: source.active_command().map(|command| command.id.0),
                        commands: source
                            .command_history()
                            .commands()
                            .map(terminal_engine::SemanticCommand::from)
                            .collect(),
                    })
                    .expect("attached session exists")
                    .1
            }
            Request::SemanticWatch { since } => {
                if call.expected.is_some_and(|expected| expected != handle) {
                    return Err(invalid("attachment changed during semantic watch"));
                }
                // Subscribe before reading semantic state, including host-only observations.
                let changed = self
                    .attachments
                    .state(session)
                    .unwrap()
                    .borrow()
                    .semantic_changed
                    .subscribe();
                return self
                    .scheduler
                    .with_session(session, |source| {
                        let current = source.semantic_timeline_bounded(0, 0);
                        if let Some(since) = since {
                            if since.session != session || since.revision > current.next_revision {
                                return Err(invalid(
                                    "semantic cursor does not belong to current session state",
                                ));
                            }
                            if since.revision == current.next_revision
                                && since.enabled == current.enabled
                            {
                                return Ok(Reply::Pending(handle, changed));
                            }
                        }
                        Ok(Reply::Response(Response::SemanticUpdate(semantic::update(
                            source, session, *since,
                        )?)))
                    })
                    .expect("attached session exists")
                    .1;
            }
            Request::Export { kind } => {
                return Ok(Reply::Artifact(
                    self.artifact_guard(handle),
                    self.export(session, *kind)?,
                ));
            }
            Request::Artifact { id, offset } => {
                return Ok(Reply::Artifact(
                    self.artifact_guard(handle),
                    self.artifacts
                        .range(session, *id, *offset, self.recording_allowed(session))?,
                ));
            }
            _ => unreachable!("handled above"),
        };
        Ok(Reply::Response(response))
    }

    pub(super) fn input_status(
        &self,
        session: SessionId,
        record: &InputRecord,
    ) -> Result<InputStatus> {
        let receipt = *record
            .result
            .as_ref()
            .map_err(|error| Error::Engine(error.clone()))?;
        let delivery = self
            .scheduler
            .session(session)
            .filter(|source| source.id() == session)
            .ok_or_else(|| Error::Uncertain("receipt session is no longer live".into()))?
            .input_delivery(receipt)?;
        Ok(InputStatus::Accepted { receipt, delivery })
    }
}
