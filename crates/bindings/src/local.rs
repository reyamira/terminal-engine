//! Local interactive and history APIs retain all native state on the session owner.
use crate::{BindingError, EngineErrorCategory, KeyInput, Reply, Result, Session, owner};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use terminal_engine::interaction as native;

mod state;
pub(super) use state::{Request, State};
mod documents;
pub use documents::*;

pub(crate) fn invalid(message: impl ToString) -> BindingError {
    BindingError::Engine {
        category: EngineErrorCategory::InvalidInput,
        detail: message.to_string(),
    }
}

#[derive(uniffi::Record)]
pub struct CommandInfo {
    pub id: u64,
    pub prompt_id: Option<u64>,
    pub revision: u64,
    pub protocol: crate::ShellProtocol,
    pub boundary: Option<CommandEnd>,
    pub exit_code: Option<i32>,
    pub duration_ns: Option<u64>,
    pub active: bool,
    pub failed: bool,
    #[uniffi(default = None)]
    pub parent_id: Option<u64>,
}

#[derive(uniffi::Enum)]
pub enum CommandEnd {
    CommandEnd,
    PromptStart,
    ProcessExit,
    ContextExit,
}

/// Capture is disabled until start_document is called. Screen capture is a separate opt-in.
#[derive(uniffi::Record)]
pub struct DocumentOptions {
    pub max_commands: u32,
    pub max_bytes: u64,
    pub max_output_bytes: u64,
    pub capture_screens: bool,
}

#[derive(uniffi::Record)]
pub struct DocumentReference {
    pub document_id: String,
    pub sequence: u64,
}

impl DocumentReference {
    fn native(self) -> Result<terminal_engine::document::Reference> {
        serde_json::from_value(
            serde_json::json!({"document": self.document_id, "sequence": self.sequence}),
        )
        .map_err(invalid)
    }
}

#[derive(uniffi::Record)]
pub struct DocumentMatch {
    pub reference: DocumentReference,
    /// Half-open UTF-8 byte offsets, not Python character indexes.
    pub start: u64,
    pub end: u64,
}

#[derive(uniffi::Object)]
pub struct PasteToken {
    native: native::PasteToken,
}

#[derive(uniffi::Enum)]
pub enum InteractionEffect {
    None,
    InputSent,
    FocusChanged,
    PreeditChanged,
    Scrolled,
    SelectionChanged {
        text: String,
    },
    SearchChanged {
        json: String,
    },
    WriteClipboard {
        text: String,
    },
    ReadClipboard {
        token: Arc<PasteToken>,
    },
    ReviewPaste {
        token: Arc<PasteToken>,
        byte_len: u64,
        contains_line_breaks: bool,
        contains_controls: bool,
        bracketed: bool,
    },
    /// URI and source are untrusted data, not permission to open a link.
    ActivateLink {
        session_id: String,
        uri: String,
    },
    Ignored {
        reason: IgnoreReason,
    },
}

pub use native::{IgnoreReason, ScrollAxesEvent, ScrollEvent};
#[uniffi::remote(Enum)]
#[non_exhaustive]
pub enum IgnoreReason {
    ReadOnly,
    Unfocused,
    NoCapture,
    NoLink,
    NoSelection,
    StalePaste,
    NoDeadline,
}
#[uniffi::remote(Record)]
pub struct ScrollEvent {
    pub delta: i32,
    pub column: u32,
    pub row: u32,
    pub modifiers: u32,
    pub force_local: bool,
}
#[uniffi::remote(Record)]
pub struct ScrollAxesEvent {
    pub horizontal: f64,
    pub vertical: f64,
    pub column: u32,
    pub row: u32,
    pub modifiers: u32,
    pub force_local: bool,
}

