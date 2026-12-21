//! Opt-in, framework-independent routing for a single session or observer.
//!
//! The host supplies events, clipboard data, authority and deadline delivery.
//! This module never opens links, reads a clipboard, or starts a timer.
//!
//! ```
//! use terminal_engine::{Session, SessionOptions};
//! use terminal_engine::interaction::{InteractionController, InteractionEvent, InteractionEffect,
//!     InteractionTarget};
//! let mut session = Session::replay(SessionOptions::default())?;
//! session.feed(b"alpha beta")?;
//! let mut view = session.view()?;
//! let mut controller = InteractionController::for_view(&view);
//! let effect = controller.handle(InteractionTarget::View(&mut view),
//!     InteractionEvent::Search("beta".into()), web_time::Instant::now())?;
//! assert!(matches!(effect, InteractionEffect::SearchChanged(result) if result.total_matches == 1));
//! assert!(controller.next_deadline().is_none());
//! # Ok::<(), terminal_engine::Error>(())
//! ```

mod events;
mod pointer;
mod remote;
mod target;
#[cfg(test)]
mod tests;

use crate::{Error, GestureInput, Result, Session, SessionId, View};
use crate::{KeyAction, KeyInput, PhysicalKey};
pub use events::*;
pub use remote::{RemoteInteractionIntent, RemoteInteractionResult, RemoteInteractionState};
use std::time::Duration;
pub use target::InteractionTarget;
use web_time::Instant;

#[derive(Clone, Copy)]
enum Capture {
    Selection,
    Application(u8),
}

struct PendingPaste {
    token: PasteToken,
    bytes: Option<Vec<u8>>,
    bracketed: bool,
}

/// Host interaction state bound to an exact session or view incarnation.
/// A rebound view requires a new controller. Constructors grant no input rights.
/// A controller does not restrict callers that use `Session` input APIs directly.
/// Standalone hosts must revoke old controllers before granting another writer.
/// Use `handle_with_lease` for live attachments; do not mix authority styles.
pub struct InteractionController {
    binding: (SessionId, bool),
    token_namespace: SessionId,
    token_counter: u64,
    ownership: InputOwnership,
    // Temporary authority still leaves state that needs its writer for cancellation.
    writer_active: bool,
    // Compared only for stream continuity; never reused to authorize an event.
    lease_identity: Option<crate::attachment::WriterLease>,
    remote_identity: Option<(SessionId, u64)>,
    deferred_cancel: Option<(bool, bool)>,
    focused: bool,
    composing: bool,
    capture: Option<Capture>,
    pointer: Option<PointerEvent>,
    normalize_pointer: bool,
    autoscroll_due: Option<Instant>,
    autoscroll_interval: Duration,
    search: String,
    paste: Option<PendingPaste>,
    held_keys: Vec<KeyInput>,
    scroll_remainder: (f64, f64),
    scroll_route: Option<(u8, u32)>,
}

impl InteractionController {
    pub fn for_session(session: &Session) -> Self {
        Self::new(session.id(), false)
    }
    pub fn for_view(view: &View) -> Self {
        Self::new(view.id(), true)
    }
    fn new(id: SessionId, view: bool) -> Self {
        Self {
            binding: (id, view),
            token_namespace: SessionId(uuid::Uuid::new_v4()),
            token_counter: 0,
            ownership: InputOwnership::ReadOnly,
            focused: false,
            writer_active: false,
            lease_identity: None,
            remote_identity: None,
            deferred_cancel: None,
            composing: false,
            capture: None,
            pointer: None,
            normalize_pointer: true,
            autoscroll_due: None,
            autoscroll_interval: Duration::from_millis(40),
            search: String::new(),
            paste: None,
            held_keys: Vec::new(),
            scroll_remainder: (0.0, 0.0),
            scroll_route: None,
        }
    }

