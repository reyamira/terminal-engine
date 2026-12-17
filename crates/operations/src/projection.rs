//! Shared discovery and optional contract pins for projected operations.
//!
//! Pins detect contract drift. They do not grant permissions. A supplied pin must
//! match the version, server-selected surface, and fingerprint before dispatch.
//! JSON-line requests put `contract` beside `tool` and `arguments`, not inside them.

use crate::contract::{Failure, TerminalContract};
use opcon::{ContractIdentity, Manifest, Registry, Surface};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

/// One CLI or socket JSON-line call. Omitted arguments mean an empty object.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectedCall {
    pub tool: String,
    #[serde(default = "empty_arguments")]
    pub arguments: Value,
    /// An identity or manifest. A present null or malformed pin is a mismatch.
    #[serde(
        default,
        deserialize_with = "present_pin",
        skip_serializing_if = "Option::is_none"
    )]
    pub contract: Option<Value>,
}

fn empty_arguments() -> Value {
    json!({})
}

fn present_pin<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Check an optional identity against the server-selected surface.
/// A full manifest is also accepted; only its identity fields are compared.
pub fn verify_pin(
    registry: &Registry,
    surface: Surface,
    pin: Option<&Value>,
) -> Result<(), Failure> {
    if let Some(pin) = pin {
        let expected = registry.identity(surface);
        if !ContractIdentity::deserialize(pin).is_ok_and(|pin| pin == expected) {
            return Err(opcon::ContractError::contract_mismatch().into());
        }
    }
    Ok(())
}

/// Resolve terminal or persistent socket discovery without enabling a transport.
pub fn registry(surface: &Surface) -> Result<&'static Registry, Failure> {
    match surface {
        Surface::Cli | Surface::Mcp | Surface::Rust => {
            TerminalContract::try_registry().map_err(|error| Failure::from(error.clone()))
        }
        #[cfg(all(feature = "persistent", unix))]
        Surface::Named(name) if name == "socket" => {
            crate::persistent::contract::SocketContract::try_registry()
                .map_err(|error| Failure::from(error.clone()))
        }
        _ => Err(Failure::new(
            "unknown_surface",
            "The operation surface is not exposed.",
        )),
    }
}

/// Portable manifest for the terminal or persistent socket surface.
pub fn manifest(surface: Surface) -> Result<Manifest, Failure> {
    Ok(registry(&surface)?.manifest(surface))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_checks_every_identity_field_and_rejects_present_null() {
        let registry = TerminalContract::registry();
        let identity = serde_json::to_value(registry.identity(Surface::Cli)).unwrap();
        assert!(verify_pin(registry, Surface::Cli, Some(&identity)).is_ok());
        assert!(verify_pin(registry, Surface::Cli, None).is_ok());
        for field in ["version", "surface", "fingerprint"] {
            let mut changed = identity.clone();
            changed[field] = Value::Null;
            assert_eq!(
                verify_pin(registry, Surface::Cli, Some(&changed))
                    .unwrap_err()
                    .code,
                "contract_mismatch"
            );
        }
        let call: ProjectedCall =
            serde_json::from_value(json!({"tool":"spawn","contract":null})).unwrap();
        assert_eq!(
            verify_pin(registry, Surface::Cli, call.contract.as_ref())
                .unwrap_err()
                .code,
            "contract_mismatch"
        );
        assert_eq!(
            verify_pin(registry, Surface::Mcp, Some(&identity))
                .unwrap_err()
                .code,
            "contract_mismatch"
        );
    }
}