#[derive(uniffi::Enum)]
pub enum PointerAction {
    Press,
    Move,
    Release,
}
#[derive(uniffi::Enum)]
pub enum PointerButton {
    Left,
    Middle,
    Right,
    Eight,
    Nine,
}
#[derive(uniffi::Record)]
pub struct PointerInput {
    pub action: PointerAction,
    pub button: PointerButton,
    pub column: i32,
    pub row: i32,
    pub column_fraction: f64,
    pub row_fraction: f64,
    pub modifiers: u32,
    pub click_count: u8,
    pub force_selection: bool,
}
impl PointerInput {
    fn native(self) -> native::PointerEvent {
        let button = match self.button {
            PointerButton::Left => native::MouseButton::Left,
            PointerButton::Middle => native::MouseButton::Middle,
            PointerButton::Right => native::MouseButton::Right,
            PointerButton::Eight => native::MouseButton::Eight,
            PointerButton::Nine => native::MouseButton::Nine,
        };
        native::PointerEvent {
            action: match self.action {
                PointerAction::Press => native::PointerAction::Press(button),
                PointerAction::Move => native::PointerAction::Move,
                PointerAction::Release => native::PointerAction::Release(button),
            },
            column: self.column,
            row: self.row,
            column_fraction: self.column_fraction,
            row_fraction: self.row_fraction,
            modifiers: self.modifiers,
            click_count: self.click_count,
            force_selection: self.force_selection,
        }
    }
}

#[derive(uniffi::Record)]
pub struct InteractionResult {
    pub effect: InteractionEffect,
    /// Host timer delay; None means no timer. Deliver deadline() once when due.
    pub next_deadline_ms: Option<u64>,
}

/// A native controller. Input is read-only until explicitly granted and focused.
/// Clipboard and link effects require host handling; no platform side effects occur.
#[derive(uniffi::Object)]
pub struct InteractiveController {
    session: Arc<Session>,
    id: u64,
    live: Arc<AtomicBool>,
    cleanup: Arc<AtomicBool>,
}

/// An independent native observer. It cannot acquire input ownership.
#[derive(uniffi::Object)]
pub struct ObserverView {
    controller: Arc<InteractiveController>,
}

#[uniffi::export]
impl Session {
    pub fn command_history(&self) -> Result<Vec<CommandInfo>> {
        self.local(Request::History)
    }
    pub fn scroll_to_command(&self, command_id: u64) -> Result<bool> {
        self.local(|reply| Request::ScrollCommand(command_id, reply))
    }
    /// Start future capture, replacing any previously stopped document. No backfill.
    /// Output and optional snapshots can contain secrets. Input text is never collected.
    pub fn start_document(&self, options: DocumentOptions) -> Result<()> {
        self.local(|reply| Request::DocumentStart(options, reply))
    }
    /// Pause future capture only. A pause permanently disables snapshots for this document.
    pub fn set_document_capture(&self, capture: bool) -> Result<()> {
        self.local(|reply| Request::DocumentCapture(capture, reply))
    }
    /// Stop capture but retain the document for search and export.
    pub fn stop_document(&self) -> Result<()> {
        self.local(Request::DocumentStop)
    }
    /// Stop capture and drop all retained document data. Memory erasure is not guaranteed.
    pub fn clear_document(&self) -> Result<()> {
        self.local(Request::DocumentClear)
    }
    /// Sensitive native document JSON; None means capture was never started or was cleared.
    pub fn document_json(&self) -> Result<Option<String>> {
        self.local(Request::DocumentExport)
    }
    pub fn search_document(&self, literal: String, limit: u32) -> Result<Vec<DocumentMatch>> {
        self.local(|reply| Request::DocumentSearch(literal, limit, reply))
    }
    pub fn resolve_document(&self, reference: DocumentReference) -> Result<Option<String>> {
        let reference = reference.native()?;
        self.local(|reply| Request::DocumentResolve(reference, reply))
    }
    pub fn interactive_controller(&self) -> Result<Arc<InteractiveController>> {
        self.make_controller(false)
    }
    pub fn observer_view(&self) -> Result<Arc<ObserverView>> {
        Ok(Arc::new(ObserverView {
            controller: self.make_controller(true)?,
        }))
    }
}