    pub fn input_ownership(&self) -> InputOwnership {
        self.ownership
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Grant or revoke standalone host input ownership. Changes require a fresh focus event.
    /// Revocation cancels pending paste and IME, even if release reporting fails.
    /// Failed releases are not retried. Regaining input requires fresh focus.
    /// Bare views reject ownership grants; combined session-view targets accept them.
    pub fn set_input_ownership(
        &mut self,
        mut target: InteractionTarget<'_>,
        ownership: InputOwnership,
    ) -> Result<()> {
        self.check(&mut target)?;
        if ownership == InputOwnership::Owned && !target.has_writer() {
            return Err(Error::invalid(
                "an observer-only target cannot own terminal input",
            ));
        }
        if ownership != self.ownership
            || ownership == InputOwnership::ReadOnly
            || !target.is_interaction_owner(self.token_namespace)
        {
            self.ownership = InputOwnership::ReadOnly;
            self.lose_focus(&mut target)?;
        }
        if ownership == InputOwnership::Owned {
            target.claim_interaction(self.token_namespace)?;
            self.writer_active = true;
        }
        self.ownership = ownership;
        Ok(())
    }

    /// A pacing deadline exists only while a selection drag is outside the viewport.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.autoscroll_due
    }

    /// Configure drag pacing; this is not an output or state polling interval.
    pub fn set_autoscroll_interval(&mut self, interval: Duration) -> Result<()> {
        if interval.is_zero() {
            return Err(Error::invalid("autoscroll interval must be positive"));
        }
        self.autoscroll_interval = interval;
        Ok(())
    }

    fn check(&mut self, target: &mut InteractionTarget<'_>) -> Result<()> {
        let result = target.validate().and_then(|()| {
            if target.identity() != self.binding {
                Err(Error::invalid(
                    "interaction target belongs to another session or view binding",
                ))
            } else {
                Ok(())
            }
        });
        if result.is_err() {
            // Defer releases until the original target is available; never touch an unrelated writer.
            self.deferred_cancel = Some(self.deferred_cancel.unwrap_or((
                self.focused,
                self.ownership == InputOwnership::Owned
                    || self.writer_active
                    || self.remote_identity.is_some(),
            )));
            self.ownership = InputOwnership::ReadOnly;
            self.lease_identity = None;
            self.remote_identity = None;
            self.focused = false;
            self.writer_active = false;
            self.autoscroll_due = None;
            self.paste = None;
            self.scroll_remainder = (0.0, 0.0);
            self.scroll_route = None;
        } else {
            let needs_writer = self.ownership == InputOwnership::Owned
                || self.writer_active
                || self
                    .deferred_cancel
                    .is_some_and(|(_, needs_writer)| needs_writer);
            if needs_writer && !target.has_writer() {
                return Err(Error::invalid(
                    "interaction requires its source writer for dispatch or cancellation",
                ));
            }
            if let Some((focused, _)) = self.deferred_cancel.take() {
                self.focused = focused;
                self.lose_focus(target)?;
            }
        }
        result
    }

    fn input_denial(&self, target: &InteractionTarget<'_>) -> Option<IgnoreReason> {
        if self.ownership != InputOwnership::Owned || !target.has_writer() {
            Some(IgnoreReason::ReadOnly)
        } else if !self.focused || !target.is_interaction_owner(self.token_namespace) {
            Some(IgnoreReason::Unfocused)
        } else {
            None
        }
    }

    /// Validate host authority anew for this dispatch, without storing a grant.
    /// The callback receives the source session identity, never a terminal-reported identity.
    /// Failure overrides standalone ownership. Restoration also applies on errors.
    /// Use one logical input stream; cancel it before changing the host principal.
    pub fn handle_authorized(
        &mut self,
        mut target: InteractionTarget<'_>,
        event: InteractionEvent,
        now: Instant,
        authorize: impl FnOnce(SessionId) -> bool,
    ) -> Result<InteractionEffect> {
        self.check(&mut target)?;
        let owned = target.has_writer() && authorize(target.source());
        if !owned || !target.is_interaction_owner(self.token_namespace) {
            self.lose_focus(&mut target)?;
        }
        if owned {
            target.claim_interaction(self.token_namespace)?;
            self.writer_active = true;
        }
        let previous = self.ownership;
        self.ownership = if owned {
            InputOwnership::Owned
        } else {
            InputOwnership::ReadOnly
        };
        let result = self.handle(target, event, now);
        self.ownership = previous;
        result
    }

