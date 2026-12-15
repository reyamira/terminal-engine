use super::{GpuProducer, Pool, PoolState};
use crate::{GpuDmabufPool, GpuDmabufStats, Result};
use std::{
    collections::{BTreeMap, VecDeque},
    os::fd::{AsRawFd, RawFd},
};

impl GpuProducer {
    pub fn attach(&mut self, generation: u64, visible: bool) -> Result<()> {
        if self.pools.contains_key(&generation) {
            return Err("attachment pool generation already exists".into());
        }
        // Failed native retirement retains ownership and blocks allocation churn.
        if self.pools.values().any(|pool| pool.retired) {
            return Err("export suspended: native pool retirement failed".into());
        }
        let storage = GpuDmabufPool::new(
            &self.renderer,
            &self.node,
            self.options.concurrency + 2,
            self.options.byte_budget,
        )?;
        self.pools.insert(
            generation,
            Pool {
                storage,
                pending: VecDeque::new(),
                leases: BTreeMap::new(),
                retry: self.latest_view.is_some(),
                visible,
                retired: false,
                consumer_limit: u32::MAX,
            },
        );
        self.refresh_visibility();
        Ok(())
    }
    pub fn set_consumer_limit(&mut self, generation: u64, limit: u32) -> Result<()> {
        if limit == 0 {
            return Err("consumer texture limit must be positive".into());
        }
        self.pools
            .get_mut(&generation)
            .ok_or("unknown pool generation")?
            .consumer_limit = limit;
        Ok(())
    }
    pub fn set_visible(&mut self, generation: u64, visible: bool) -> Result<()> {
        let pool = self
            .pools
            .get_mut(&generation)
            .ok_or("unknown pool generation")?;
        if visible && !pool.visible {
            pool.retry = self.latest_view.is_some();
        }
        pool.visible = visible;
        self.refresh_visibility();
        Ok(())
    }
    fn refresh_visibility(&mut self) {
        self.renderer
            .set_visible(self.pools.values().any(|p| p.visible && !p.retired));
    }
    pub fn retire(&mut self, generation: u64) -> Result<()> {
        self.retire_storage(generation, |pool| pool.close().map_err(Into::into))
    }
    pub(super) fn retire_storage(
        &mut self,
        generation: u64,
        close: impl FnOnce(&mut GpuDmabufPool) -> Result<()>,
    ) -> Result<()> {
        let result = if let Some(pool) = self.pools.get_mut(&generation) {
            pool.retired = true;
            pool.visible = false;
            // Stop writes before dropping any uncertain consumer guard.
            close(&mut pool.storage)
        } else {
            Ok(())
        };
        self.refresh_visibility();
        result?;
        if self.pools.remove(&generation).is_some() {
            self.retirements += 1;
        }
        Ok(())
    }
    pub fn release(&mut self, generation: u64, sequence: u64) -> Result<()> {
        if let Some(pool) = self.pools.get_mut(&generation).filter(|p| !p.retired) {
            pool.leases
                .remove(&sequence)
                .ok_or("unknown frame release")?;
        }
        Ok(())
    }
    pub fn stats(&self, generation: u64) -> Option<GpuDmabufStats> {
        self.pools.get(&generation).map(|pool| pool.storage.stats())
    }
    pub fn refresh(&mut self, generation: u64) -> Result<()> {
        let pool = self
            .pools
            .get_mut(&generation)
            .filter(|pool| !pool.retired)
            .ok_or("unknown live pool generation")?;
        pool.retry = self.latest_view.is_some();
        Ok(())
    }
    pub fn pool_state(&self, generation: u64) -> Option<PoolState> {
        self.pools.get(&generation).map(|p| PoolState {
            generation,
            retired: p.retired,
            visible: p.visible,
            pending: p.pending.len(),
            inflight: p.leases.len(),
            retry_latest: p.retry,
        })
    }
    pub fn visible(&self) -> bool {
        self.pools.values().any(|p| p.visible && !p.retired)
    }
    pub fn retirements(&self) -> u64 {
        self.retirements
    }
    pub fn pool_states(&self) -> impl Iterator<Item = PoolState> + '_ {
        self.pools
            .keys()
            .map(|generation| self.pool_state(*generation).expect("registered pool"))
    }
    pub fn completion_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.pools
            .values()
            .filter(|pool| !pool.retired)
            .filter_map(|pool| {
                pool.pending
                    .front()
                    .map(|pending| pending.frame.completion_fd().as_raw_fd())
            })
    }
}
