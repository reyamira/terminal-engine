use super::super::{Session, temporary_file};
use crate::{
    Result, input,
    model::{KeyAction, KeyInput, KeyboardOptions, MacosOptionAsAlt, PhysicalKey},
};
use libghostty_vt::{key::Action, terminal::ScrollViewport};
use std::io::{Seek, Write};

impl Session {
    pub fn key(&mut self, name: &str) -> Result<()> {
        self.keyboard(input::agent_key(name)?)
    }

    pub fn keyboard_options(&self) -> KeyboardOptions {
        self.keyboard_options
    }

    pub fn set_keyboard_options(&mut self, options: KeyboardOptions) {
        self.keyboard_options = options;
    }

    fn prepare_key(&mut self, input: KeyInput) -> Result<()> {
        if input.modifiers & !1023 != 0 || input.consumed_modifiers & !1023 != 0 {
            return Err(crate::Error::invalid("unknown keyboard modifier bits"));
        }
        if !crate::is_valid_key_text(&input.text) {
            return Err(crate::Error::invalid(
                "keyboard text must not contain C0 or DEL",
            ));
        }
        self.key_event
            .set_action(match input.action {
                KeyAction::Press => Action::Press,
                KeyAction::Repeat => Action::Repeat,
                KeyAction::Release => Action::Release,
            })
            .set_key(input.physical_key)
            .set_mods(input::modifiers(input.modifiers));
        self.key_event
            .set_consumed_mods(input::modifiers(input.consumed_modifiers));
        self.key_event
            .set_unshifted_codepoint(input.unshifted_codepoint.unwrap_or('\0'));
        self.key_event.set_composing(input.composing);
        self.key_event.set_utf8(if input.text.is_empty() {
            None
        } else {
            Some(input.text)
        });
        self.encoder.set_options_from_terminal(&self.terminal);
        self.encoder
            .set_macos_option_as_alt(match self.keyboard_options.macos_option_as_alt {
                MacosOptionAsAlt::False => libghostty_vt::key::OptionAsAlt::False,
                MacosOptionAsAlt::True => libghostty_vt::key::OptionAsAlt::True,
                MacosOptionAsAlt::Left => libghostty_vt::key::OptionAsAlt::Left,
                MacosOptionAsAlt::Right => libghostty_vt::key::OptionAsAlt::Right,
            });
        if let Some(mode) = self.keyboard_options.backarrow_key_mode {
            self.encoder.set_backarrow_key_mode(mode);
        }
        Ok(())
    }

    /// Encode with live terminal modes without submitting, for hosts that own delivery.
    /// Legacy releases and modifier-only events can legitimately produce no bytes.
    pub fn encode_key(&mut self, input: KeyInput) -> Result<&[u8]> {
        self.prepare_key(input)?;
        self.encoded.clear();
        self.encoder
            .encode_to_vec(&self.key_event, &mut self.encoded)?;
        Ok(&self.encoded)
    }

    pub fn keyboard(&mut self, input: KeyInput) -> Result<()> {
        self.keyboard_with_budget(input, usize::MAX).map(|_| ())
    }

    /// Encode with live terminal modes and admit once to an owned PTY.
    /// None means the encoded input exceeded `max_bytes`; no input was admitted.
    /// Empty encodings receive a zero-byte receipt. Query delivery instead of resending.
    pub fn keyboard_with_receipt(
        &mut self,
        input: KeyInput,
        max_bytes: usize,
    ) -> Result<Option<crate::InputReceipt>> {
        self.transport_diagnostics()?;
        let mut receipt = None;
        match self.admit_keyboard(input, max_bytes, &mut receipt, true) {
            Ok(_) => Ok(receipt),
            Err(error) if receipt.is_some() => {
                self.effects.borrow_mut().reply_error = Some(error);
                Ok(receipt)
            }
            Err(error) => Err(error),
        }
    }

    /// Return None without submitting input or changing preedit when encoding exceeds the budget.
    pub(crate) fn keyboard_with_budget(
        &mut self,
        input: KeyInput,
        budget: usize,
    ) -> Result<Option<usize>> {
        self.keyboard_tracked_with_budget(input, budget, &mut None)
    }

    pub(crate) fn keyboard_tracked_with_budget(
        &mut self,
        input: KeyInput,
        budget: usize,
        receipt: &mut Option<crate::InputReceipt>,
    ) -> Result<Option<usize>> {
        self.admit_keyboard(input, budget, receipt, false)
    }

    fn admit_keyboard(
        &mut self,
        input: KeyInput,
        budget: usize,
        receipt: &mut Option<crate::InputReceipt>,
        receipt_empty: bool,
    ) -> Result<Option<usize>> {
        self.outbound.live()?;
        let committed_text = !input.composing && !input.text.is_empty();
        let cancel = input.physical_key == PhysicalKey::Escape;
        let pressed = !matches!(input.action, KeyAction::Release);
        self.encode_key(input)?;
        let encoded_len = self.encoded.len();
        if encoded_len > budget {
            return Ok(None);
        }
        let has_output = !self.encoded.is_empty();
        // Legacy releases and modifier-only events can legitimately produce no bytes.
        if has_output || receipt_empty {
            *receipt = self.submit_tracked(&self.encoded)?;
        }
        if has_output {
            self.observe_input(crate::stream::InputOrigin::Keyboard, &self.encoded);
        }
        self.finish_keyboard(
            pressed && (cancel || (committed_text && has_output)),
            has_output,
        )?;
        Ok(Some(encoded_len))
    }

    /// Validate and encode a group before submitting it in order.
    /// Encoded backlog uses an unlinked file, not a second payload-sized buffer.
    pub fn keyboard_batch(&mut self, inputs: impl IntoIterator<Item = KeyInput>) -> Result<()> {
        self.outbound.live()?;
        let mut batch = temporary_file()?;
        let mut clear_preedit = false;
        for input in inputs {
            let committed_text = !input.composing && !input.text.is_empty();
            let cancel = input.physical_key == PhysicalKey::Escape;
            let pressed = !matches!(input.action, KeyAction::Release);
            self.encode_key(input)?;
            let has_output = !self.encoded.is_empty();
            batch.write_all(&self.encoded)?;
            clear_preedit |= pressed && (cancel || (committed_text && has_output));
        }
        let has_output = batch.stream_position()? != 0;
        batch.rewind()?;
        if has_output {
            self.outbound.submit_reader(&mut batch)?;
            self.observe_input_batch(crate::stream::InputOrigin::Keyboard, &mut batch);
        }
        self.finish_keyboard(clear_preedit, has_output)
    }

    fn finish_keyboard(&mut self, clear_preedit: bool, has_output: bool) -> Result<()> {
        if clear_preedit {
            self.clear_preedit();
        }
        if !has_output {
            self.refresh()?;
            return Ok(());
        }
        self.terminal.scroll_viewport(ScrollViewport::Bottom)?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    /// Commit text without physical-key metadata or paste framing.
    /// C0 and DEL require explicit physical-key or raw input actions.
    pub fn commit_text(&mut self, text: &str) -> Result<()> {
        self.keyboard(KeyInput {
            action: KeyAction::Press,
            physical_key: PhysicalKey::Unidentified,
            modifiers: 0,
            consumed_modifiers: 0,
            unshifted_codepoint: None,
            text: text.into(),
            composing: false,
        })
    }
}
