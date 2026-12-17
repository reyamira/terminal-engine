use super::{
    Event, Intelligence, IntelligenceSource, ProgramIntelligence, ProgramState, display_text,
};

mod report;
pub use report::{ProgramReport, ProgramReportError};

/// Upper bound on current program records, including the root.
pub const PROGRAM_LIMIT: usize = 256;

fn valid_name(name: &[u8]) -> bool {
    (1..=32).contains(&name.len())
        && name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

// Reject malformed keys instead of sanitizing two distinct identities into one.
pub(super) fn program_id(bytes: &[u8]) -> Option<&str> {
    if bytes.len() > 128 {
        return None;
    }
    if !bytes.is_empty()
        && !bytes
            .split(|&b| b == b'/')
            .enumerate()
            .all(|(depth, part)| depth < 8 && valid_name(part))
    {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// Resolve from explicit live records, never from retained timeline observations.
pub(super) fn resolve_application(
    record: &mut ProgramIntelligence,
    programs: &[ProgramIntelligence],
) {
    if !record.app.is_empty() || record.id.is_empty() {
        return;
    }
    let mut ancestor = record.id.as_str();
    loop {
        ancestor = ancestor.rsplit_once('/').map_or("", |(parent, _)| parent);
        if let Some(parent) = programs.iter().find(|item| {
            item.id == ancestor && item.context_id == record.context_id && !item.app.is_empty()
        }) {
            record.app.clone_from(&parent.app);
            record.app_inherited = true;
            break;
        }
        if ancestor.is_empty() {
            break;
        }
    }
}

impl Intelligence {
    pub(super) fn clear_program(&mut self, id: &[u8]) -> bool {
        let Some(id) = program_id(id) else {
            return false;
        };
        self.retain_programs(|record| {
            !(id.is_empty()
                || record.id == id
                || record
                    .id
                    .strip_prefix(id)
                    .is_some_and(|rest| rest.starts_with('/')))
        });
        true
    }

    pub(super) fn program(&mut self, event: Event<'_>) -> bool {
        let Event::Program {
            id,
            app,
            state,
            kind,
            progress,
            title,
            message,
        } = event
        else {
            unreachable!()
        };
        let Some(id) = program_id(id) else {
            return false;
        };
        if progress.is_some_and(|value| value > 100) || (!app.is_empty() && !valid_name(app)) {
            return false;
        }
        let record = ProgramIntelligence {
            source: IntelligenceSource::ProgramStatus,
            id: id.to_owned(),
            state,
            kind,
            progress,
            app: std::str::from_utf8(app).expect("ASCII name").to_owned(),
            app_inherited: false,
            title: display_text(title),
            message: display_text(message),
            context_id: self.state.contexts.last().map(|context| context.id.clone()),
        };
        if let Some(index) = self
            .state
            .programs
            .iter()
            .position(|item| item.id == record.id)
        {
            self.state.programs.remove(index);
        } else if self.state.programs.len() == PROGRAM_LIMIT {
            self.state.programs.remove(0);
        }
        self.state.programs.push(record);
        true
    }

    pub(super) fn retain_programs(
        &mut self,
        mut keep: impl FnMut(&ProgramIntelligence) -> bool,
    ) -> bool {
        let before = self.state.programs.len();
        self.state.programs.retain(|record| keep(record));
        self.state.programs.len() != before
    }

    pub(super) fn clear_context_programs(&mut self) -> bool {
        let active = self
            .state
            .contexts
            .last()
            .map(|context| context.id.as_str());
        let before = self.state.programs.len();
        self.state
            .programs
            .retain(|record| finished(record) || record.context_id.as_deref() != active);
        self.state.programs.len() != before
    }

    pub(super) fn prune_context_programs(&mut self) -> bool {
        let contexts = &self.state.contexts;
        let before = self.state.programs.len();
        self.state.programs.retain(|record| {
            finished(record)
                || record
                    .context_id
                    .as_ref()
                    .is_none_or(|id| contexts.iter().any(|context| context.id == *id))
        });
        self.state.programs.len() != before
    }
}

fn finished(record: &ProgramIntelligence) -> bool {
    matches!(record.state, ProgramState::Done | ProgramState::Error)
}
