use super::*;

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn sync(&mut self, session: SessionId, since: Option<Cursor>) -> Result<Update> {
        let journal = self.attachments.state(session).unwrap().clone();
        let (cursor, deltas, exit_code, exited, drained) = {
            let journal = journal.borrow();
            (
                Cursor {
                    session,
                    sequence: journal.sequence,
                },
                journal.deltas(session, since),
                journal.exit_code,
                journal.exited,
                journal.drained,
            )
        };
        let change = match deltas {
            Some(deltas) => Change::Delta(deltas),
            None => Change::Full(self.checkpoint(session)?),
        };
        Ok(Update {
            cursor,
            change,
            exit_code,
            exited,
            drained,
        })
    }

    pub(super) fn checkpoint(&mut self, session: SessionId) -> Result<Vec<u8>> {
        let bytes = self
            .scheduler
            .with_session(session, |session| {
                let timestamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                let metadata = persistence::Metadata::capture(session, timestamp);
                let mut options = persistence::Options::default();
                options.max_incremental_depth = 0;
                options.limits.max_envelope_bytes = MAX_CHECKPOINT;
                persistence::Checkpoint::capture(session, metadata, None, &options)
                    .map(|checkpoint| checkpoint.into_bytes())
                    .map_err(remote)
            })
            .expect("attached session exists")
            .1?;
        #[cfg(feature = "delivery-store")]
        if self.delivery.is_some() {
            let mut journal = self.attachments.state(session).unwrap().borrow_mut();
            journal.checkpoint = Some(crate::delivery::CheckpointRef {
                cursor: Cursor {
                    session,
                    sequence: journal.sequence,
                },
                id: crate::artifact::Id(*blake3::hash(&bytes).as_bytes()),
            });
            drop(journal);
            self.queue_delivery_recovery(session)?;
            self.persist_deliveries();
        }
        Ok(bytes)
    }

    pub(super) fn history(
        &self,
        session: SessionId,
        after: Option<u64>,
        limit: u32,
    ) -> Result<History> {
        if limit == 0 || limit > MAX_HISTORY_ENTRIES {
            return Err(invalid("history limit must be 1..=256"));
        }
        let session = self.scheduler.session(session).unwrap();
        let document = session
            .document()
            .ok_or_else(|| invalid("history capture is disabled"))?;
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for command in document
            .commands()
            .filter(|command| after.is_none_or(|after| command.reference.sequence > after))
        {
            // Reserve JSON's worst-case six-byte escaping plus entry metadata.
            let weight = command
                .output
                .text()
                .map_or(0, str::len)
                .saturating_mul(6)
                .saturating_add(256);
            if entries.len() == limit as usize || bytes + weight > MAX_HISTORY_BYTES {
                if entries.is_empty() {
                    return Err(invalid("history entry exceeds page byte limit"));
                }
                more = true;
                break;
            }
            bytes += weight;
            entries.push(HistoryEntry {
                sequence: command.reference.sequence,
                exit_code: command.exit_code,
                output: command.output.clone(),
            });
        }
        Ok(History {
            entries,
            evicted: document.gaps().evicted_commands,
            more,
        })
    }
}

impl<S: HostedSessions> HostOwner<S> {
    pub(super) fn publish_changes(&mut self) {
        self.drain_controls();
        let removed: Vec<_> = self
            .attachments
            .sessions()
            .filter(|id| {
                self.scheduler
                    .session(*id)
                    .is_none_or(|source| source.id() != *id)
            })
            .collect();
        for id in removed {
            self.unshare(id);
        }
        for session in self.attachments.sessions() {
            let semantic = self
                .scheduler
                .session(session)
                .unwrap()
                .semantic_timeline_bounded(0, 0);
            let semantic_state = (semantic.next_revision, semantic.enabled);
            let mut journal = self.attachments.state(session).unwrap().borrow_mut();
            let semantic_changed = journal.semantic_state != semantic_state;
            journal.semantic_state = semantic_state;
            if semantic_changed {
                journal.semantic_changed.send_replace(());
            }
            if std::mem::take(&mut journal.dirty) {
                journal.changed.send_replace(());
            }
        }
        #[cfg(feature = "delivery-store")]
        {
            self.drain_delivery();
            self.persist_deliveries();
        }
    }
}
