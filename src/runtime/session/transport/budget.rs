use std::sync::{Arc, Mutex, Weak};

/// Admission ceilings. `None` is unlimited; zero disables new admission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TransportLimits {
    pub input_bytes: Option<u64>,
    pub input_spool_bytes: Option<u64>,
    pub output_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TransportUsage {
    pub input_bytes: u64,
    pub input_spool_bytes: u64,
    pub output_bytes: u64,
    pub rejected_submissions: u64,
}

#[cfg(feature = "pty")]
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct BudgetState {
    limits: TransportLimits,
    usage: TransportUsage,
    // Input admission and output capacity are independent readiness sources.
    wakes: [Arc<Vec<Weak<dyn Fn() + Send + Sync>>>; 2],
}

/// A shared aggregate budget. Clones account against the same ceilings.
#[derive(Clone, Default)]
pub struct TransportBudget(Arc<Mutex<BudgetState>>);

impl TransportBudget {
    pub fn new(limits: TransportLimits) -> Self {
        let budget = Self::default();
        budget.0.lock().unwrap().limits = limits;
        budget
    }

    pub fn limits(&self) -> TransportLimits {
        self.0.lock().unwrap().limits
    }

    /// Existing bytes remain admitted when a ceiling is lowered.
    pub fn set_limits(&self, limits: TransportLimits) {
        let wakes = {
            let mut state = self.0.lock().unwrap();
            state.limits = limits;
            state.wakes.clone()
        };
        for wake in wakes
            .iter()
            .flat_map(|group| group.iter())
            .filter_map(Weak::upgrade)
        {
            wake();
        }
    }

    pub fn diagnostics(&self) -> TransportUsage {
        self.0.lock().unwrap().usage
    }
}

#[cfg(feature = "pty")]
impl TransportBudget {
    pub(crate) fn register(&self, wake: &Wake, kind: Kind) {
        let mut state = self.0.lock().unwrap();
        let wakes = Arc::make_mut(&mut state.wakes[kind.wake_index()]);
        wakes.retain(|wake| wake.strong_count() != 0);
        if !wakes
            .iter()
            .any(|existing| existing.ptr_eq(&Arc::downgrade(wake)))
        {
            wakes.push(Arc::downgrade(wake));
        }
    }

    pub(crate) fn available(&self, kind: Kind) -> u64 {
        let state = self.0.lock().unwrap();
        let (used, limit) = values(state.usage, state.limits, kind);
        limit.unwrap_or(u64::MAX).saturating_sub(used)
    }

    pub(crate) fn reserve(&self, kind: Kind, bytes: u64) -> bool {
        let mut state = self.0.lock().unwrap();
        let (used, limit) = values(state.usage, state.limits, kind);
        if used
            .checked_add(bytes)
            .is_none_or(|next| next > limit.unwrap_or(u64::MAX))
        {
            state.usage.rejected_submissions = state.usage.rejected_submissions.saturating_add(1);
            return false;
        }
        *counter(&mut state.usage, kind) += bytes;
        true
    }

    pub(crate) fn release(&self, kind: Kind, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut state = self.0.lock().unwrap();
        *counter(&mut state.usage, kind) -= bytes;
    }

    pub(crate) fn notify(&self) {
        let wakes = self.0.lock().unwrap().wakes.clone();
        for wake in wakes
            .iter()
            .flat_map(|group| group.iter())
            .filter_map(Weak::upgrade)
        {
            wake();
        }
    }

    fn notify_kind(&self, kind: Kind) {
        let wakes = self.0.lock().unwrap().wakes[kind.wake_index()].clone();
        for wake in wakes.iter().filter_map(Weak::upgrade) {
            wake();
        }
    }

    pub(crate) fn same_account(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(feature = "pty")]
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Input,
    Spool,
    Output,
}

#[cfg(feature = "pty")]
impl Kind {
    fn wake_index(self) -> usize {
        match self {
            Self::Input | Self::Spool => 0,
            Self::Output => 1,
        }
    }
}

#[cfg(feature = "pty")]
fn values(usage: TransportUsage, limits: TransportLimits, kind: Kind) -> (u64, Option<u64>) {
    match kind {
        Kind::Input => (usage.input_bytes, limits.input_bytes),
        Kind::Spool => (usage.input_spool_bytes, limits.input_spool_bytes),
        Kind::Output => (usage.output_bytes, limits.output_bytes),
    }
}

#[cfg(feature = "pty")]
fn counter(usage: &mut TransportUsage, kind: Kind) -> &mut u64 {
    match kind {
        Kind::Input => &mut usage.input_bytes,
        Kind::Spool => &mut usage.input_spool_bytes,
        Kind::Output => &mut usage.output_bytes,
    }
}

/// One queue's admission account. Configuration stays under its queue lock.
#[cfg(feature = "pty")]
pub(crate) struct Account {
    pub(crate) local: TransportBudget,
    pub(crate) aggregate: Option<TransportBudget>,
}

#[cfg(feature = "pty")]
impl Default for Account {
    fn default() -> Self {
        Self {
            local: TransportBudget::default(),
            aggregate: None,
        }
    }
}

#[cfg(feature = "pty")]
impl Account {
    pub(crate) fn available(&self, kind: Kind) -> u64 {
        self.local.available(kind).min(
            self.aggregate
                .as_ref()
                .map_or(u64::MAX, |budget| budget.available(kind)),
        )
    }

    pub(crate) fn reserve(&self, kind: Kind, bytes: u64) -> bool {
        if !self.local.reserve(kind, bytes) {
            return false;
        }
        if let Some(budget) = &self.aggregate {
            if !budget.reserve(kind, bytes) {
                self.local.release(kind, bytes);
                return false;
            }
        }
        true
    }

    pub(crate) fn release(&self, kind: Kind, bytes: u64) {
        self.local.release(kind, bytes);
        if let Some(budget) = &self.aggregate {
            budget.release(kind, bytes);
        }
    }

    pub(crate) fn wakes(&self, kind: Kind) -> impl FnOnce() + use<> {
        let local = self.local.clone();
        let aggregate = self.aggregate.clone();
        move || {
            local.notify_kind(kind);
            if let Some(budget) = aggregate {
                budget.notify_kind(kind);
            }
        }
    }
}

#[cfg(all(test, feature = "pty"))]
mod tests;
