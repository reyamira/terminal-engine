use super::Session;
use crate::{Result, automation::SynchronizationState};

impl Session {
    /// Observe native DEC synchronized output without releasing or changing it.
    pub fn synchronized_output(&self) -> Result<SynchronizationState> {
        let hold = self.terminal.render_hold();
        Ok(SynchronizationState {
            active: self.terminal.mode(libghostty_vt::mode::Mode::SYNC_OUTPUT)?,
            epoch: hold.epoch,
            started: hold.started,
        })
    }

    pub(crate) fn geometry(&self) -> (u32, u32) {
        (self.columns, self.rows)
    }

    pub(crate) fn automation_exit_processed(&self) -> bool {
        self.exit_code.is_some()
    }
}
