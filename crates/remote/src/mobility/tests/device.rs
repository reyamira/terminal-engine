use super::*;
use crate::{
    EndpointAddr, Network, Server,
    device::{Config, Contact, Control, Device, DeviceClient, Grant, Identity, control, registry},
};
use tokio::sync::{mpsc, oneshot};

// Exercise the real recovery path without spending production's 10 s reconnect
// or 15 s local dial budget on the deliberately stopped peer.
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(2);

async fn start_daemon(directory: &std::path::Path) -> Result<Device> {
    Device::start_with_client_config(
        &directory.join("device"),
        Config::default(),
        crate::ClientConfig {
            reconnect_timeout: RECOVERY_TIMEOUT,
            ..Default::default()
        },
    )
    .await
}

struct LocalDevice {
    directory: tempfile::TempDir,
    daemon: Device,
    app: Arc<DeviceClient>,
}

impl LocalDevice {
    async fn start() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        registry::initialize(&directory.path().join("device"))?;
        let daemon = start_daemon(directory.path()).await?;
        let app = Arc::new(
            DeviceClient::with_dial_timeout(
                daemon.local_addr().clone(),
                SecretKey::generate(),
                RECOVERY_TIMEOUT,
            )
            .await?,
        );
        control(
            &directory.path().join("device"),
            Control::SetApp {
                id: app.id(),
                identity: Identity {
                    name: "replica".into(),
                    grant: Grant {
                        access: Access::ALL,
                        session: None,
                        expires: None,
                    },
                },
            },
        )
        .await?;
        Ok(Self {
            directory,
            daemon,
            app,
        })
    }

    async fn remember(&self, addr: EndpointAddr) -> Result<()> {
        control(
            &self.directory.path().join("device"),
            Control::Remember {
                id: addr.id,
                contact: Contact {
                    name: "host".into(),
                    addr,
                },
            },
        )
        .await?;
        Ok(())
    }
}

async fn state(
    receiver: &mut mpsc::UnboundedReceiver<SynchronizationState>,
) -> SynchronizationState {
    receiver
        .recv()
        .await
        .expect("synchronizer stopped before publishing its state")
}

#[tokio::test]
async fn daemon_restart_recovers_read_only_and_app_revocation_is_fatal() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        let local = LocalDevice::start().await?;
        let endpoint = Network::direct(SecretKey::generate()).bind().await?;
        let server = Server::on_shared_endpoint(
            endpoint.clone(),
            host()?,
            [(local.daemon.id(), Access::ALL)].into_iter().collect(),
            None,
        )?;
        local.remember(server.addr()).await?;
        let session = server.sessions().await?[0];
        let mut target = Target::device(local.app.clone(), endpoint.id())
            .attach(session)
            .await?;
        target.claim().await?;
        let (mut synchronizer, signal) = Synchronizer::new(target);
        let cancel = CancellationToken::new();
        let (states, mut received) = mpsc::unbounded_channel();
        let (done, finished) = oneshot::channel();
        let run = async {
            let result = synchronizer
                .run(&cancel, |_, next| {
                    states.send(next).unwrap();
                })
                .await;
            let _ = done.send(());
            result
        };
        let restart = async {
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Synchronized(_)
            ));
            // Synchronization precedes the outage. The next watch can already be
            // admitted or still dialing; either failure must publish Offline.
            let LocalDevice {
                directory,
                daemon,
                app,
            } = local;
            daemon.shutdown().await?;
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Offline(_)
            ));
            // The owner supplies the new pinned address. There is no ambient discovery
            // or trust in a changed daemon identity, and the application key stays fixed.
            let restored = start_daemon(directory.path()).await?;
            app.replace_local_addr(restored.local_addr().clone())?;
            signal.notify(RecoveryEvent::Retry);
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Synchronized(_)
            ));
            control(
                &directory.path().join("device"),
                Control::RevokeApp { id: app.id() },
            )
            .await?;
            finished.await.unwrap();
            app.close().await;
            restored.shutdown().await
        };
        let (run, restart) = tokio::join!(run, restart);
        restart?;
        assert!(matches!(run, Err(Error::Denied)), "{run:?}");
        assert_ne!(synchronizer.target().lease(), LeaseState::Held);
        assert!(
            synchronizer
                .target_mut()
                .send("never replay or reclaim")
                .await
                .is_err()
        );
        server.shutdown().await;
        endpoint.close().await;
        Ok(())
    })
    .await
    .expect("device daemon restart and revocation deadline")
}

