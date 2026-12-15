mod gesture;
mod keyboard;
mod modes;
mod mouse;

use super::Session;
use crate::{Event as IntelligenceEvent, Result, vt};
use libghostty_vt::{mode::Mode, terminal::ScrollViewport};

impl Session {
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.submit(bytes)?;
        self.effects
            .borrow_mut()
            .stream
            .input(crate::stream::InputOrigin::Raw, bytes);
        #[cfg(feature = "recording")]
        self.record_input(bytes);
        if !bytes.is_empty() {
            self.clear_preedit();
        }
        self.terminal.scroll_viewport(ScrollViewport::Bottom)?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    /// Update host composition without writing to the terminal, PTY, or snapshot.
    /// An empty string cancels composition. Commit with keyboard, send, or paste.
    pub fn set_preedit(&mut self, text: &str) -> Result<()> {
        if text.chars().any(char::is_control) {
            return Err(crate::Error::invalid(
                "preedit must not contain control characters",
            ));
        }
        if self.renderer.frame.preedit == text {
            return Ok(());
        }
        self.renderer.frame.preedit.clear();
        self.renderer.frame.preedit.push_str(text);
        self.changed();
        self.refresh()?;
        Ok(())
    }

    fn clear_preedit(&mut self) {
        if !self.renderer.frame.preedit.is_empty() {
            self.renderer.frame.preedit.clear();
            self.changed();
        }
    }

    pub fn paste(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.live()?;
        self.check_reply()?;
        vt::paste(&mut self.terminal, &self.effects, |writer| {
            writer.write_all(bytes)
        })?;
        self.check_reply()?;
        self.clear_preedit();
        self.terminal.scroll_viewport(ScrollViewport::Bottom)?;
        self.changed();
        self.refresh()?;
        Ok(())
    }

    pub fn focus(&mut self, focused: bool) -> Result<()> {
        if focused {
            let mut state = self.effects.borrow_mut();
            state.apply_intelligence(IntelligenceEvent::Acknowledge);
        }
        if !focused {
            self.clear_preedit();
            self.refresh()?;
        }
        if !self.is_alive() || !self.terminal.mode(Mode::FOCUS_EVENT)? {
            return Ok(());
        }
        let event = if focused {
            libghostty_vt::focus::Event::Gained
        } else {
            libghostty_vt::focus::Event::Lost
        };
        let mut bytes = [0; 8];
        let size = event.encode(&mut bytes)?;
        if self.outbound.report(&bytes[..size])? {
            self.effects
                .borrow_mut()
                .stream
                .input(crate::stream::InputOrigin::Focus, &bytes[..size]);
        }
        self.check_reply()
    }
}

#[cfg(test)]
mod tests;