    /// Validate the current live-attachment lease immediately before each dispatch.
    /// Lease changes cancel old IME, capture and paste before accepting new events.
    /// Invalid old leases cannot cancel a newer lease's active input stream.
    pub fn handle_with_lease<S, D>(
        &mut self,
        mut target: InteractionTarget<'_>,
        event: InteractionEvent,
        now: Instant,
        registry: &crate::attachment::AttachmentRegistry<S, D>,
        lease: &crate::attachment::WriterLease,
    ) -> Result<InteractionEffect> {
        self.check(&mut target)?;
        let authorized = target.has_writer()
            && registry
                .validate_writer(lease)
                .is_ok_and(|id| id == target.source());
        if !authorized {
            if self.lease_identity == Some(*lease) {
                self.lease_identity = None;
                self.lose_focus(&mut target)?;
            }
            return Ok(InteractionEffect::Ignored(IgnoreReason::ReadOnly));
        }
        if self.lease_identity != Some(*lease) {
            self.lease_identity = None;
            self.lose_focus(&mut target)?;
            self.lease_identity = Some(*lease);
        }
        self.handle_authorized(target, event, now, |_| true)
    }

    /// Supply the source writer while input is owned or writer-backed state remains active.
    pub fn handle(
        &mut self,
        mut target: InteractionTarget<'_>,
        event: InteractionEvent,
        now: Instant,
    ) -> Result<InteractionEffect> {
        self.check(&mut target)?;
        if self.focused
            && self.ownership == InputOwnership::Owned
            && !target.is_interaction_owner(self.token_namespace)
        {
            self.lose_focus(&mut target)?;
        }
        use InteractionEffect as Effect;
        use InteractionEvent as Event;
        match event {
            Event::Keyboard(input) => {
                if let Some(reason) = self.input_denial(&target) {
                    return Ok(Effect::Ignored(reason));
                }
                let release = KeyInput {
                    action: KeyAction::Release,
                    physical_key: input.physical_key,
                    modifiers: input.modifiers,
                    consumed_modifiers: input.consumed_modifiers,
                    unshifted_codepoint: input.unshifted_codepoint,
                    text: String::new(),
                    composing: false,
                };
                let released = matches!(input.action, KeyAction::Release);
                let composing = input.composing;
                if released {
                    // Delivery can fail after a partial write. Never replay this release.
                    self.held_keys
                        .retain(|key| key.physical_key != release.physical_key);
                }
                self.claim_input(&mut target)?;
                let sent = target.keyboard(input);
                if released && sent.is_err() {
                    let _ = self.lose_focus(&mut target);
                }
                sent?;
                if !released && !composing && release.physical_key != PhysicalKey::Unidentified {
                    if let Some(held) = self
                        .held_keys
                        .iter_mut()
                        .find(|key| key.physical_key == release.physical_key)
                    {
                        *held = release;
                    } else {
                        self.held_keys.push(release);
                    }
                }
                Ok(Effect::InputSent)
            }
            Event::CommitText(text) => {
                if let Some(reason) = self.input_denial(&target) {
                    return Ok(Effect::Ignored(reason));
                }
                self.claim_input(&mut target)?;
                target.commit_text(text)?;
                self.composing = false;
                Ok(Effect::InputSent)
            }
            Event::Preedit(text) => {
                if let Some(reason) = self.input_denial(&target) {
                    return Ok(Effect::Ignored(reason));
                }
                self.claim_input(&mut target)?;
                let composing = !text.is_empty();
                target.preedit(text)?;
                self.composing = composing;
                Ok(Effect::PreeditChanged)
            }
            Event::Focus(focused) => {
                let focused =
                    focused && (self.ownership == InputOwnership::Owned || self.binding.1);
                if !focused {
                    self.lose_focus(&mut target)?;
                    return Ok(Effect::FocusChanged);
                }
                if !self.focused {
                    if self.ownership == InputOwnership::Owned {
                        target.claim_interaction(self.token_namespace)?;
                        target.focus(true)?;
                    }
                    self.focused = true;
                }
                Ok(Effect::FocusChanged)
            }
            Event::Pointer(pointer) => self.pointer_event(&mut target, pointer, now),
            Event::Scroll(scroll) => self.scroll_event(&mut target, scroll),
            Event::ScrollAxes(scroll) => self.scroll_axes_event(&mut target, scroll),
            Event::Search(query) => {
                let result = target.search(&query, None)?;
                self.search = query;
                Ok(Effect::SearchChanged(result))
            }
            Event::SearchNavigate(direction) => {
                let direction = match direction {
                    SearchDirection::Next => "next",
                    SearchDirection::Previous => "previous",
                };
                target
                    .search(&self.search, Some(direction))
                    .map(Effect::SearchChanged)
            }
            Event::ClearSelection => {
                let cancelled = self.cancel_drag(&mut target);
                if cancelled.is_err() {
                    let _ = self.lose_focus(&mut target);
                }
                cancelled?;
                target.clear_selection()?;
                Ok(Effect::SelectionChanged(String::new()))
            }
            Event::Copy => {
                let text = target.selection_text()?;
                Ok(if text.is_empty() {
                    Effect::Ignored(IgnoreReason::NoSelection)
                } else {
                    Effect::WriteClipboard(text)
                })
            }
            Event::RequestPaste => {
                if let Some(reason) = self.input_denial(&target) {
                    return Ok(Effect::Ignored(reason));
                }
                let token = self.next_paste_token();
                self.paste = Some(PendingPaste {
                    token,
                    bytes: None,
                    bracketed: false,
                });
                Ok(Effect::ReadClipboard(token))
            }
            Event::ProvidePaste { token, bytes } => {
                if let Some(reason) = self.input_denial(&target) {
                    self.paste = None;
                    return Ok(Effect::Ignored(reason));
                }
                let Some(pending) = self
                    .paste
                    .as_mut()
                    .filter(|p| p.token == token && p.bytes.is_none())
                else {
                    return Ok(Effect::Ignored(IgnoreReason::StalePaste));
                };
                pending.bracketed = target.input_modes()?.bracketed_paste;
                pending.bytes = Some(bytes);
                Ok(Self::review_paste(pending))
            }
            Event::DecidePaste { token, accept } => {
                if let Some(reason) = self.input_denial(&target) {
                    self.paste = None;
                    return Ok(Effect::Ignored(reason));
                }
                if !self
                    .paste
                    .as_ref()
                    .is_some_and(|p| p.token == token && p.bytes.is_some())
                {
                    return Ok(Effect::Ignored(IgnoreReason::StalePaste));
                }
                if !accept {
                    self.paste = None;
                    return Ok(Effect::None);
                }
                let bracketed = target.input_modes()?.bracketed_paste;
                if self.paste.as_ref().unwrap().bracketed != bracketed {
                    let token = self.next_paste_token();
                    let pending = self.paste.as_mut().unwrap();
                    pending.token = token;
                    pending.bracketed = bracketed;
                    return Ok(Self::review_paste(pending));
                }
                let pending = self.paste.take().unwrap();
                self.claim_input(&mut target)?;
                target.paste(pending.bytes.unwrap(), pending.bracketed)?;
                self.composing = false;
                Ok(Effect::InputSent)
            }
            Event::ActivateLink { column, row } => Ok(match target.hyperlink(column, row)? {
                Some(uri) => Effect::ActivateLink(LinkIntent {
                    session_id: target.source(),
                    uri,
                }),
                None => Effect::Ignored(IgnoreReason::NoLink),
            }),
            Event::Deadline => self.deadline(&mut target, now),
            Event::Cancel => {
                self.cancel(&mut target)?;
                Ok(Effect::None)
            }
        }
    }
    fn next_paste_token(&mut self) -> PasteToken {
        self.token_counter = self.token_counter.wrapping_add(1);
        PasteToken(self.token_namespace, self.token_counter)
    }

