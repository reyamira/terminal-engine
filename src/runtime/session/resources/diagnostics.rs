use crate::{
    Session, SessionMode, ShellPhase, SignalCapabilities, TransportLimits, TransportUsage,
};
use serde::{Deserialize, Serialize};

/// Instantaneous work visible to the owner, not an inference about what the
/// child is doing. A silent process can be busy or waiting for user input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionWork {
    Replay,
    Complete,
    Draining,
    OutputBackpressure,
    ParsingPending,
    InputPending,
    AwaitingActivity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkerKind {
    Dedicated,
    Shared,
}

/// Counters for this session only. Do not reveal other sessions' byte totals
/// through a shared transport budget.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PtyDiagnostics {
    pub worker: Option<WorkerKind>,
    pub usage: TransportUsage,
    pub limits: TransportLimits,
    pub input_closed: bool,
    pub accepted_input_bytes: u64,
    pub delivered_input_bytes: u64,
    pub output_backpressured: bool,
    pub backpressure_events: u64,
    pub queued_output_bytes: usize,
}

/// Content-free and identifier-free. This snapshot performs no OS process
/// query and never captures terminal contents, paths, titles or input bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionDiagnostics {
    pub mode: SessionMode,
    pub work: SessionWork,
    pub exited: bool,
    pub output_drained: bool,
    pub synchronized_output: bool,
    pub revision: u64,
    pub output_revision: u64,
    pub signal_revision: u64,
    pub protocols: SignalCapabilities,
    pub shell_phase: Option<ShellPhase>,
    pub pty: Option<PtyDiagnostics>,
}

impl Session {
    /// Structured content-free resource and IO metrics. Walks native memory on
    /// demand without parsing, rendering, decompressing or querying OS processes.
    pub fn metrics(&self) -> crate::Result<crate::observability::SessionMetrics> {
        let state = self.diagnostics();
        Ok(crate::observability::SessionMetrics {
            io: crate::observability::IoMetrics::new(self.throughput(), &state),
            resources: self.memory_usage()?.into(),
            state,
        })
    }

    /// What is waiting at the engine boundary, without serving a tick or
    /// inspecting foreground process details. No report proves execution.
    pub fn diagnostics(&self) -> SessionDiagnostics {
        #[cfg(feature = "pty")]
        let pty = self.pty.as_ref().map(|owner| {
            let transport = owner.transport_diagnostics();
            let output = owner.output_stats();
            PtyDiagnostics {
                worker: owner.worker_kind(),
                usage: transport.usage,
                limits: transport.limits,
                input_closed: transport.input_closed,
                accepted_input_bytes: transport.accepted_input_bytes,
                delivered_input_bytes: transport.delivered_input_bytes,
                output_backpressured: output.backpressured,
                backpressure_events: output.backpressure_events,
                queued_output_bytes: output.queued_bytes,
            }
        });
        #[cfg(not(feature = "pty"))]
        let pty: Option<PtyDiagnostics> = None;
        let mode = self.mode();
        let exited = self.termination().is_some();
        let output_drained = self.output_drained();
        let work = match &pty {
            _ if mode == SessionMode::Replay => SessionWork::Replay,
            _ if exited && output_drained => SessionWork::Complete,
            Some(d) if d.output_backpressured => SessionWork::OutputBackpressure,
            _ if exited => SessionWork::Draining,
            Some(d) if d.queued_output_bytes != 0 => SessionWork::ParsingPending,
            Some(d) if !d.input_closed && d.delivered_input_bytes < d.accepted_input_bytes => {
                SessionWork::InputPending
            }
            _ => SessionWork::AwaitingActivity,
        };
        let effects = self.effects.borrow();
        let signals = &effects.intelligence;
        SessionDiagnostics {
            mode,
            work,
            exited,
            output_drained,
            synchronized_output: self.renderer.frame.synchronized_output,
            revision: self.revision(),
            output_revision: self.output_revision,
            signal_revision: signals.revision(),
            protocols: signals.capabilities().clone(),
            shell_phase: signals.shell_signal().map(|signal| signal.phase),
            pty,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_report_protocol_evidence_without_terminal_data() {
        let mut session = Session::replay(Default::default()).unwrap();
        session.feed(b"private-output\x1b]2;private-title\x07\x1b]7;file:///private-path\x07\x1b]133;A;aid=private-id\x07").unwrap();
        let report = session.diagnostics();
        assert_eq!(report.work, SessionWork::Replay);
        assert_eq!(report.shell_phase, Some(ShellPhase::PromptStart));
        assert_eq!(report.protocols.osc133, crate::CapabilityEvidence::Observed);
        assert!(report.pty.is_none());
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("private-"));
        assert!(!json.contains(&session.id().to_string()));
    }
}
