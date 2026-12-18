//! Shell metadata retains native anchors rather than copies of terminal output.
use crate::session::{Session, format_selection};
use crate::{CommandHistory, CommandId, CommandRecord, PromptId, PromptRecord, Result, ShellPhase};
use libghostty_vt::{
    Terminal,
    fmt::Format,
    grid_ref::TrackedGridRef,
    point::{Coordinate, Point, Space},
    screen::Screen,
};
use std::collections::VecDeque;

struct OutputMark {
    id: CommandId,
    start: TrackedGridRef,
    start_exclusive: bool,
    end: Option<TrackedGridRef>,
    empty: bool,
    activity: bool,
    closed: bool,
}

struct PromptMark {
    id: PromptId,
    start: TrackedGridRef,
}

#[derive(Default)]
pub(crate) struct OutputMarks {
    commands: VecDeque<OutputMark>,
    prompts: VecDeque<PromptMark>,
    inside_osc: bool,
    pending_escape: bool,
    skip_st: bool,
    #[cfg(feature = "document")]
    fresh: Option<(CommandId, FreshOutput)>,
}

#[cfg(feature = "document")]
struct FreshOutput {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

#[cfg(feature = "document")]
impl FreshOutput {
    fn append(&mut self, bytes: &[u8]) {
        if self.exceeded {
            return;
        }
        if bytes.len() > self.limit - self.bytes.len() {
            self.bytes.clear();
            self.exceeded = true;
        } else {
            if bytes.len() > self.bytes.capacity() - self.bytes.len() {
                let capacity = self.limit.min(
                    self.bytes
                        .capacity()
                        .saturating_mul(2)
                        .max(self.bytes.len() + bytes.len()),
                );
                self.bytes.reserve_exact(capacity - self.bytes.len());
            }
            self.bytes.extend_from_slice(bytes);
        }
    }

    fn text(&self) -> Option<&str> {
        let text = std::str::from_utf8(&self.bytes).ok()?;
        if text
            .chars()
            .any(|ch| ch.is_control() && ch != '\r' && ch != '\n')
            || text.as_bytes().iter().enumerate().any(|(offset, byte)| {
                *byte == b'\r' && text.as_bytes().get(offset + 1) != Some(&b'\n')
            })
        {
            return None;
        }
        Some(text.trim_end())
    }
}

impl OutputMarks {
    /// Release anchors together with their structured history. Both ID streams
    /// are ordered, so synchronization is linear rather than one search per mark.
    pub(crate) fn retain_history(&mut self, history: &CommandHistory) {
        let mut commands = history.commands().peekable();
        self.commands.retain(|mark| {
            while commands.peek().is_some_and(|record| record.id < mark.id) {
                commands.next();
            }
            commands.peek().is_some_and(|record| record.id == mark.id)
        });
        let mut prompts = history.prompts().peekable();
        self.prompts.retain(|mark| {
            while prompts.peek().is_some_and(|record| record.id < mark.id) {
                prompts.next();
            }
            prompts.peek().is_some_and(|record| record.id == mark.id)
        });
    }

    /// Native OSC boundaries exclude reports from output evidence, including
    /// split ESC introducers and the second byte of ST.
    pub(crate) fn observe_stream(
        &mut self,
        mut bytes: &[u8],
        stop: Option<&libghostty_vt::terminal::WriteStop>,
    ) {
        use libghostty_vt::terminal::{Boundary, StringEnd, StringIntroducer};
        if self.skip_st {
            self.skip_st = false;
            if bytes.first() == Some(&b'\\') {
                bytes = &bytes[1..];
            } else {
                // ESC ended the OSC, but did not form ST. It can introduce
                // cursor motion, so the following bytes are not plain output.
                self.note_activity(b"\x1b");
            }
        }
        if stop.is_some_and(|stop| stop.reached.contains(Boundary::OSC_END)) {
            self.inside_osc = false;
            self.skip_st = stop.is_some_and(|stop| stop.end == Some(StringEnd::StEsc));
            return;
        }
        if self.inside_osc {
            return;
        }
        if let Some(stop) = stop.filter(|stop| stop.reached.contains(Boundary::OSC_START)) {
            let introducer =
                if stop.introducer == Some(StringIntroducer::Esc) && bytes.ends_with(b"\x1b]") {
                    2
                } else {
                    1
                };
            bytes = &bytes[..bytes.len() - introducer];
            self.inside_osc = true;
            if bytes.is_empty() {
                self.pending_escape = false;
            }
        }
        if self.pending_escape {
            self.note_activity(b"\x1b");
            self.pending_escape = false;
        }
        if bytes.last() == Some(&b'\x1b') {
            self.pending_escape = true;
            bytes = &bytes[..bytes.len() - 1];
        }
        self.note_activity(bytes);
    }

