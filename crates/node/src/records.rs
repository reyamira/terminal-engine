use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::{collections::HashMap, sync::Arc};
use terminal_engine_bindings as binding;
use crate::policies::{OwnerSettings, RetentionSettings, TerminalSettings};

#[napi(object)]
pub struct SpawnOptions {
    pub program: String,
    pub arguments: Vec<String>,
    pub columns: u32,
    pub rows: u32,
    pub working_directory: Option<String>,
    pub environment: Option<HashMap<String, String>>,
    pub inherit_environment: bool,
    /// Zero disables raw event retention. Other values bound retained output bytes.
    pub output_limit: u32,
    pub terminal: Option<TerminalSettings>,
    pub retention: Option<RetentionSettings>,
    pub owner: Option<OwnerSettings>,
    pub pending_operation_limit: Option<BigInt>,
}

#[napi(object)]
pub struct RevisionGuard {
    pub frame: Option<BigInt>,
    pub output: Option<BigInt>,
    pub signal: Option<BigInt>,
}

pub(crate) fn counter(value: Option<BigInt>, name: &str) -> Result<Option<u64>> {
    value
        .map(|value| {
            let (negative, number, lossless) = value.get_u64();
            if negative || !lossless {
                return Err(crate::errors::invalid(format!(
                    "{name} must be an unsigned 64-bit BigInt"
                )));
            }
            Ok(number)
        })
        .transpose()
}

impl RevisionGuard {
    pub fn native(self) -> Result<binding::RevisionGuard> {
        Ok(binding::RevisionGuard {
            frame: counter(self.frame, "frame")?,
            output: counter(self.output, "output")?,
            signal: counter(self.signal, "signal")?,
        })
    }
}

#[napi(object)]
pub struct Observation {
    pub session_id: String,
    pub text: String,
    pub revision: BigInt,
    pub output_revision: BigInt,
    pub signal_revision: BigInt,
    pub columns: u32,
    pub rows: u32,
    pub alive: bool,
    pub output_drained: bool,
    pub exit_code: Option<i32>,
    pub synchronized_output: bool,
    pub synchronization_epoch: BigInt,
}

impl From<binding::Observation> for Observation {
    fn from(value: binding::Observation) -> Self {
        Self {
            session_id: value.session_id,
            text: value.text,
            revision: value.revision.into(),
            output_revision: value.output_revision.into(),
            signal_revision: value.signal_revision.into(),
            columns: value.columns,
            rows: value.rows,
            alive: value.alive,
            output_drained: value.output_drained,
            exit_code: value.exit_code,
            synchronized_output: value.synchronized_output,
            synchronization_epoch: value.synchronization_epoch.into(),
        }
    }
}

/// Admission evidence, not proof that the child processed the input.
#[napi]
pub struct InputReceipt {
    pub(crate) inner: Arc<binding::InputReceipt>,
}

#[napi]
impl InputReceipt {
    #[napi(getter)]
    pub fn session_id(&self) -> String {
        self.inner.session_id()
    }
    #[napi(getter)]
    pub fn start(&self) -> BigInt {
        self.inner.start().into()
    }
    #[napi(getter)]
    pub fn end(&self) -> BigInt {
        self.inner.end().into()
    }
}

#[napi(object)]
pub struct InputDelivery {
    pub accepted_bytes: BigInt,
    pub delivered_bytes: BigInt,
    pub state: String,
}

impl From<binding::InputDelivery> for InputDelivery {
    fn from(value: binding::InputDelivery) -> Self {
        Self {
            accepted_bytes: value.accepted_bytes.into(),
            delivered_bytes: value.delivered_bytes.into(),
            state: match value.state {
                binding::InputDeliveryState::Pending => "pending",
                binding::InputDeliveryState::Delivered => "delivered",
                binding::InputDeliveryState::Closed => "closed",
            }
            .into(),
        }
    }
}
