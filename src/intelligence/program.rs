use super::{
    Event, Intelligence, IntelligenceSource, ProgramIntelligence, ProgramState, display_text,
};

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
        if let Some(parent) = programs
            .iter()
            .find(|item| item.id == ancestor && !item.app.is_empty())
        {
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
        };
        if let Some(index) = self
            .state
            .programs
            .iter()
            .position(|item| item.id == record.id)
        {
            self.state.programs.remove(index);
            self.program_contexts.remove(index);
        } else if self.state.programs.len() == PROGRAM_LIMIT {
            self.state.programs.remove(0);
            self.program_contexts.remove(0);
        }
        self.state.programs.push(record);
        self.program_contexts
            .push(self.state.contexts.last().map(|context| context.id.clone()));
        true
    }

    pub(super) fn retain_programs(
        &mut self,
        mut keep: impl FnMut(&ProgramIntelligence) -> bool,
    ) -> bool {
        retain(
            &mut self.state.programs,
            &mut self.program_contexts,
            |record, _| keep(record),
        )
    }

    pub(super) fn clear_context_programs(&mut self) -> bool {
        let active = self
            .state
            .contexts
            .last()
            .map(|context| context.id.as_str());
        retain(
            &mut self.state.programs,
            &mut self.program_contexts,
            |record, scope| finished(record) || scope != active,
        )
    }

    pub(super) fn prune_context_programs(&mut self) -> bool {
        let contexts = &self.state.contexts;
        retain(
            &mut self.state.programs,
            &mut self.program_contexts,
            |record, scope| {
                finished(record)
                    || scope.is_none_or(|id| contexts.iter().any(|context| context.id == id))
            },
        )
    }
}

fn finished(record: &ProgramIntelligence) -> bool {
    matches!(record.state, ProgramState::Done | ProgramState::Error)
}

fn retain(
    programs: &mut Vec<ProgramIntelligence>,
    contexts: &mut Vec<Option<String>>,
    mut keep: impl FnMut(&ProgramIntelligence, Option<&str>) -> bool,
) -> bool {
    debug_assert_eq!(programs.len(), contexts.len());
    let before = programs.len();
    let mut index = 0;
    let mut retained = 0;
    programs.retain(|record| {
        let keep = keep(record, contexts[index].as_deref());
        if keep {
            contexts.swap(retained, index);
            retained += 1;
        }
        index += 1;
        keep
    });
    contexts.truncate(retained);
    programs.len() != before
}
