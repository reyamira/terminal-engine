use super::{Document, Options};
use crate::{Result, SemanticCapture, Session};
use std::cell::Ref;

impl Document {
    /// Build history by replaying every retained recording event in stream order.
    /// Input events remain metadata and never reach a process. Native recording
    /// snapshots must come from a trusted source, as with ordinary playback.
    /// Recorded output cannot use image file, temporary-file or shared-memory host access.
    pub fn from_recording(
        recording: &crate::recording::Recording,
        mut session_options: crate::SessionOptions,
        options: Options,
    ) -> Result<Self> {
        recording.validate()?;
        session_options.restrict_replay_host_resources();
        let checkpoint = &recording.checkpoints()[0];
        let mut session = match checkpoint.continuation() {
            Some(continuation) => Session::restore_with_continuation(
                checkpoint.snapshot(),
                continuation,
                session_options,
            )?,
            None => Session::restore(checkpoint.snapshot(), session_options)?,
        };
        session.start_document(options)?;
        session
            .document_effects()
            .borrow_mut()
            .document
            .as_mut()
            .unwrap()
            .gaps
            .initial_state_unknown = checkpoint
            .continuation()
            .is_none_or(|continuation| !continuation.has_command_state());
        let mut exit_code = None;
        for event in &recording.events()[checkpoint.event_index()..] {
            crate::recording::apply_event(&mut session, &event.kind, &mut exit_code)?;
        }
        Ok(session.stop_document().unwrap())
    }
}

impl Session {
    /// Begin future command capture without backfilling prior command output.
    /// Opt-in screen snapshots include existing grid contents and scrollback.
    /// Output can contain echoed secrets even though host input is not collected.
    pub fn start_document(&mut self, options: Options) -> Result<()> {
        let mut effects = self.document_effects().borrow_mut();
        if effects.document.is_some() {
            return Err("session already has a document; call stop_document first".into());
        }
        if effects.semantic_capture == SemanticCapture::Disabled {
            return Err("document capture requires shell semantic capture".into());
        }
        let initial_command = effects
            .intelligence
            .commands()
            .filter(|command| command.is_active())
            .map(|command| command.id.0)
            .max();
        effects.document = Some(Document::new(options, initial_command)?);
        Ok(())
    }

    /// Capture future command results to a private, host-owned archive as well
    /// as this session's document. A capture pause also pauses durable storage.
    /// Clearing the live document does not erase previously archived commands.
    #[cfg(feature = "history-store")]
    pub fn start_archived_document(
        &mut self,
        options: Options,
        archive: &super::Archive,
    ) -> Result<()> {
        archive.status()?;
        let id = self.id();
        self.start_document(options)?;
        let mut effects = self.document_effects().borrow_mut();
        effects.document.as_mut().unwrap().archive = Some((id, archive.clone()));
        Ok(())
    }

    /// Borrow without copying text or screen snapshots.
    pub fn document(&self) -> Option<Ref<'_, Document>> {
        Ref::filter_map(self.document_effects().borrow(), |effects| {
            effects.document.as_ref()
        })
        .ok()
    }

    /// A host-only privacy control. Terminal output cannot enable capture.
    /// A pause disables later snapshots in this document. Resumed output requires
    /// fresh plain UTF-8 text; cursor edits cannot expose retained private cells.
    /// This changes future capture only; take and clear the document to remove old data.
    pub fn set_document_capture(&mut self, capture: bool) {
        let mut effects = self.document_effects().borrow_mut();
        let active = effects
            .intelligence
            .commands()
            .filter(|command| command.is_active())
            .map(|command| command.id.0)
            .max();
        if let Some(document) = &mut effects.document {
            // A later snapshot would also retain withheld cells and scrollback.
            // Do not resume snapshots in this document after a privacy pause.
            if !capture {
                document.screens_private = true;
            }
            if (!capture || !document.capture)
                && let Some(id) = active
            {
                document.private_through =
                    Some(document.private_through.map_or(id, |old| old.max(id)));
            }
            document.capture = capture;
            document.notify();
        }
        if !capture {
            effects.output_marks.clear_document_output();
        }
    }

    /// Stop capture and transfer its immutable history without changing the grid.
    pub fn stop_document(&mut self) -> Option<Document> {
        let mut effects = self.document_effects().borrow_mut();
        effects.output_marks.clear_document_output();
        effects.document.take()
    }
}
