//! Parser support is a host fact. Observed child support remains separate evidence.
use serde::{Deserialize, Serialize};

use super::{CapabilityEvidence, SignalCapabilities};

/// Explicit intelligence protocols normalized by this engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SignalProtocol {
    Osc133,
    Osc633,
    Osc7501,
    Osc9Progress,
    Osc3008,
    Osc26,
}

/// Supported decoders, not evidence that a child implements any protocol.
pub const SIGNAL_PROTOCOLS: &[SignalProtocol] = &[
    SignalProtocol::Osc133,
    SignalProtocol::Osc633,
    SignalProtocol::Osc7501,
    SignalProtocol::Osc9Progress,
    SignalProtocol::Osc3008,
    SignalProtocol::Osc26,
];

impl SignalProtocol {
    /// OSC command number. OSC 9 progress additionally requires the `4` subcommand.
    pub const fn osc(self) -> u16 {
        match self {
            Self::Osc133 => 133,
            Self::Osc633 => 633,
            Self::Osc7501 => 7501,
            Self::Osc9Progress => 9,
            Self::Osc3008 => 3008,
            Self::Osc26 => 26,
        }
    }
}

impl SignalCapabilities {
    /// Accepted session-lifetime reports. Unknown never means unsupported.
    pub fn evidence(&self, protocol: SignalProtocol) -> CapabilityEvidence {
        match protocol {
            SignalProtocol::Osc133 => self.osc133,
            SignalProtocol::Osc633 => self.osc633,
            SignalProtocol::Osc7501 => self.program_status,
            SignalProtocol::Osc9Progress => self.progress,
            SignalProtocol::Osc3008 => self.execution_context,
            SignalProtocol::Osc26 => self.agent_metadata,
        }
    }
}

/// Bundled interactive shell hooks. This does not inspect or launch an executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ShellIntegration {
    Bash,
    Zsh,
    Fish,
}

impl ShellIntegration {
    /// Select the bundled hook by executable basename, not command-line heuristics.
    /// Bash requires 4.4+; Apple's known system Bash is excluded on macOS.
    /// A matching name is not proof of the executable's identity or version.
    pub fn for_executable(executable: &str) -> Option<Self> {
        if cfg!(target_os = "macos") && executable == "/bin/bash" {
            return None;
        }
        match std::path::Path::new(executable).file_name()?.to_str()? {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }
}
