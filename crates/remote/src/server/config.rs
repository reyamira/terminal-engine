use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

use crate::{Error, Result};

/// Trusted listener policy. Resource limits do not grant access or writer authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Includes incomplete authenticated handshakes.
    pub connections: usize,
    /// Independent requests per connection; the ordered command stream is separate.
    pub auxiliary_streams: usize,
    /// Maximum registered publishing applications.
    pub providers: usize,
    /// Bounds authentication and opening an application stream, not idle watches.
    pub handshake_timeout: Duration,
    /// Bounds sending a completed response, not waiting for a terminal change.
    pub reply_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            connections: 32,
            auxiliary_streams: 4,
            providers: 16,
            handshake_timeout: Duration::from_secs(10),
            reply_timeout: Duration::from_secs(30),
        }
    }
}

impl ServerConfig {
    pub fn validate(&self) -> Result<()> {
        if self.connections == 0
            || self.auxiliary_streams == 0
            || self.providers == 0
            || self
                .auxiliary_streams
                .checked_add(2)
                .and_then(|streams| self.connections.checked_mul(streams))
                .is_none()
        {
            return Err(Error::Invalid("invalid server admission limits".into()));
        }
        for duration in [self.handshake_timeout, self.reply_timeout] {
            if duration.is_zero() || Instant::now().checked_add(duration).is_none() {
                return Err(Error::Invalid("invalid server deadline".into()));
            }
        }
        Ok(())
    }

    /// Reverse-stream capacity for one publisher. Call `validate` before use.
    pub fn provider_streams(&self) -> usize {
        self.connections
            .saturating_mul(self.auxiliary_streams.saturating_add(2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unbounded_deadlines_and_capacity_overflow() {
        let mut config = ServerConfig {
            connections: usize::MAX,
            ..Default::default()
        };
        assert!(config.validate().is_err());
        config.connections = 128;
        config.auxiliary_streams = 16;
        assert!(config.validate().is_ok());
        assert_eq!(config.provider_streams(), 2304);
        config.handshake_timeout = Duration::MAX;
        assert!(config.validate().is_err());
        config.handshake_timeout = Duration::ZERO;
        assert!(config.validate().is_err());
    }

    #[tokio::test]
    async fn full_connection_admission_recovers_after_cleanup() {
        use crate::{Access, Client, Host, Network, SecretKey, Server, network};
        tokio::time::timeout(Duration::from_secs(3), async {
            let key = SecretKey::generate();
            let config = ServerConfig {
                connections: 1,
                ..Default::default()
            };
            let server = Server::bind_with_config(
                Network::direct(SecretKey::generate()),
                Host::new(Vec::new()).unwrap(),
                [(key.public(), Access::ALL)].into(),
                None,
                config,
            )
            .await
            .unwrap();
            assert_eq!(server.config(), &config);
            let client = Client::connect(Network::direct(key.clone()), server.addr())
                .await
                .unwrap();
            let finished = server
                .service
                .active
                .lock()
                .unwrap()
                .values()
                .next()
                .unwrap()
                .finished
                .clone();
            let competing = Network::direct(key.clone()).bind().await.unwrap();
            assert!(network::dial(&competing, server.addr()).await.is_err());
            competing.close().await;
            client.close().await;
            finished.cancelled().await;
            let replacement = Client::connect(Network::direct(key), server.addr())
                .await
                .unwrap();
            replacement.close().await;
            server.shutdown().await;
        })
        .await
        .expect("connection admission cleanup deadline");
    }
}
