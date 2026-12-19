use super::*;

/// Private endpoint transport policy shared by every application protocol.
///
/// This never enables public relays, address publication, lookup, port mapping,
/// DNS fallback, or environment proxies. Explicit device discovery remains opt-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkPolicy {
    pub failover: FailoverPolicy,
}

/// Per-path liveness settings for endpoints with explicitly configured relays.
/// Direct-only endpoints retain Iroh's transport defaults under every policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(
    tag = "mode",
    content = "timing",
    rename_all = "snake_case",
    deny_unknown_fields
)]
#[non_exhaustive]
pub enum FailoverPolicy {
    /// Existing behavior: 2 s heartbeat and 6 s direct-path idle timeout.
    #[default]
    Default,
    /// Opt-in behavior: 500 ms heartbeat and 1.5 s direct-path idle timeout.
    Fast,
    /// Explicit static settings, validated against Iroh's supported limits.
    /// Heartbeat must be positive and at most 5 s. Idle timeout must exceed
    /// heartbeat and be at most 15 s. Relay-path timeouts remain Iroh-owned.
    Custom {
        heartbeat: Duration,
        idle_timeout: Duration,
    },
}

impl NetworkPolicy {
    /// Reject settings that Iroh would silently clamp or ignore.
    pub fn validate(&self) -> Result<()> {
        if let FailoverPolicy::Custom {
            heartbeat,
            idle_timeout,
        } = self.failover
            && (heartbeat.is_zero()
                || heartbeat > Duration::from_secs(5)
                || idle_timeout <= heartbeat
                || idle_timeout > Duration::from_secs(15))
        {
            return Err(Error::Invalid(
                "network heartbeat must be positive and at most 5 s; idle timeout must exceed heartbeat and be at most 15 s".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn transport(self) -> QuicTransportConfig {
        let (heartbeat, idle_timeout) = match self.failover {
            FailoverPolicy::Default => (FAILOVER_HEARTBEAT, 3 * FAILOVER_HEARTBEAT),
            FailoverPolicy::Fast => (FAST_FAILOVER_HEARTBEAT, 3 * FAST_FAILOVER_HEARTBEAT),
            FailoverPolicy::Custom {
                heartbeat,
                idle_timeout,
            } => (heartbeat, idle_timeout),
        };
        QuicTransportConfig::builder()
            .default_path_keep_alive_interval(heartbeat)
            .default_path_max_idle_timeout(idle_timeout)
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_policy_rejects_ignored_and_clamped_timers() {
        for (heartbeat, idle_timeout, valid) in [
            (Duration::ZERO, Duration::from_secs(1), false),
            (Duration::from_secs(1), Duration::from_secs(1), false),
            (Duration::from_secs(6), Duration::from_secs(12), false),
            (Duration::from_secs(2), Duration::from_secs(16), false),
            (Duration::from_millis(1), Duration::from_millis(2), true),
            (Duration::from_secs(5), Duration::from_secs(15), true),
        ] {
            assert_eq!(
                NetworkPolicy {
                    failover: FailoverPolicy::Custom {
                        heartbeat,
                        idle_timeout,
                    },
                }
                .validate()
                .is_ok(),
                valid,
            );
        }
    }

    #[test]
    fn serialized_policy_rejects_unknown_privacy_options() {
        for json in [
            r#"{"public_relays":true}"#,
            r#"{"failover":{"mode":"fast","public_lookup":true}}"#,
        ] {
            assert!(serde_json::from_str::<NetworkPolicy>(json).is_err());
        }
        for policy in [
            NetworkPolicy::default(),
            NetworkPolicy {
                failover: FailoverPolicy::Fast,
            },
            NetworkPolicy {
                failover: FailoverPolicy::Custom {
                    heartbeat: Duration::from_millis(750),
                    idle_timeout: Duration::from_secs(3),
                },
            },
        ] {
            let json = serde_json::to_vec(&policy).unwrap();
            assert_eq!(
                serde_json::from_slice::<NetworkPolicy>(&json).unwrap(),
                policy
            );
        }
    }

    #[tokio::test]
    async fn every_endpoint_validates_policy_before_binding_or_discovery() {
        let network = Network::direct(SecretKey::generate());
        let policy = NetworkPolicy {
            failover: FailoverPolicy::Custom {
                heartbeat: Duration::from_secs(6),
                idle_timeout: Duration::from_secs(12),
            },
        };
        for result in [
            network.clone().bind_with_policy(policy).await,
            network
                .clone()
                .bind_protocol_with_policy(b"private-test", policy)
                .await,
            network.clone().bind_execution_with_policy(policy).await,
            network.clone().bind_workspace_with_policy(policy).await,
        ] {
            assert!(matches!(result, Err(Error::Invalid(_))));
        }
        #[cfg(feature = "device")]
        assert!(matches!(
            network
                .bind_device_with_policy(&crate::device::discovery::Discovery::default(), policy)
                .await,
            Err(Error::Invalid(_)),
        ));
    }
}
