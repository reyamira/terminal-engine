use std::collections::{BTreeMap, BTreeSet};

use super::{CheckpointDescriptor, CheckpointDigest, Error, ErrorKind, Result, delta_error};

/// Hard catalog budgets. Required bases may be older than `max_age_ms`.
#[derive(Clone, Debug)]
pub struct Retention {
    pub max_checkpoints: usize,
    pub max_encoded_bytes: u64,
    pub max_age_ms: Option<u64>,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_checkpoints: 32,
            max_encoded_bytes: 512 * 1024 * 1024,
            max_age_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPlan {
    pub keep: Vec<CheckpointDigest>,
    pub remove: Vec<CheckpointDigest>,
}

impl Retention {
    /// Prefer newer recoverable checkpoints and retain their full dependency closure.
    /// If a complete chain cannot fit, skip it. This can select an empty catalog.
    /// The host applies removals only after its catalog update is durable.
    pub fn plan(
        &self,
        catalog: &[CheckpointDescriptor],
        now_unix_ms: u64,
    ) -> Result<RetentionPlan> {
        let mut indices = BTreeMap::new();
        for (index, checkpoint) in catalog.iter().enumerate() {
            if indices.insert(checkpoint.digest, index).is_some() {
                return Err(Error::new(
                    ErrorKind::InvalidEnvelope,
                    "duplicate checkpoint in retention catalog",
                ));
            }
        }
        let mut keep = BTreeSet::new();
        let mut used_bytes = 0u64;
        for index in (0..catalog.len()).rev() {
            if keep.contains(&index) {
                continue;
            }
            if self.max_age_ms.is_some_and(|age| {
                now_unix_ms.saturating_sub(catalog[index].captured_at_unix_ms) > age
            }) {
                continue;
            }
            let mut additions = Vec::new();
            let mut next = index;
            let mut complete = true;
            loop {
                if keep.contains(&next) {
                    break;
                }
                additions.push(next);
                let Some(base) = catalog[next].base else {
                    if catalog[next].depth != 0 {
                        return Err(delta_error("full catalog entry has nonzero depth"));
                    }
                    break;
                };
                let Some(&parent) = indices.get(&base) else {
                    complete = false;
                    break;
                };
                if parent >= next
                    || catalog[parent].source_session_id != catalog[next].source_session_id
                    || catalog[parent].depth.checked_add(1) != Some(catalog[next].depth)
                {
                    return Err(delta_error(
                        "retention dependencies are not an ordered session chain",
                    ));
                }
                next = parent;
            }
            if !complete || additions.len() > self.max_checkpoints.saturating_sub(keep.len()) {
                continue;
            }
            let Some(additional_bytes) = additions.iter().try_fold(0u64, |total, &i| {
                total.checked_add(catalog[i].encoded_bytes)
            }) else {
                continue;
            };
            let Some(total) = used_bytes.checked_add(additional_bytes) else {
                continue;
            };
            if total > self.max_encoded_bytes {
                continue;
            }
            used_bytes = total;
            keep.extend(additions);
        }
        let mut plan = RetentionPlan {
            keep: Vec::new(),
            remove: Vec::new(),
        };
        for (index, checkpoint) in catalog.iter().enumerate() {
            if keep.contains(&index) {
                plan.keep.push(checkpoint.digest);
            } else {
                plan.remove.push(checkpoint.digest);
            }
        }
        Ok(plan)
    }
}
