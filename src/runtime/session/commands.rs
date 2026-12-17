//! Command metadata and navigation use retained native output and prompt anchors.
use super::Session;
use crate::{
    CommandHistory, CommandId, CommandRecord, PromptId, PromptRecord, Result, ScrollNavigation,
};
use libghostty_vt::{point::Coordinate, screen::Screen};
use std::cell::Ref;

mod output;

pub(crate) use output::OutputMarks;

impl Session {
    #[cfg(feature = "document")]
    pub(crate) fn document_effects(&self) -> &std::cell::RefCell<crate::vt::Effects> {
        &self.effects
    }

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

    /// Latest unfinished command. No text or process query is needed.
    pub fn active_command(&self) -> Option<CommandRecord> {
        self.effects.borrow().intelligence.active_command().copied()
    }

    /// Latest explicit command end; a prompt or process exit is not completion.
    pub fn last_completed_command(&self) -> Option<CommandRecord> {
        self.effects
            .borrow()
            .intelligence
            .last_completed_command()
            .copied()
    }

    /// Latest explicit nonzero command status, not a guessed output error.
    pub fn last_failure(&self) -> Option<CommandRecord> {
        self.effects.borrow().intelligence.last_failure().copied()
    }

    pub fn command(&self, id: CommandId) -> Option<CommandRecord> {
        self.effects.borrow().intelligence.command(id).copied()
    }

    /// Strict predecessor in retained metadata, not a viewport operation.
    pub fn previous_command(&self, id: CommandId) -> Option<CommandRecord> {
        self.effects
            .borrow()
            .intelligence
            .command_history()
            .previous_command(id)
            .copied()
    }

    /// Strict successor in retained metadata, including an unfinished command.
    pub fn next_command(&self, id: CommandId) -> Option<CommandRecord> {
        self.effects
            .borrow()
            .intelligence
            .command_history()
            .next_command(id)
            .copied()
    }

    pub fn previous_failure(&self, id: CommandId) -> Option<CommandRecord> {
        self.effects
            .borrow()
            .intelligence
            .command_history()
            .previous_failure(id)
            .copied()
    }

    pub fn next_failure(&self, id: CommandId) -> Option<CommandRecord> {
        self.effects
            .borrow()
            .intelligence
            .command_history()
            .next_failure(id)
            .copied()
    }

    pub fn prompt(&self, id: PromptId) -> Option<PromptRecord> {
        self.effects.borrow().intelligence.prompt(id).copied()
    }

    pub fn previous_prompt(&self, id: PromptId) -> Option<PromptRecord> {
        self.effects
            .borrow()
            .intelligence
            .previous_prompt(id)
            .copied()
    }

    pub fn next_prompt(&self, id: PromptId) -> Option<PromptRecord> {
        self.effects.borrow().intelligence.next_prompt(id).copied()
    }

    /// Scroll to an explicit output-start marker without changing selection.
    /// Returns false for missing, evicted, pruned or inactive-screen anchors.
    pub fn scroll_to_command(&mut self, id: CommandId) -> Result<bool> {
        if self.terminal.active_screen()? == Screen::Alternate {
            return Ok(false);
        }
        let point = {
            let effects = self.effects.borrow();
            if effects.intelligence.command(id).is_none() {
                return Ok(false);
            }
            effects.output_marks.command_point(id)?
        };
        self.scroll_to_command_point(point)
    }

    /// Scroll to an explicit primary prompt without changing selection.
    /// Returns false when its metadata or primary-screen anchor is unavailable.
    pub fn scroll_to_prompt(&mut self, id: PromptId) -> Result<bool> {
        if self.terminal.active_screen()? == Screen::Alternate {
            return Ok(false);
        }
        let point = {
            let effects = self.effects.borrow();
            if effects.intelligence.prompt(id).is_none() {
                return Ok(false);
            }
            effects.output_marks.prompt_point(id)?
        };
        self.scroll_to_command_point(point)
    }

    fn scroll_to_command_point(&mut self, point: Option<Coordinate>) -> Result<bool> {
        let Some(point) = point else {
            return Ok(false);
        };
        self.scroll(ScrollNavigation::Row {
            row: point.y.into(),
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