    fn review_paste(pending: &PendingPaste) -> InteractionEffect {
        let bytes = pending.bytes.as_deref().unwrap();
        InteractionEffect::ReviewPaste {
            token: pending.token,
            byte_len: bytes.len(),
            preview: paste_preview(bytes),
            contains_line_breaks: bytes.iter().any(|b| matches!(b, b'\r' | b'\n')),
            contains_controls: bytes.iter().any(|b| b.is_ascii_control()),
            bracketed: pending.bracketed,
        }
    }

    fn claim_input(&self, target: &mut InteractionTarget<'_>) -> Result<()> {
        target.claim_interaction(self.token_namespace)
    }

    fn cancel_drag(&mut self, target: &mut InteractionTarget<'_>) -> Result<()> {
        self.autoscroll_due = None;
        self.normalize_pointer = true;
        let capture = self.capture.take();
        let pointer = self.pointer.take();
        if let Some(pointer) = pointer {
            match capture {
                Some(Capture::Selection) if target.is_gesture_owner(self.token_namespace) => {
                    target.gesture(
                        self.token_namespace,
                        Self::gesture_input(pointer, "release"),
                    )?;
                }
                Some(Capture::Application(bits))
                    if target.is_interaction_owner(self.token_namespace) =>
                {
                    let (columns, rows) = target.size();
                    let buttons = [
                        MouseButton::Left,
                        MouseButton::Middle,
                        MouseButton::Right,
                        MouseButton::Eight,
                        MouseButton::Nine,
                    ];
                    let released = target.mouse_batch(
                        buttons
                            .into_iter()
                            .filter(|button| bits & pointer::button_bit(*button) != 0)
                            .map(|button| crate::MouseInput {
                                action: "release".into(),
                                button: button.name().into(),
                                column: pointer.column.clamp(0, columns as i32 - 1) as u32,
                                row: pointer.row.clamp(0, rows as i32 - 1) as u32,
                                column_fraction: pointer.column_fraction,
                                row_fraction: pointer.row_fraction,
                                modifiers: pointer.modifiers,
                            }),
                    );
                    // Forget native button state even when delivery is uncertain.
                    target.reset_mouse_capture();
                    released?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn cancel(&mut self, target: &mut InteractionTarget<'_>) -> Result<()> {
        self.paste = None;
        self.scroll_remainder = (0.0, 0.0);
        self.scroll_route = None;
        // A stale controller must never release a newer owner's keys.
        let keys =
            if target.is_interaction_owner(self.token_namespace) && !self.held_keys.is_empty() {
                target.keyboard_batch(self.held_keys.drain(..))
            } else {
                self.held_keys.clear();
                Ok(())
            };
        let drag = self.cancel_drag(target);
        let preedit = if self.composing {
            self.composing = false;
            target.clear_preedit(self.token_namespace)
        } else {
            Ok(())
        };
        let result = keys.and(drag).and(preedit);
        if result.is_err() {
            self.focused = false;
        }
        result
    }

    fn lose_focus(&mut self, target: &mut InteractionTarget<'_>) -> Result<()> {
        let report = self.focused && target.is_interaction_owner(self.token_namespace);
        self.focused = false;
        self.writer_active = false;
        let cancelled = self.cancel(target);
        let focus = if report { target.focus(false) } else { Ok(()) };
        cancelled.and(focus)
    }

    fn gesture_input(pointer: PointerEvent, action: &str) -> GestureInput {
        GestureInput {
            action: action.into(),
            column: pointer.column,
            row: pointer.row,
            column_fraction: pointer.column_fraction,
            row_fraction: pointer.row_fraction,
            click_count: pointer.click_count,
            modifiers: pointer.modifiers & 4,
        }
    }
}

fn paste_preview(bytes: &[u8]) -> String {
    const LIMIT: usize = 256;
    let mut preview = String::with_capacity(bytes.len().min(LIMIT));
    for &byte in bytes.iter().take(LIMIT) {
        preview.extend(std::ascii::escape_default(byte).map(char::from));
    }
    if bytes.len() > LIMIT {
        preview.push_str("...");
    }
    preview
}
