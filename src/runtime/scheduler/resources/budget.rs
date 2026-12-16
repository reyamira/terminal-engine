use super::{Entry, ManagedResources, ResourcePolicy, Scheduler};
use crate::session::resources::SessionResourceLimits;
use crate::{Result, SessionId};

impl ManagedResources {
    fn policy_limits(
        &self,
        policy: ResourcePolicy,
        pressure: super::HostMemoryPressure,
    ) -> SessionResourceLimits {
        let mut limits = self.requested;
        limits.scrollback_bytes = limits
            .scrollback_bytes
            .map(|n| pressure.scale(n as u64) as usize);
        limits.image_bytes_per_screen = pressure.scale(limits.image_bytes_per_screen);
        if !self.active {
            limits.scrollback_bytes =
                min_optional(limits.scrollback_bytes, policy.inactive_scrollback_bytes);
            limits.image_bytes_per_screen = limits
                .image_bytes_per_screen
                .min(policy.inactive_image_bytes_per_screen.unwrap_or(u64::MAX));
        }
        limits.output_buffer_bytes = if self.output_buffer_supported {
            match (limits.output_buffer_bytes, policy.output_buffer_bytes) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        } else {
            None
        };
        limits
    }
}

impl Scheduler {
    pub(in crate::runtime::scheduler) fn rebalance_session_resources(
        &mut self,
        id: SessionId,
    ) -> Result<()> {
        let policy = self.effective_resource_policy();
        let pressure = self.memory_pressure;
        let entry = self.sessions.get_mut(&id).unwrap();
        if !entry.queued {
            entry.queued = true;
            self.ready.push_back(id);
        }
        if policy.has_shared_budgets() {
            return self.rebalance_resources();
        }
        let limits = entry.resources.policy_limits(policy, pressure);
        let mut error = None;
        apply_limits(entry, id, limits, &mut self.ready, &mut error);
        error.map_or(Ok(()), Err)
    }

    pub(in crate::runtime::scheduler) fn rebalance_resources(&mut self) -> Result<()> {
        let policy = self.effective_resource_policy();
        let pressure = self.memory_pressure;
        if !policy.has_shared_budgets() {
            let mut first_error = None;
            for (&id, entry) in &mut self.sessions {
                let limits = entry.resources.policy_limits(policy, pressure);
                apply_limits(entry, id, limits, &mut self.ready, &mut first_error);
            }
            return first_error.map_or(Ok(()), Err);
        }
        let mut limits: Vec<_> = self
            .sessions
            .iter()
            .map(|(&id, entry)| (id, entry.resources.policy_limits(policy, pressure)))
            .collect();
        if let Some(budget) = policy.scrollback_bytes {
            distribute_budget(
                &mut limits,
                budget as u64,
                |limits| limits.scrollback_bytes.unwrap_or(usize::MAX) as u64,
                |limits, share| limits.scrollback_bytes = Some(share as usize),
            );
        }
        if let Some(budget) = policy.image_bytes {
            distribute_budget(
                &mut limits,
                budget / 2,
                |limits| limits.image_bytes_per_screen,
                |limits, share| limits.image_bytes_per_screen = share,
            );
        }
        let mut first_error = None;
        for (id, limits) in limits {
            let entry = self.sessions.get_mut(&id).unwrap();
            apply_limits(entry, id, limits, &mut self.ready, &mut first_error);
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn apply_limits(
    entry: &mut Entry,
    id: SessionId,
    limits: SessionResourceLimits,
    ready: &mut std::collections::VecDeque<SessionId>,
    first_error: &mut Option<crate::Error>,
) {
    if entry.resources.applied == limits && entry.resources.error.is_none() {
        return;
    }
    match entry.session.set_resource_limits(limits) {
        Ok(()) => {
            entry.resources.applied = limits;
            entry.resources.error = None;
        }
        Err(error) => {
            first_error.get_or_insert_with(|| error.clone());
            entry.resources.error = Some(error);
        }
    }
    if !entry.queued {
        entry.queued = true;
        ready.push_back(id);
    }
}

fn min_optional(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

// Max-min fair allocation respects smaller host allowances and redistributes unused capacity.
pub(super) fn distribute_budget(
    limits: &mut [(SessionId, SessionResourceLimits)],
    budget: u64,
    cap: impl Fn(&SessionResourceLimits) -> u64,
    assign: impl Fn(&mut SessionResourceLimits, u64),
) {
    // Session identity breaks ties so remainder allocation survives HashMap reordering.
    limits.sort_unstable_by_key(|(id, limits)| (cap(limits), *id));
    let mut remaining = budget;
    for position in 0..limits.len() {
        let count = (limits.len() - position) as u64;
        let share = remaining / count;
        let ceiling = cap(&limits[position].1);
        if ceiling <= share {
            assign(&mut limits[position].1, ceiling);
            remaining -= ceiling;
        } else {
            let remainder = remaining % count;
            for (offset, (_, limits)) in limits[position..].iter_mut().enumerate() {
                assign(limits, share + u64::from((offset as u64) < remainder));
            }
            break;
        }
    }
}
