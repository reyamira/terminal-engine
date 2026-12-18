use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

use crate::{Error, Result};

/// Trusted client deadlines. No deadline causes mutation replay or writer recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientConfig {
    /// Bounds command queue admission and each non-subscription exchange.
    pub request_timeout: Duration,
    /// Total replacement budget after command queue admission.
    pub reconnect_timeout: Duration,
    /// One dial, protocol negotiation, and attachment restoration attempt.
    pub dial_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(10),
            reconnect_timeout: Duration::from_secs(10),
            dial_timeout: Duration::from_secs(3),
        }
    }
}

impl ClientConfig {
    pub fn validate(&self) -> Result<()> {
        for duration in [
            self.request_timeout,
            self.reconnect_timeout,
            self.dial_timeout,
        ] {
            if duration.is_zero() || Instant::now().checked_add(duration).is_none() {
                return Err(Error::Invalid("invalid client deadline".into()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_and_unrepresentable_deadlines() {
        for duration in [Duration::ZERO, Duration::MAX] {
            assert!(
                ClientConfig {
                    request_timeout: duration,
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
            assert!(
                ClientConfig {
                    reconnect_timeout: duration,
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
            assert!(
                ClientConfig {
                    dial_timeout: duration,
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            ClientConfig {
                dial_timeout: Duration::from_secs(120),
                ..Default::default()
            }
            .validate()
            .is_ok()
        );
    }

    #[tokio::test]
    async fn configured_request_deadline_preserves_uncertain_mutation() {
        use crate::{Client, Network, Request, Response, SecretKey, network};
        tokio::time::timeout(Duration::from_secs(3), async {
            let server = Network::direct(SecretKey::generate()).bind().await.unwrap();
            server.set_alpns(vec![crate::TERMINAL_ALPN.to_vec()]);
            let peer = tokio::spawn({
                let server = server.clone();
                async move {
                    let connection = network::accept(server.accept().await.unwrap())
                        .await
                        .unwrap();
                    let mut wire = network::accept_stream(&connection).await.unwrap();
                    assert!(matches!(
                        network::receive::<Request>(&mut wire).await.unwrap(),
                        Request::List
                    ));
                    network::send(&mut wire, &Response::Sessions(Vec::new()))
                        .await
                        .unwrap();
                    assert!(matches!(
                        network::receive::<Request>(&mut wire).await.unwrap(),
                        Request::Claim
                    ));
                    connection.closed().await;
                }
            });
            let config = ClientConfig {
                request_timeout: Duration::from_millis(50),
                ..Default::default()
            };
            let endpoint = Network::direct(SecretKey::generate()).bind().await.unwrap();
            let client = Client::connect_on_with_config(endpoint.clone(), server.addr(), config)
                .await
                .unwrap();
            assert_eq!(client.config(), &config);
            assert!(matches!(
                client.call(Request::Claim).await,
                Err(Error::Uncertain(_))
            ));
            client.close().await;
            peer.await.unwrap();
            endpoint.close().await;
            server.close().await;
        })
        .await
        .expect("configured request deadline");
    }
}
