use super::{Document, Options};
use crate::{Result, SemanticCapture, Session};
use std::cell::Ref;

impl Document {
    /// Build history by replaying every retained recording event in stream order.
    /// Input events remain metadata and never reach a process. Native recording
    /// snapshots must come from a trusted source, as with ordinary playback.
    pub fn from_recording(
        recording: &crate::recording::Recording,
        session_options: crate::SessionOptions,
        options: Options,
    ) -> Result<Self> {
        recording.validate()?;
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
        for event in &recording.events()[checkpoint.event_index()..] {
            use crate::recording::Event;
            match &event.kind {
                Event::Output { bytes } => session.feed(bytes)?,
                Event::Resize { size } => {
                    session.resize(size.columns, size.rows, size.cell_width, size.cell_height)?
                }
                Event::Exited { code } => session
                    .document_effects()
                    .borrow_mut()
                    .apply_intelligence(crate::Event::Exited(*code)),
                Event::Started | Event::Stopped | Event::Input { .. } | Event::Marker { .. } => {}
            }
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
            .active_command()
            .map(|command| command.id.0);
        effects.document = Some(Document::new(options, initial_command)?);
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
    /// A privacy pause also disables later snapshots in this document: retained
    /// screen cells could otherwise disclose output from the private interval.
    /// This changes future capture only; take and clear the document to remove old data.
    pub fn set_document_capture(&mut self, capture: bool) {
        let mut effects = self.document_effects().borrow_mut();
        let active = effects
            .intelligence
            .active_command()
            .map(|command| command.id.0);
        if let Some(document) = &mut effects.document {
            // A later snapshot would also retain withheld cells and scrollback.
            // Do not resume snapshots in this document after a privacy pause.
            if !capture {
                document.screens_private = true;
            }
            if (!capture || !document.capture)
                && let Some(id) = active
            {
                document.private_through = Some(id);
            }
            document.capture = capture;
        }
    }

    /// Stop capture and transfer its immutable history without changing the grid.
    pub fn stop_document(&mut self) -> Option<Document> {
        self.document_effects().borrow_mut().document.take()
    }
}
