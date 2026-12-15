//! Shell metadata is independent of the terminal grid. Keep native anchors, not a copy
//! of the output or command line, for as long as both boundaries survive in history.
use super::{Session, format_selection};
use crate::{COMMAND_HISTORY_LIMIT, CommandHistory, CommandId, CommandRecord, Result, ShellPhase};
use libghostty_vt::{
    Terminal,
    fmt::Format,
    grid_ref::TrackedGridRef,
    point::{Coordinate, Point, Space},
    screen::Screen,
};
use std::{cell::Ref, collections::VecDeque};

struct OutputMark {
    id: CommandId,
    start: TrackedGridRef,
    start_exclusive: bool,
    end: Option<TrackedGridRef>,
    empty: bool,
}

#[derive(Default)]
pub(crate) struct OutputMarks(VecDeque<OutputMark>);

impl OutputMarks {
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
                if self.0.back().is_some_and(|mark| mark.id == record.id) {
                    return Ok(());
                }
                let start = term.track_grid_ref(Point::Active(cursor))?;
                let start_exclusive = term.is_cursor_pending_wrap()?;
                if self.0.len() == COMMAND_HISTORY_LIMIT {
                    self.0.pop_front();
                }
                self.0.push_back(OutputMark {
                    id: record.id,
                    start,
                    start_exclusive,
                    end: None,
                    empty: false,
                });
            }
            ShellPhase::CommandEnd => {
                let Some(mark) = self.0.back_mut().filter(|m| m.id == record.id) else {
                    return Ok(());
                };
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
                        mark.empty = true;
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
                        mark.empty = true;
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

    fn read(&self, term: &Terminal<'_, '_>, id: CommandId) -> Result<Option<String>> {
        let Some(mark) = self.0.iter().rev().find(|m| m.id == id) else {
            return Ok(None);
        };
        if term.active_screen().map_err(|e| e.to_string())? == Screen::Alternate {
            return Ok(None);
        }
        let Some(start) = mark.start.snapshot(term).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if mark.empty {
            return Ok(Some(String::new()));
        }
        let Some(end) = &mark.end else {
            return Ok(None);
        };
        let Some(end) = end.snapshot(term).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let range = term.select(start, end, false);
        format_selection(term, Some(range), Format::Plain).map(Some)
    }
}

impl Session {
    /// Borrow the bounded history without copying it or querying the OS. The
    /// exclusive session borrow prevents reentrancy while the history is in use.
    pub fn command_history(&mut self) -> Ref<'_, CommandHistory> {
        Ref::map(self.effects.borrow(), |effects| {
            effects.intelligence.command_history()
        })
    }

    /// Latest observed command, including an unfinished one.
    pub fn last_command(&self) -> Option<CommandRecord> {
        self.effects.borrow().intelligence.latest_command().copied()
    }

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionOptions;

    #[test]
    fn output_follows_scrollback_without_capturing_commands_or_prompts() -> Result<()> {
        let mut session = Session::replay(SessionOptions {
            rows: 3,
            columns: 24,
            event_retention: Some(0),
            ..Default::default()
        })?;
        session.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07secret\r\n\x1b]133;C\x07first\r\nsecond\r\n\x1b]133;D;2\x07")?;
        let first = session.command_history().last_failure().unwrap().id;
        session
            .feed(b"\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07third\x1b]133;D;0\x07$ ")?;
        assert_eq!(
            session.command_output(first)?.as_deref(),
            Some("first\nsecond")
        );
        assert_eq!(session.last_command_output()?.as_deref(), Some("third"));
        assert!(session.selection_text()?.is_empty());
        assert_eq!(session.info().viewport_offset, 0);
        session.feed(b"\x1bc")?;
        assert_eq!(session.command_output(first)?, None);
        assert_eq!(session.last_command(), None);
        Ok(())
    }

    #[test]
    fn output_start_excludes_the_cell_before_a_pending_wrap() -> Result<()> {
        for output in ["", "x", "12345678", "123456789"] {
            let mut session = Session::replay(SessionOptions {
                columns: 8,
                rows: 2,
                ..Default::default()
            })?;
            session.feed(b"abcdefgh\x1b]133;C\x07")?;
            session.feed(output.as_bytes())?;
            session.feed(b"\x1b]133;D;0\x07")?;
            assert_eq!(session.last_command_output()?.as_deref(), Some(output));
        }
        Ok(())
    }

    #[test]
    fn output_stops_at_wrap_and_expires_when_pruned() -> Result<()> {
        let mut session = Session::replay(SessionOptions {
            rows: 3,
            columns: 8,
            scrollback_max_lines: Some(1),
            ..Default::default()
        })?;
        session.feed(b"\x1b]133;C\x07abcdefgh\x1b]133;D;0\x07")?;
        assert_eq!(session.last_command_output()?.as_deref(), Some("abcdefgh"));
        session.feed(b"\x1b[?1049halt")?;
        assert_eq!(session.last_command_output()?, None);
        session.feed(b"\x1b[?1049l")?;
        assert_eq!(session.last_command_output()?.as_deref(), Some("abcdefgh"));
        // Ghostty prunes complete pages. A narrow grid can fit thousands of rows.
        session.feed(&b"\r\nx".repeat(16_384))?;
        assert!(!session.read("history", "plain")?.contains("abcdefgh"));
        assert_eq!(session.last_command_output()?, None);
        Ok(())
    }

    #[test]
    fn missing_markers_and_empty_output_are_distinct() -> Result<()> {
        let mut session = Session::replay(SessionOptions::default())?;
        session.feed(b"unmarked\x1b]133;D;0\x07")?;
        assert_eq!(session.last_command_output()?, None);
        session.feed(b"\x1b]133;C\x07\x1b]133;D;0\x07")?;
        assert_eq!(session.last_command_output()?.as_deref(), Some(""));
        Ok(())
    }
}
