//! Node policy records preserve omitted native defaults and exact u64 values.
use napi::bindgen_prelude::*;
use napi_derive::napi;
use terminal_engine_bindings as binding;

#[napi(object)]
pub struct TerminalSettings {
    pub semantic_capture: Option<String>,
    pub reply_policy: Option<String>,
    pub title_report_enabled: Option<bool>,
    pub clipboard_read: Option<bool>,
    pub clipboard_write: Option<bool>,
    pub clipboard_write_max_bytes: Option<BigInt>,
    pub full_capture_consent: Option<bool>,
    pub image_storage_limit: Option<BigInt>,
    pub image_file_access: Option<bool>,
    pub image_temp_file_access: Option<bool>,
    pub image_shared_memory_access: Option<bool>,
}

impl TerminalSettings {
    pub fn native(self) -> Result<binding::TerminalSettings> {
        let mut value = binding::TerminalSettings::default();
        if let Some(capture) = self.semantic_capture {
            value.semantic_capture = match capture.as_str() {
                "disabled" => binding::SemanticCapture::Disabled,
                "metadata" => binding::SemanticCapture::Metadata,
                "full" => binding::SemanticCapture::Full,
                _ => return Err(crate::errors::invalid("invalid semanticCapture policy")),
            };
        }
        if let Some(policy) = self.reply_policy {
            value.reply_policy = match policy.as_str() {
                "native" => binding::ReplyPolicy::Native,
                "host_managed" => binding::ReplyPolicy::HostManaged,
                "disabled" => binding::ReplyPolicy::Disabled,
                _ => return Err(crate::errors::invalid("invalid replyPolicy")),
            };
        }
        if let Some(enabled) = self.title_report_enabled {
            value.title_report_enabled = enabled;
        }
        if let Some(enabled) = self.clipboard_read {
            value.clipboard_read = enabled;
        }
        if let Some(enabled) = self.clipboard_write {
            value.clipboard_write = enabled;
        }
        if let Some(bytes) = crate::records::counter(self.clipboard_write_max_bytes, "clipboardWriteMaxBytes")? {
            value.clipboard_write_max_bytes = bytes;
        }
        if let Some(consent) = self.full_capture_consent {
            value.full_capture_consent = consent;
        }
        value.image_storage_limit =
            crate::records::counter(self.image_storage_limit, "imageStorageLimit")?;
        if let Some(allowed) = self.image_file_access {
            value.image_file_access = allowed;
        }
        if let Some(allowed) = self.image_temp_file_access {
            value.image_temp_file_access = allowed;
        }
        if let Some(allowed) = self.image_shared_memory_access {
            value.image_shared_memory_access = allowed;
        }
        Ok(value)
    }
}

impl From<binding::TerminalSettings> for TerminalSettings {
    fn from(value: binding::TerminalSettings) -> Self {
        Self {
            semantic_capture: Some(match value.semantic_capture {
                binding::SemanticCapture::Disabled => "disabled",
                binding::SemanticCapture::Metadata => "metadata",
                binding::SemanticCapture::Full => "full",
            }.into()),
            reply_policy: Some(match value.reply_policy {
                binding::ReplyPolicy::Native => "native",
                binding::ReplyPolicy::HostManaged => "host_managed",
                binding::ReplyPolicy::Disabled => "disabled",
            }.into()),
            title_report_enabled: Some(value.title_report_enabled),
            clipboard_read: Some(value.clipboard_read),
            clipboard_write: Some(value.clipboard_write),
            clipboard_write_max_bytes: Some(value.clipboard_write_max_bytes.into()),
            full_capture_consent: Some(value.full_capture_consent),
            image_storage_limit: value.image_storage_limit.map(Into::into),
            image_file_access: Some(value.image_file_access),
            image_temp_file_access: Some(value.image_temp_file_access),
            image_shared_memory_access: Some(value.image_shared_memory_access),
        }
    }
}

#[napi(object)]
pub struct RetentionSettings {
    pub command_capacity: Option<BigInt>,
    pub prompt_capacity: Option<BigInt>,
    pub signal_capacity: Option<BigInt>,
    pub timeline_capacity: Option<BigInt>,
}

impl RetentionSettings {
    pub fn native(self) -> Result<binding::RetentionSettings> {
        let mut value = binding::RetentionSettings::default();
        if let Some(capacity) = crate::records::counter(self.command_capacity, "commandCapacity")? {
            value.command_capacity = capacity;
        }
        if let Some(capacity) = crate::records::counter(self.prompt_capacity, "promptCapacity")? {
            value.prompt_capacity = capacity;
        }
        if let Some(capacity) = crate::records::counter(self.signal_capacity, "signalCapacity")? {
            value.signal_capacity = capacity;
        }
        if let Some(capacity) = crate::records::counter(self.timeline_capacity, "timelineCapacity")? {
            value.timeline_capacity = capacity;
        }
        Ok(value)
    }
}

impl From<binding::RetentionSettings> for RetentionSettings {
    fn from(value: binding::RetentionSettings) -> Self {
        Self {
            command_capacity: Some(value.command_capacity.into()),
            prompt_capacity: Some(value.prompt_capacity.into()),
            signal_capacity: Some(value.signal_capacity.into()),
            timeline_capacity: Some(value.timeline_capacity.into()),
        }
    }
}

#[napi(object)]
pub struct OwnerSettings {
    pub mailbox_capacity: Option<BigInt>,
    pub requests_per_turn: Option<BigInt>,
    pub request_time_budget_ms: Option<BigInt>,
}

impl OwnerSettings {
    pub fn native(self) -> Result<binding::OwnerSettings> {
        let mut value = binding::OwnerSettings::default();
        if let Some(capacity) = crate::records::counter(self.mailbox_capacity, "mailboxCapacity")? {
            value.mailbox_capacity = capacity;
        }
        if let Some(budget) = crate::records::counter(self.requests_per_turn, "requestsPerTurn")? {
            value.requests_per_turn = budget;
        }
        if let Some(budget) = crate::records::counter(self.request_time_budget_ms, "requestTimeBudgetMs")? {
            value.request_time_budget_ms = budget;
        }
        Ok(value)
    }
}

impl From<binding::OwnerSettings> for OwnerSettings {
    fn from(value: binding::OwnerSettings) -> Self {
        Self {
            mailbox_capacity: Some(value.mailbox_capacity.into()),
            requests_per_turn: Some(value.requests_per_turn.into()),
            request_time_budget_ms: Some(value.request_time_budget_ms.into()),
        }
    }
}

#[napi(object)]
pub struct EffectiveConfiguration {
    pub terminal: TerminalSettings,
    pub retention: RetentionSettings,
    pub owner: OwnerSettings,
    pub pending_operation_limit: BigInt,
}

impl From<binding::EffectiveConfiguration> for EffectiveConfiguration {
    fn from(value: binding::EffectiveConfiguration) -> Self {
        Self {
            terminal: value.terminal.into(),
            retention: value.retention.into(),
            owner: value.owner.into(),
            pending_operation_limit: value.pending_operation_limit.into(),
        }
    }
}