    fn note_activity(&mut self, bytes: &[u8]) {
        if let Some(mark) = self.commands.back_mut().filter(|mark| !mark.closed) {
            mark.activity |= bytes.iter().any(|byte| !matches!(*byte, b'\r' | b'\n'));
            #[cfg(feature = "document")]
            if let Some((id, fresh)) = &mut self.fresh
                && *id == mark.id
            {
                fresh.append(bytes);
            }
        }
    }

    #[cfg(feature = "document")]
    pub(crate) fn require_fresh_output(&mut self, id: CommandId, limit: usize) {
        if self
            .fresh
            .as_ref()
            .is_none_or(|(current, _)| *current != id)
        {
            self.fresh = Some((
                id,
                FreshOutput {
                    bytes: Vec::new(),
                    limit,
                    exceeded: false,
                },
            ));
        }
    }

    #[cfg(feature = "document")]
    pub(crate) fn clear_document_output(&mut self) {
        self.fresh = None;
    }

    pub(crate) fn observe_prompt(
        &mut self,
        term: &Terminal<'_, '_>,
        record: PromptRecord,
    ) -> Result<(), libghostty_vt::Error> {
        if term.active_screen()? == Screen::Alternate
            || self.prompts.back().is_some_and(|mark| mark.id == record.id)
        {
            return Ok(());
        }
        let start = term.track_grid_ref(Point::Active(Coordinate {
            x: term.cursor_x()?,
            y: term.cursor_y()?.into(),
        }))?;
        self.prompts.push_back(PromptMark {
            id: record.id,
            start,
        });
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        term: &Terminal<'_, '_>,
        record: CommandRecord,
        phase: ShellPhase,
    ) -> Result<(), libghostty_vt::Error> {
        if term.active_screen()? == Screen::Alternate {
            return Ok(());
        }
        let cursor = Coordinate {
            x: term.cursor_x()?,
            y: term.cursor_y()?.into(),
        };
        match phase {
            ShellPhase::OutputStart if record.is_active() => {
                let Err(index) = self
                    .commands
                    .binary_search_by_key(&record.id, |mark| mark.id)
                else {
                    return Ok(());
                };
                let start = term.track_grid_ref(Point::Active(cursor))?;
                let start_exclusive = term.is_cursor_pending_wrap()?;
                let mark = OutputMark {
                    id: record.id,
                    start,
                    start_exclusive,
                    end: None,
                    empty: false,
                    activity: false,
                    closed: false,
                };
                self.commands.insert(index, mark);
            }
            ShellPhase::CommandEnd => {
                let Some(mark) = self.commands.iter_mut().find(|mark| mark.id == record.id) else {
                    return Ok(());
                };
                mark.closed = true;
                let Some(start) = mark.start.point(Space::Screen)? else {
                    return Ok(());
                };
                // Selection endpoints are inclusive; OSC 133 D marks the position
                // *after* output, except when the cursor has a pending wrap.
                let mut end = term
                    .point_from_grid_ref(term.grid_ref(Point::Active(cursor))?, Space::Screen)?
                    .ok_or(libghostty_vt::Error::InvalidValue)?;
                if (end.y, end.x) < (start.y, start.x) {
                    return Ok(());
                }
                if !term.is_cursor_pending_wrap()? {
                    if end == start {
                        mark.empty = !mark.activity && !self.pending_escape;
                        return Ok(());
                    }
                    if end.x == 0 {
                        end.y -= 1;
                        end.x = term.cols()? - 1;
                    } else {
                        end.x -= 1;
                    }
                }
                // With a pending wrap at C the cursor still points at the last
                // cell before output. The following row may not exist until D.
                if mark.start_exclusive {
                    if end == start {
                        mark.empty = !mark.activity && !self.pending_escape;
                        return Ok(());
                    }
                    let next = if start.x + 1 == term.cols()? {
                        Coordinate {
                            x: 0,
                            y: start.y + 1,
                        }
                    } else {
                        Coordinate {
                            x: start.x + 1,
                            ..start
                        }
                    };
                    mark.start = term.track_grid_ref(Point::Screen(next))?;
                }
                mark.end = Some(term.track_grid_ref(Point::Screen(end))?);
            }
            _ => {}
        }
        Ok(())
    }

