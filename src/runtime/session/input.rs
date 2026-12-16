mod gesture;
mod keyboard;
mod modes;
mod mouse;
pub(super) use gesture::apply as apply_gesture;

use super::Session;
use crate::{Event as IntelligenceEvent, Result, stream::InputOrigin, vt};
use libghostty_vt::{mode::Mode, terminal::ScrollViewport};
use std::fs::File;
#[cfg(feature = "pty")]
use std::io::{self, Read};

impl Session {
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.outbound.submit(bytes)?;
        self.observe_input(InputOrigin::Raw, bytes);
        self.finish_raw_input(!bytes.is_empty())?;
        Ok(())
    }

    pub(super) fn observe_input(&self, origin: InputOrigin, bytes: &[u8]) {
        self.effects.borrow_mut().stream.input(origin, bytes);
        #[cfg(feature = "recording")]
        self.record_input(bytes);
    }

    fn observe_input_batch(&self, origin: InputOrigin, batch: &mut File) {
        self.effects.borrow_mut().stream.batch(origin, batch);
        #[cfg(feature = "recording")]
        self.record_batch(batch);
    }

    #[cfg(feature = "pty")]
    pub(super) fn observe_raw_reader(&self, reader: &mut dyn Read) {
        #[cfg(feature = "recording")]
        let recording = self
            .effects
            .borrow()
            .recording
            .as_ref()
            .is_some_and(|r| r.records_input());
        #[cfg(not(feature = "recording"))]
        let recording = false;
        if !recording && !self.effects.borrow().stream.records_input() {
            return;
        }
        let mut buffer = [0; 64 * 1024];
        loop {
            if !recording && !self.effects.borrow().stream.records_input() {
                return;
            }
            match reader.read(&mut buffer) {
                Ok(0) => return,
                Ok(count) => self.observe_input(InputOrigin::Raw, &buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    #[cfg(feature = "recording")]
                    if recording {
                        self.recording_error(error.to_string());
                    }
                    if self.effects.borrow().stream.records_input() {
                        self.effects.borrow_mut().stream.fail(error);
                    }
                    return;
                }
            }
        }
    }

    pub(super) fn finish_raw_input(&mut self, nonempty: bool) -> Result<()> {
        if nonempty {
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