impl Session {
    fn local<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T> {
        self.request(|reply| owner::Request::Local(request(reply)))
    }
    fn make_controller(&self, view: bool) -> Result<Arc<InteractiveController>> {
        let (id, live, cleanup) = self.local(|reply| Request::Create(view, reply))?;
        Ok(Arc::new(InteractiveController {
            session: Arc::new(Session {
                owner: self.owner.clone(),
            }),
            id,
            live,
            cleanup,
        }))
    }
}

#[uniffi::export]
impl InteractiveController {
    /// An explicit standalone host grant. Observers reject grants. Refocus after changes.
    pub fn set_input_owned(&self, owned: bool) -> Result<()> {
        self.session
            .local(|reply| Request::Ownership(self.id, owned, reply))
    }
    pub fn key(&self, input: KeyInput) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Keyboard(
            input.native().map_err(invalid)?,
        ))
    }
    pub fn commit_text(&self, text: String) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::CommitText(text))
    }
    pub fn preedit(&self, text: String) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Preedit(text))
    }
    pub fn focus(&self, focused: bool) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Focus(focused))
    }
    pub fn pointer(&self, input: PointerInput) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Pointer(input.native()))
    }
    pub fn scroll(&self, input: ScrollEvent) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Scroll(input))
    }
    pub fn scroll_axes(&self, input: ScrollAxesEvent) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::ScrollAxes(input))
    }
    pub fn search(&self, literal: String) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Search(literal))
    }
    pub fn search_next(&self, previous: bool) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::SearchNavigate(if previous {
            native::SearchDirection::Previous
        } else {
            native::SearchDirection::Next
        }))
    }
    pub fn clear_selection(&self) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::ClearSelection)
    }
    pub fn copy(&self) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Copy)
    }
    pub fn request_paste(&self) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::RequestPaste)
    }
    pub fn provide_paste(
        &self,
        token: Arc<PasteToken>,
        bytes: Vec<u8>,
    ) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::ProvidePaste {
            token: token.native,
            bytes,
        })
    }
    pub fn decide_paste(&self, token: Arc<PasteToken>, accept: bool) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::DecidePaste {
            token: token.native,
            accept,
        })
    }
    pub fn activate_link(&self, column: u32, row: u32) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::ActivateLink { column, row })
    }
    pub fn deadline(&self) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Deadline)
    }
    pub fn cancel(&self) -> Result<InteractionResult> {
        self.dispatch(native::InteractionEvent::Cancel)
    }
}
impl InteractiveController {
    fn dispatch(&self, event: native::InteractionEvent) -> Result<InteractionResult> {
        self.session
            .local(|reply| Request::Dispatch(self.id, event, reply))
    }
}
impl Drop for InteractiveController {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        self.cleanup.store(true, Ordering::Release);
        self.session.owner.wake_handle().wake();
    }
}
#[uniffi::export]
impl ObserverView {
    /// The same controller handles observer selection, scroll, search, and copy only.
    pub fn controller(&self) -> Arc<InteractiveController> {
        self.controller.clone()
    }
    pub fn read(&self, scope: String, format: String) -> Result<String> {
        let scope = scope.parse().map_err(crate::engine)?;
        let format = format.parse().map_err(crate::engine)?;
        self.controller
            .session
            .local(|reply| Request::ReadView(self.controller.id, scope, format, reply))
    }
    pub fn revision(&self) -> Result<u64> {
        self.controller
            .session
            .local(|reply| Request::ViewRevision(self.controller.id, reply))
    }
}

