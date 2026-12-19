use serde::{Deserialize, Serialize};

/// No configured Kitty image budget. Native storage uses the platform's
/// largest `usize` limit and still allocates only as images arrive.
pub const DEFAULT_IMAGE_STORAGE_LIMIT: u64 = u64::MAX;

/// Opt-in decoded image budget, calculated from RGBA viewport size and memory.
///
/// The default retains eight viewport-sized images, with a normal 16 MiB floor
/// and a hard 256 MiB ceiling per screen. Known memory resources further limit
/// each screen to 1/32 of the supplied bytes, even below the normal floor.
/// Primary and alternate screens can each consume the resulting budget.
///
/// This is a pure calculation. Hosts supply current viewport pixels and their
/// usable memory resource limit, accounting for container limits or pressure.
/// `None` uses only the viewport and absolute bounds. Recalculate when needed;
/// this policy does not monitor resources or change an existing session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct AdaptiveImageBudget {
    pub min_bytes_per_screen: u64,
    pub max_bytes_per_screen: u64,
    pub viewport_copies: u32,
}

impl Default for AdaptiveImageBudget {
    fn default() -> Self {
        Self {
            min_bytes_per_screen: 16 * 1024 * 1024,
            max_bytes_per_screen: 256 * 1024 * 1024,
            viewport_copies: 8,
        }
    }
}

impl AdaptiveImageBudget {
    /// Calculate decoded bytes per screen without allocating image storage.
    /// A zero memory resource disables images; the maximum always wins over
    /// the minimum when the configured bounds conflict.
    pub fn storage_limit(self, viewport_pixels: (u32, u32), memory_bytes: Option<u64>) -> u64 {
        let viewport_bytes = u64::from(viewport_pixels.0)
            .saturating_mul(u64::from(viewport_pixels.1))
            .saturating_mul(4)
            .saturating_mul(u64::from(self.viewport_copies));
        let limit = viewport_bytes
            .max(self.min_bytes_per_screen)
            .min(self.max_bytes_per_screen);
        memory_bytes.map_or(limit, |bytes| limit.min(bytes / 32))
    }
}

/// Application grants for Kitty images. Host resources are denied by default.
///
/// Apply this builder with [`super::SessionOptions::with_image_policy`]. The
/// session stores only the existing image options, not a second policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ImagePolicy {
    pub storage_limit: Option<u64>,
    pub file_access: bool,
    pub temp_file_access: bool,
    pub shared_memory_access: bool,
}

impl ImagePolicy {
    /// Limit decoded image bytes per screen. Zero disables the protocol.
    #[must_use]
    pub fn with_storage_limit(mut self, bytes_per_screen: u64) -> Self {
        self.storage_limit = Some(bytes_per_screen);
        self
    }

    /// Opt into a calculated budget only when no storage limit is specified.
    /// Explicit limits, including zero and unlimited, take precedence.
    #[must_use]
    pub fn with_adaptive_storage_limit(
        mut self,
        budget: AdaptiveImageBudget,
        viewport_pixels: (u32, u32),
        memory_bytes: Option<u64>,
    ) -> Self {
        if self.storage_limit.is_none() {
            self.storage_limit = Some(budget.storage_limit(viewport_pixels, memory_bytes));
        }
        self
    }

    /// Permit image reads from host files under the engine's account.
    #[must_use]
    pub fn with_file_access(mut self, allowed: bool) -> Self {
        self.file_access = allowed;
        self
    }

    /// Permit image reads and deletion of validated temporary image files.
    #[must_use]
    pub fn with_temp_file_access(mut self, allowed: bool) -> Self {
        self.temp_file_access = allowed;
        self
    }

    /// Permit image reads and unlinking of named host shared-memory objects.
    #[must_use]
    pub fn with_shared_memory_access(mut self, allowed: bool) -> Self {
        self.shared_memory_access = allowed;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionOptions;

    #[test]
    fn adaptive_budget_tracks_viewport_and_caps_known_memory() {
        let budget = AdaptiveImageBudget::default();
        let hd = budget.storage_limit((1920, 1080), None);
        let ultra_hd = budget.storage_limit((3840, 2160), None);
        assert_eq!(hd, 1920 * 1080 * 4 * 8);
        assert_eq!(ultra_hd, hd * 4);
        assert_eq!(budget.storage_limit((800, 480), None), 16 * 1024 * 1024);
        assert_eq!(budget.storage_limit((7680, 4320), None), 256 * 1024 * 1024);
        assert_eq!(
            budget.storage_limit((3840, 2160), Some(1024 * 1024 * 1024)),
            32 * 1024 * 1024
        );
        assert_eq!(
            budget.storage_limit((800, 480), Some(128 * 1024 * 1024)),
            4 * 1024 * 1024
        );
        assert_eq!(budget.storage_limit((1920, 1080), Some(0)), 0);
    }

    #[test]
    fn adaptive_budget_enforces_bounds_for_extreme_inputs() {
        let budget = AdaptiveImageBudget::default();
        assert_eq!(
            budget.storage_limit((u32::MAX, u32::MAX), Some(u64::MAX)),
            budget.max_bytes_per_screen
        );
        assert_eq!(
            budget.storage_limit((0, u32::MAX), None),
            budget.min_bytes_per_screen
        );
        let conflicting_bounds = AdaptiveImageBudget {
            min_bytes_per_screen: 4096,
            max_bytes_per_screen: 1024,
            viewport_copies: u32::MAX,
        };
        assert_eq!(
            conflicting_bounds.storage_limit((u32::MAX, u32::MAX), None),
            1024
        );
    }

    #[test]
    fn adaptive_policy_preserves_explicit_limits_and_grants() {
        let budget = AdaptiveImageBudget::default();
        for limit in [0, 8192, u64::MAX] {
            let policy = ImagePolicy::default()
                .with_storage_limit(limit)
                .with_file_access(true)
                .with_temp_file_access(true)
                .with_shared_memory_access(true)
                .with_adaptive_storage_limit(budget, (1920, 1080), Some(0));
            let options = SessionOptions::default().with_image_policy(policy);
            assert_eq!(options.image_storage_limit, limit);
            assert!(options.image_file_access);
            assert!(options.image_temp_file_access);
            assert!(options.image_shared_memory_access);
        }
        let policy = ImagePolicy::default().with_adaptive_storage_limit(budget, (1920, 1080), None);
        let options = SessionOptions::default().with_image_policy(policy);
        assert_eq!(options.image_storage_limit, 1920 * 1080 * 4 * 8);
        assert!(!options.image_file_access);
        assert!(!options.image_temp_file_access);
        assert!(!options.image_shared_memory_access);
        assert_eq!(policy.with_storage_limit(1234).storage_limit, Some(1234));
    }
}
