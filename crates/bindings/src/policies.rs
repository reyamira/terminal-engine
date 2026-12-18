//! Independent host policies for local sessions. Resource budgets never grant access.
use crate::{Result, local::invalid};
use std::{num::NonZeroUsize, time::Duration};
use terminal_engine::{SessionOptions, automation::owner::OwnerConfig};

pub use terminal_engine::{ReplyPolicy, SemanticCapture};

#[uniffi::remote(Enum)]
pub enum SemanticCapture {
    Disabled,
    Metadata,
    Full,
}

#[uniffi::remote(Enum)]
pub enum ReplyPolicy {
    Native,
    HostManaged,
    Disabled,
}

/// Full semantic payloads require a separate host consent flag.
#[derive(Clone, Debug, uniffi::Record)]
pub struct TerminalSettings {
    pub semantic_capture: SemanticCapture,
    pub reply_policy: ReplyPolicy,
    #[uniffi(default = true)]
    pub title_report_enabled: bool,
    #[uniffi(default = false)]
    pub clipboard_read: bool,
    #[uniffi(default = false)]
    pub clipboard_write: bool,
    #[uniffi(default = 67108864)]
    pub clipboard_write_max_bytes: u64,
    #[uniffi(default = false)]
    pub full_capture_consent: bool,
    /// None preserves the session's native default. Zero disables images.
    #[uniffi(default = None)]
    pub image_storage_limit: Option<u64>,
    #[uniffi(default = false)]
    pub image_file_access: bool,
    #[uniffi(default = false)]
    pub image_temp_file_access: bool,
    #[uniffi(default = false)]
    pub image_shared_memory_access: bool,
}

impl TerminalSettings {
    pub(super) fn apply(&self, options: &mut SessionOptions) -> Result<()> {
        if self.semantic_capture == SemanticCapture::Full && !self.full_capture_consent {
            return Err(invalid(
                "full semantic capture requires full_capture_consent",
            ));
        }
        options.semantic_capture = self.semantic_capture;
        options.reply_policy = self.reply_policy;
        options.title_report_enabled = self.title_report_enabled;
        options.clipboard_read = self.clipboard_read;
        options.clipboard_write = self.clipboard_write;
        options.clipboard_write_max_bytes = size(self.clipboard_write_max_bytes)?;
        if let Some(limit) = self.image_storage_limit {
            options.image_storage_limit = limit;
        }
        options.image_file_access = self.image_file_access;
        options.image_temp_file_access = self.image_temp_file_access;
        options.image_shared_memory_access = self.image_shared_memory_access;
        Ok(())
    }

    pub(super) fn effective(
        policy: terminal_engine::TerminalPolicy,
        full_capture_consent: bool,
    ) -> Self {
        Self {
            semantic_capture: policy.semantic_capture,
            reply_policy: policy.reply_policy,
            title_report_enabled: policy.title_report_enabled,
            clipboard_read: policy.clipboard.read,
            clipboard_write: policy.clipboard.write,
            clipboard_write_max_bytes: policy.clipboard.write_max_bytes as u64,
            full_capture_consent,
            image_storage_limit: policy.images.storage_limit,
            image_file_access: policy.images.file_access,
            image_temp_file_access: policy.images.temp_file_access,
            image_shared_memory_access: policy.images.shared_memory_access,
        }
    }
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            image_storage_limit: None,
            ..Self::effective(SessionOptions::default().terminal_policy(), false)
        }
    }
}

/// Metadata retention capacities. Zero disables retained entries, not live evidence.
#[derive(Clone, Debug, uniffi::Record)]
pub struct RetentionSettings {
    #[uniffi(default = 256)]
    pub command_capacity: u64,
    #[uniffi(default = 256)]
    pub prompt_capacity: u64,
    #[uniffi(default = 256)]
    pub signal_capacity: u64,
    #[uniffi(default = 0)]
    pub timeline_capacity: u64,
}

impl RetentionSettings {
    pub(super) fn native(&self) -> Result<terminal_engine::IntelligenceRetention> {
        Ok(terminal_engine::IntelligenceRetention {
            command_capacity: size(self.command_capacity)?,
            prompt_capacity: size(self.prompt_capacity)?,
            signal_capacity: size(self.signal_capacity)?,
            timeline_capacity: size(self.timeline_capacity)?,
        })
    }
}