    #[cfg(feature = "document")]
    pub(crate) fn read_document(
        &self,
        term: &Terminal<'_, '_>,
        id: CommandId,
        limit: usize,
    ) -> crate::document::Output {
        use crate::document::{Output, Unavailable};
        let fresh = self.fresh.as_ref().filter(|(current, _)| *current == id);
        let fresh_text = match fresh {
            Some((_, fresh)) if fresh.exceeded => {
                return Output::Unavailable(Unavailable::Capacity);
            }
            Some((_, fresh)) => match fresh.text() {
                Some(text) => Some(text),
                None => return Output::Unavailable(Unavailable::Privacy),
            },
            None => None,
        };
        let output = match self.read_with(term, id, |selection| match selection {
            Some(selection) => crate::document::capture_text(term, selection, limit),
            None => Ok(Output::Available(String::new())),
        }) {
            Ok(Some(output)) => output,
            Ok(None) => Output::Unavailable(Unavailable::GridUnavailable),
            Err(_) => Output::Unavailable(Unavailable::CaptureFailed),
        };
        // Grid cells can predate the pause, even when C and D are new. Exact
        // equality proves the returned text came from fresh plain output.
        if let Some(fresh) = fresh_text
            && let Output::Available(text) = &output
            && !text.chars().eq(fresh.chars().filter(|ch| *ch != '\r'))
        {
            return Output::Unavailable(Unavailable::Privacy);
        }
        output
    }

    fn read(&self, term: &Terminal<'_, '_>, id: CommandId) -> Result<Option<String>> {
        self.read_with(term, id, |selection| match selection {
            Some(selection) => format_selection(term, Some(selection), Format::Plain),
            None => Ok(String::new()),
        })
    }

    fn read_with<'t, T>(
        &self,
        term: &'t Terminal<'_, '_>,
        id: CommandId,
        format: impl FnOnce(Option<libghostty_vt::selection::Selection<'t>>) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(mark) = self.commands.iter().rev().find(|m| m.id == id) else {
            return Ok(None);
        };
        if term.active_screen()? == Screen::Alternate {
            return Ok(None);
        }
        let Some(start) = mark.start.snapshot(term)? else {
            return Ok(None);
        };
        if mark.empty {
            return format(None).map(Some);
        }
        let Some(end) = &mark.end else {
            return Ok(None);
        };
        let Some(end) = end.snapshot(term)? else {
            return Ok(None);
        };
        let range = term.select(start, end, false);
        format(Some(range)).map(Some)
    }

    pub(super) fn command_point(&self, id: CommandId) -> Result<Option<Coordinate>> {
        let Some(mark) = self.commands.iter().find(|mark| mark.id == id) else {
            return Ok(None);
        };
        Ok(mark.start.point(Space::Screen)?)
    }

    pub(super) fn prompt_point(&self, id: PromptId) -> Result<Option<Coordinate>> {
        let Some(mark) = self.prompts.iter().find(|mark| mark.id == id) else {
            return Ok(None);
        };
        Ok(mark.start.point(Space::Screen)?)
    }
}

impl Session {
    /// Read current grid text between explicit OSC 133 C and D markers without
    /// changing the viewport or selection. This is not a transcript: later edits
    /// to those cells are visible. Missing, inactive or pruned ranges return None.
    pub fn command_output(&self, id: CommandId) -> Result<Option<String>> {
        let effects = self.effects.borrow();
        if effects.intelligence.command(id).is_none() {
            return Ok(None);
        }
        effects.output_marks.read(&self.terminal, id)
    }

    /// Output of the most recent explicitly completed command, if retained.
    pub fn last_command_output(&self) -> Result<Option<String>> {
        let effects = self.effects.borrow();
        let Some(command) = effects.intelligence.last_completed_command() else {
            return Ok(None);
        };
        effects.output_marks.read(&self.terminal, command.id)
    }

    /// Literal, case-sensitive search of retained, explicitly delimited output.
    /// Returns matching commands once each, oldest first. Empty queries match none.
    /// Does not retain text, inspect command-line marker fields, or change the viewport.
    pub fn search_commands(&self, query: &str) -> Result<Vec<CommandRecord>> {
        let mut matches = Vec::new();
        if query.is_empty() {
            return Ok(matches);
        }
        let effects = self.effects.borrow();
        for command in effects.intelligence.commands() {
            if effects
                .output_marks
                .read(&self.terminal, command.id)?
                .is_some_and(|output| output.contains(query))
            {
                matches.push(*command);
            }
        }
        Ok(matches)
    }
}
