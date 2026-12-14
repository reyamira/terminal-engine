use crate::{Intelligence, IntelligenceSource, ProgramIntelligence, display_text};

/// Upper bound on current program records, including the root.
pub const PROGRAM_LIMIT: usize = 256;

fn valid_name(name: &[u8]) -> bool {
    (1..=32).contains(&name.len())
        && name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

// Reject malformed keys instead of sanitizing two distinct identities into one.
fn program_id(bytes: &[u8]) -> Option<&str> {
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
        })
    }

    pub(super) fn program(&mut self, event: crate::Event<'_>) -> bool {
        let crate::Event::Program {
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
        if !app.is_empty() && !valid_name(app) {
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
        let changed = if let Some(index) = self
            .state
            .programs
            .iter()
            .position(|item| item.id == record.id)
        {
            let previous = self.state.programs.remove(index);
            previous != record
        } else {
            if self.state.programs.len() == PROGRAM_LIMIT {
                self.state.programs.remove(0);
            }
            true
        };
        self.state.programs.push(record);
        changed
    }

    pub(super) fn retain_programs(
        &mut self,
        keep: impl FnMut(&ProgramIntelligence) -> bool,
    ) -> bool {
        let before = self.state.programs.len();
        self.state.programs.retain(keep);
        before != self.state.programs.len()
    }
}