impl From<terminal_engine::IntelligenceRetention> for RetentionSettings {
    fn from(value: terminal_engine::IntelligenceRetention) -> Self {
        Self {
            command_capacity: value.command_capacity as u64,
            prompt_capacity: value.prompt_capacity as u64,
            signal_capacity: value.signal_capacity as u64,
            timeline_capacity: value.timeline_capacity as u64,
        }
    }
}
impl Default for RetentionSettings {
    fn default() -> Self {
        terminal_engine::IntelligenceRetention::default().into()
    }
}

/// Mailbox admission and per-turn scheduling. Zero capacities are invalid.
#[derive(Clone, Debug, uniffi::Record)]
pub struct OwnerSettings {
    #[uniffi(default = 256)]
    pub mailbox_capacity: u64,
    #[uniffi(default = 64)]
    pub requests_per_turn: u64,
    #[uniffi(default = 2)]
    pub request_time_budget_ms: u64,
}

impl OwnerSettings {
    pub(super) fn native(&self) -> Result<OwnerConfig> {
        let mut config = OwnerConfig::default();
        config.mailbox_capacity = positive(self.mailbox_capacity)?;
        config.requests_per_turn = positive(self.requests_per_turn)?;
        config.request_time = Duration::from_millis(self.request_time_budget_ms);
        Ok(config)
    }
}

impl From<OwnerConfig> for OwnerSettings {
    fn from(value: OwnerConfig) -> Self {
        Self {
            mailbox_capacity: value.mailbox_capacity.get() as u64,
            requests_per_turn: value.requests_per_turn.get() as u64,
            request_time_budget_ms: value.request_time.as_millis() as u64,
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct EffectiveConfiguration {
    pub terminal: TerminalSettings,
    pub retention: RetentionSettings,
    pub owner: OwnerSettings,
    pub pending_operation_limit: u64,
}

impl Default for OwnerSettings {
    fn default() -> Self {
        OwnerConfig::default().into()
    }
}

pub(super) fn size(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|_| invalid("capacity exceeds this platform's address range"))
}

pub(super) fn positive(value: u64) -> Result<NonZeroUsize> {
    NonZeroUsize::new(size(value)?).ok_or_else(|| invalid("capacity must be positive"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_capture_consent_does_not_enable_clipboard_permissions() {
        let settings = TerminalSettings {
            semantic_capture: SemanticCapture::Full,
            full_capture_consent: true,
            clipboard_write_max_bytes: 128 * 1024 * 1024,
            ..TerminalSettings::default()
        };
        let mut options = SessionOptions::default();
        settings.apply(&mut options).unwrap();
        assert_eq!(options.semantic_capture, SemanticCapture::Full);
        assert!(!options.clipboard_read);
        assert!(!options.clipboard_write);
        assert_eq!(options.clipboard_write_max_bytes, 128 * 1024 * 1024);
    }

    #[test]
    fn image_budget_and_host_resource_grants_are_independent() {
        let mut options = SessionOptions::default();
        let default_limit = options.image_storage_limit;
        TerminalSettings::default().apply(&mut options).unwrap();
        assert_eq!(options.image_storage_limit, default_limit);
        let settings = TerminalSettings {
            image_storage_limit: Some(1024),
            ..TerminalSettings::default()
        };
        settings.apply(&mut options).unwrap();
        assert_eq!(options.image_storage_limit, 1024);
        assert!(!options.image_file_access);
        assert!(!options.image_temp_file_access);
        assert!(!options.image_shared_memory_access);

        let settings = TerminalSettings {
            image_file_access: true,
            image_temp_file_access: true,
            image_shared_memory_access: true,
            ..settings
        };
        settings.apply(&mut options).unwrap();
        let effective = TerminalSettings::effective(options.terminal_policy(), false);
        assert_eq!(effective.image_storage_limit, Some(1024));
        assert!(effective.image_file_access);
        assert!(effective.image_temp_file_access);
        assert!(effective.image_shared_memory_access);
        assert!(!effective.clipboard_read);
        assert!(!effective.clipboard_write);
    }
}