#[tokio::test]
async fn upstream_outage_goes_offline_then_restarts_without_writer_reclaim() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(16), async {
        let local = LocalDevice::start().await?;
        let key = SecretKey::generate();
        let endpoint = Network::direct(key.clone()).bind().await?;
        let retained = host()?;
        let peers = [(local.daemon.id(), Access::ALL)].into_iter().collect();
        let server = Server::on_shared_endpoint(endpoint.clone(), retained.clone(), peers, None)?;
        local.remember(server.addr()).await?;
        let session = server.sessions().await?[0];
        let target = Target::device(local.app.clone(), endpoint.id())
            .attach(session)
            .await?;
        let (mut synchronizer, signal) = Synchronizer::new(target);
        let cancel = CancellationToken::new();
        let (states, mut received) = mpsc::unbounded_channel();
        let (done, finished) = oneshot::channel();
        let run = async {
            let result = synchronizer
                .run(&cancel, |_, next| {
                    states.send(next).unwrap();
                })
                .await;
            let _ = done.send(());
            result
        };
        let restart = async {
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Synchronized(_)
            ));
            // Stop the real upstream before recovery, and keep it absent until
            // the broker's bounded read-only replacement publishes Offline.
            server.shutdown().await;
            endpoint.close().await;
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Offline(_)
            ));
            let endpoint = Network::direct(key).bind().await?;
            let peers = [(local.daemon.id(), Access::ALL)].into_iter().collect();
            let server = Server::on_shared_endpoint(endpoint.clone(), retained, peers, None)?;
            local.remember(server.addr()).await?;
            signal.notify(RecoveryEvent::NetworkChanged);
            assert!(matches!(
                state(&mut received).await,
                SynchronizationState::Synchronized(_)
            ));
            // Rejection comes from the real upstream host, across the broker and RPC.
            server.set_access(local.daemon.id(), None);
            finished.await.unwrap();
            local.app.close().await;
            local.daemon.shutdown().await?;
            server.shutdown().await;
            endpoint.close().await;
            Ok::<_, Error>(())
        };
        let (run, restart) = tokio::join!(run, restart);
        restart?;
        assert!(matches!(run, Err(Error::Denied)), "{run:?}");
        assert_eq!(synchronizer.target().lease(), LeaseState::Unclaimed);
        assert_eq!(synchronizer.target().session_id(), session);
        assert!(synchronizer.target().observation().is_ok());
        Ok(())
    })
    .await
    .expect("upstream outage recovery and revocation deadline")
}

#[tokio::test]
async fn incompatible_upstream_protocol_stops_instead_of_waiting_offline() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(4), async {
        let local = LocalDevice::start().await?;
        let endpoint = Network::direct(SecretKey::generate()).bind().await?;
        local.remember(endpoint.addr()).await?;
        let target =
            crate::target::TargetClient::new(local.app.clone(), endpoint.id(), session_id());
        let (mut synchronizer, _signal) = Synchronizer::new(target);
        let cancel = CancellationToken::new();
        let run = synchronizer.run(&cancel, |_, state| {
            panic!("incompatible protocol became {state:?}")
        });
        let reject = async {
            let conn = crate::network::accept(endpoint.accept().await.unwrap()).await?;
            let mut wire = crate::network::accept_stream(&conn).await?;
            let opening: crate::network::Opening = crate::network::receive(&mut wire).await?;
            assert!(matches!(opening, crate::network::Opening::Negotiate { .. }));
            crate::network::send(&mut wire, &crate::protocol::NegotiationReply::Unsupported)
                .await?;
            conn.closed().await;
            Ok::<_, Error>(())
        };
        let (run, reject) = tokio::join!(run, reject);
        reject?;
        assert!(matches!(run, Err(Error::Invalid(_))), "{run:?}");
        local.app.close().await;
        local.daemon.shutdown().await?;
        endpoint.close().await;
        Ok(())
    })
    .await
    .expect("protocol rejection deadline")
}