fn effect(value: native::InteractionEffect) -> Result<InteractionEffect> {
    use native::InteractionEffect as E;
    Ok(match value {
        E::None => InteractionEffect::None,
        E::InputSent => InteractionEffect::InputSent,
        E::FocusChanged => InteractionEffect::FocusChanged,
        E::PreeditChanged => InteractionEffect::PreeditChanged,
        E::Scrolled => InteractionEffect::Scrolled,
        E::SelectionChanged(text) => InteractionEffect::SelectionChanged { text },
        E::SearchChanged(result) => InteractionEffect::SearchChanged {
            json: serde_json::to_string(&result).map_err(crate::internal)?,
        },
        E::WriteClipboard(text) => InteractionEffect::WriteClipboard { text },
        E::ReadClipboard(token) => InteractionEffect::ReadClipboard {
            token: Arc::new(PasteToken { native: token }),
        },
        E::ReviewPaste {
            token,
            byte_len,
            contains_line_breaks,
            contains_controls,
            bracketed,
            ..
        } => InteractionEffect::ReviewPaste {
            token: Arc::new(PasteToken { native: token }),
            byte_len: byte_len as u64,
            contains_line_breaks,
            contains_controls,
            bracketed,
        },
        E::ActivateLink(link) => InteractionEffect::ActivateLink {
            session_id: link.session_id.to_string(),
            uri: link.uri,
        },
        E::Ignored(reason) => InteractionEffect::Ignored { reason },
        effect => {
            return Err(crate::internal(format!(
                "unsupported interaction effect: {effect:?}"
            )));
        }
    })
}
fn deadline(controller: &native::InteractionController) -> Option<u64> {
    controller.next_deadline().map(|due| {
        due.saturating_duration_since(Instant::now())
            .as_millis()
            .saturating_add(1)
            .min(u128::from(u64::MAX)) as u64
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, EventListener};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    struct BlockOutput {
        entered: mpsc::SyncSender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
        blocked: AtomicBool,
    }
    impl EventListener for BlockOutput {
        fn on_event(&self, _: u64, event: Event) {
            if matches!(event, Event::Output { .. }) && !self.blocked.swap(true, Ordering::AcqRel) {
                self.entered.send(()).unwrap();
                self.resume.lock().unwrap().recv().unwrap();
            }
        }
    }

    #[test]
    fn controller_drop_cleans_up_with_saturated_owner_mailbox() {
        let (entered, blocked) = mpsc::sync_channel(1);
        let (resume, resumed) = mpsc::sync_channel(1);
        let session = Session::spawn(
            "/bin/cat".into(),
            vec![],
            80,
            24,
            Some(Box::new(BlockOutput {
                entered,
                resume: Mutex::new(resumed),
                blocked: AtomicBool::new(false),
            })),
        )
        .unwrap();
        let controller = session.interactive_controller().unwrap();
        controller.set_input_owned(true).unwrap();
        controller.focus(true).unwrap();
        let id = controller.id;
        session.send(b"block\n".to_vec(), None).unwrap();
        blocked.recv_timeout(Duration::from_secs(2)).unwrap();
        let capacity = session.owner.statistics().capacity;
        let (reply, _results) = mpsc::sync_channel(capacity);
        for _ in 0..capacity {
            session
                .owner
                .send(owner::Request::Revision(reply.clone()))
                .unwrap();
        }
        assert!(matches!(
            session.owner.send(owner::Request::Revision(reply)),
            Err(mpsc::TrySendError::Full(_))
        ));
        let (dropped, done) = mpsc::sync_channel(1);
        let dropper = std::thread::spawn(move || {
            drop(controller);
            dropped.send(()).unwrap();
        });
        let result = done.recv_timeout(Duration::from_secs(1));
        resume.send(()).unwrap();
        result.unwrap();
        dropper.join().unwrap();
        // The first queued request must sweep the dropped controller before replying.
        _results
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let result =
            session.local(|reply| Request::Dispatch(id, native::InteractionEvent::Cancel, reply));
        assert!(matches!(result, Err(BindingError::Closed)));
        session.shutdown().unwrap();
    }
}
