use wgpu::{PresentMode, SurfaceCapabilities};

/// Presentation preferences for an application-owned surface. The host still
/// schedules redraws and validates surface compatibility before configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PresentationPolicy {
    /// Follow display pacing, replacing stale queued frames where supported.
    /// Unlike low latency, allow overlap between CPU and GPU work.
    Auto,
    /// Queue frames in order, synchronized to the display.
    #[default]
    Synchronized,
    /// Prefer the latest completed frame without tearing.
    LowLatency,
    /// Prefer immediate presentation, which may tear. Compositors can still pace output.
    Uncapped,
}

impl PresentationPolicy {
    /// Return the concrete mode for a compatible surface. Recheck after migration.
    pub fn select(self, capabilities: &SurfaceCapabilities) -> PresentMode {
        use PresentMode::{Fifo, Immediate, Mailbox};
        let modes = &capabilities.present_modes;
        match self {
            Self::Uncapped if modes.contains(&Immediate) => Immediate,
            Self::Auto | Self::Uncapped | Self::LowLatency if modes.contains(&Mailbox) => Mailbox,
            _ => Fifo,
        }
    }

    /// Hint for `SurfaceConfiguration::desired_maximum_frame_latency`.
    pub fn frame_latency(self) -> u32 {
        match self {
            Self::LowLatency => 1,
            Self::Auto | Self::Synchronized | Self::Uncapped => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PresentMode::{Fifo, Immediate, Mailbox};
    use PresentationPolicy::{Auto, LowLatency, Synchronized, Uncapped};

    #[test]
    fn only_uncapped_can_tear_and_missing_modes_fall_back() {
        let mut caps = SurfaceCapabilities::default();
        caps.present_modes = vec![Immediate, Mailbox, Fifo];
        assert_eq!(Auto.select(&caps), Mailbox);
        assert_eq!(Synchronized.select(&caps), Fifo);
        assert_eq!(LowLatency.select(&caps), Mailbox);
        assert_eq!(Uncapped.select(&caps), Immediate);
        caps.present_modes.remove(0);
        assert_eq!(Uncapped.select(&caps), Mailbox);
        caps.present_modes.remove(0);
        assert_eq!(Uncapped.select(&caps), Fifo);
        assert_eq!(Auto.select(&caps), Fifo);
        assert_eq!(LowLatency.select(&caps), Fifo);
    }
}
