//! Explicit transport admission and byte-delivery boundaries.
mod budget;
use super::Session;
use crate::{Result, SessionId};
#[cfg(feature = "pty")]
pub(crate) use budget::{Account, Kind, Wake};
pub use budget::{TransportBudget, TransportLimits, TransportUsage};
use std::io::Read;

/// A session-local admitted byte range, not an authorization capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputReceipt {
    pub session_id: SessionId,
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InputDeliveryState {
    Pending,
    Delivered,
    Closed,
}

/// Delivery means the OS accepted bytes, not that the child processed them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputDelivery {
    pub accepted_bytes: u64,
    pub delivered_bytes: u64,
    pub state: InputDeliveryState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputBarrier {
    pub session_id: SessionId,
    pub received_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportDiagnostics {
    pub usage: TransportUsage,
    pub limits: TransportLimits,
    pub aggregate_limits: Option<TransportLimits>,
    pub aggregate_usage: Option<TransportUsage>,
    pub accepted_input_bytes: u64,
    pub delivered_input_bytes: u64,
    pub input_closed: bool,
    pub received_output_bytes: u64,
    pub applied_output_bytes: u64,
}

fn unsupported() -> crate::Error {
    crate::Error::new(
        crate::ErrorKind::Unsupported,
        "operation requires an owned PTY transport",
    )
}

#[cfg(feature = "pty")]
pub(crate) fn input_error(error: std::io::Error) -> crate::Error {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        crate::Error::new(crate::ErrorKind::LimitExceeded, error.to_string())
    } else {
        error.into()
    }
}

impl Session {
    /// Reject an entire input submission when it exceeds available capacity.
    /// Lowered output ceilings pause reads without discarding queued output.
    pub fn set_transport_limits(&mut self, limits: TransportLimits) -> Result<()> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            pty.set_transport_limits(limits);
            return Ok(());
        }
        let _ = limits;
        Err(unsupported())
    }

    /// Replace a shared budget only while input is idle. Existing output is charged atomically.
    pub fn set_transport_budget(&mut self, budget: TransportBudget) -> Result<()> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return pty.set_transport_budget(budget).map_err(input_error);
        }
        let _ = budget;
        Err(unsupported())
    }

    pub fn transport_diagnostics(&self) -> Result<TransportDiagnostics> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            return Ok(pty.transport_diagnostics());
        }
        Err(unsupported())
    }

    /// Admit literal input once, retaining host-attached transport behavior.
    /// Attached input has no owned-transport delivery receipt.
    pub fn send_tracked(&mut self, bytes: &[u8]) -> Result<Option<InputReceipt>> {
        #[cfg(feature = "pty")]
        if self.pty.is_some() {
            return self.send_with_receipt(bytes).map(Some);
        }
        self.send(bytes).map(|()| None)
    }

    pub(in crate::session) fn submit_tracked(&self, bytes: &[u8]) -> Result<Option<InputReceipt>> {
        self.check_reply()?;
        self.outbound.submit_tracked(bytes).map(|range| {
            range.map(|(start, end)| InputReceipt {
                session_id: self.id,
                start,
                end,
            })
        })
    }

    /// A successful receipt proves queue admission only. Never retry closed input.
    /// Post-admission display or capture errors remain available through `finish_tick`.
    pub fn send_with_receipt(&mut self, bytes: &[u8]) -> Result<InputReceipt> {
        #[cfg(feature = "pty")]
        if self.pty.is_some() {
            let receipt = self
                .submit_tracked(bytes)?
                .expect("owned transport receipt");
            self.observe_raw_input(bytes);
            self.complete_receipt_input(!bytes.is_empty());
            return Ok(receipt);
        }
        let _ = bytes;
        Err(unsupported())
    }

    /// Stage a stream atomically. Reader or capacity failure admits no prefix.
    pub fn send_reader_with_receipt(&mut self, reader: &mut impl Read) -> Result<InputReceipt> {
        #[cfg(feature = "pty")]
        if let Some(pty) = &self.pty {
            self.outbound.live()?;
            self.check_reply()?;
            let (start, end) = pty
                .input
                .submit_reader_receipt_observed(reader, |reader| self.observe_raw_reader(reader))
                .map_err(input_error)?;
            self.complete_receipt_input(start != end);
            return Ok(InputReceipt {
                session_id: self.id,
                start,
                end,
            });
        }
        let _ = reader;
        Err(unsupported())
    }

    #[cfg(feature = "pty")]
    fn complete_receipt_input(&mut self, nonempty: bool) {
        if let Err(error) = self.finish_raw_input(nonempty) {
            self.effects.borrow_mut().reply_error = Some(error);
        }
    }

    pub fn input_delivery(&self, receipt: InputReceipt) -> Result<InputDelivery> {
        if receipt.session_id != self.id || receipt.end < receipt.start {
            return Err(crate::Error::invalid(
                "input receipt belongs to another session or is invalid",
            ));
        }
        let diagnostics = self.transport_diagnostics()?;
        if receipt.end > diagnostics.accepted_input_bytes {
            return Err(crate::Error::invalid(
                "input receipt exceeds admitted input",
            ));
        }
        let accepted_bytes = receipt.end - receipt.start;
        let delivered_bytes = diagnostics
            .delivered_input_bytes
            .saturating_sub(receipt.start)
            .min(accepted_bytes);
        let state = if delivered_bytes == accepted_bytes {
            InputDeliveryState::Delivered
        } else if diagnostics.input_closed {
            InputDeliveryState::Closed
        } else {
            InputDeliveryState::Pending
        };
        Ok(InputDelivery {
            accepted_bytes,
            delivered_bytes,
            state,
        })
    }

    /// Capture only output already read from the transport, never future output.
    pub fn capture_output_barrier(&self) -> OutputBarrier {
        let received_bytes = self.effects.borrow().applied_bytes;
        #[cfg(feature = "pty")]
        let received_bytes = self
            .pty
            .as_ref()
            .map_or(received_bytes, |pty| pty.received_output_bytes());
        OutputBarrier {
            session_id: self.id,
            received_bytes,
        }
    }

    /// True means the parser applied every byte in the captured boundary.
    pub fn output_barrier_reached(&self, barrier: OutputBarrier) -> Result<bool> {
        if barrier.session_id != self.id {
            return Err(crate::Error::invalid(
                "output barrier belongs to another session",
            ));
        }
        let applied_bytes = self.effects.borrow().applied_bytes;
        #[cfg(feature = "pty")]
        let applied_bytes = self
            .pty
            .as_ref()
            .map_or(applied_bytes, |pty| pty.applied_output_bytes());
        Ok(applied_bytes >= barrier.received_bytes)
    }
}

#[cfg(test)]
mod tests;
