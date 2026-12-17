use super::*;
use crate::collaboration::Command;

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn expire_control(&mut self, session: SessionId) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        while let Some(connection) = self.connections.iter().find_map(|(id, attached)| {
            (attached.handle.session_id() == session
                && attached
                    .control_expires
                    .is_some_and(|expires| expires <= now))
            .then_some(*id)
        }) {
            let attached = self.connections.get_mut(&connection).unwrap();
            if let Some(writer) = attached.writer.take() {
                self.attachments.release_writer(&writer).map_err(remote)?;
                self.collaboration
                    .get_mut(&session)
                    .unwrap()
                    .set_writer(None);
            }
            attached.control_expires = None;
            self.collaboration
                .get_mut(&session)
                .unwrap()
                .restrict_control(connection, false);
        }
        Ok(())
    }

    pub(super) fn collaborate(
        &mut self,
        actor: Uuid,
        access: Access,
        session: SessionId,
        command: &Command,
    ) -> Result<()> {
        match command {
            Command::DecideControl { request, approve } => {
                self.writer(actor, access)?;
                let target = self.collaboration[&session]
                    .requests
                    .get(request)
                    .ok_or_else(|| invalid("unknown control request"))?
                    .participant;
                if *approve {
                    self.handoff(actor, access, session, target)?;
                }
                self.collaboration
                    .get_mut(&session)
                    .unwrap()
                    .decided(*request, *approve);
            }
            Command::Handoff { participant } => {
                self.handoff(actor, access, session, *participant)?;
                let pending = self.collaboration[&session]
                    .requests
                    .values()
                    .find(|r| r.participant == *participant)
                    .map(|r| r.id);
                if let Some(request) = pending {
                    self.collaboration
                        .get_mut(&session)
                        .unwrap()
                        .decided(request, true);
                }
            }
            _ => {
                let info = self
                    .scheduler
                    .session(session)
                    .expect("attached session exists")
                    .info();
                self.collaboration.get_mut(&session).unwrap().command(
                    actor,
                    command,
                    info.columns,
                    info.rows,
                )?;
            }
        }
        Ok(())
    }

    fn handoff(
        &mut self,
        actor: Uuid,
        access: Access,
        session: SessionId,
        target: Uuid,
    ) -> Result<()> {
        self.writer(actor, access)?;
        self.collaboration[&session].target(actor, target)?;
        let target_handle = self.attached(target)?;
        if target_handle.session_id() != session {
            return Err(Error::Denied);
        }
        if actor == target {
            return Ok(());
        }
        // Both handles and the target's immutable grant were validated before revocation.
        // This owner turn cannot interleave with another claim or disconnect.
        let previous = self.connections[&actor].writer.unwrap();
        self.attachments.release_writer(&previous).map_err(remote)?;
        self.connections.get_mut(&actor).unwrap().writer = None;
        let lease = self
            .attachments
            .claim_writer(&target_handle)
            .map_err(remote)?;
        self.connections.get_mut(&target).unwrap().writer = Some(lease);
        self.collaboration
            .get_mut(&session)
            .unwrap()
            .set_writer(Some(target));
        Ok(())
    }
}
