use anyhow::{Result, ensure};
use terminal_engine_iroh_lab::{address, endpoint, terminal_endpoint};
use terminal_engine_remote::{
    Access, Client, Host, Launch, Request, Response, SecretKey, Server, SessionId,
    artifact::{Kind, Manifest},
    device::Grant,
};

pub struct Fixture {
    pub server: Server,
    pub client: Client,
    pub client_endpoint: iroh::Endpoint,
    pub manifest: Manifest,
    pub material: tempfile::NamedTempFile,
    pub grant: Grant,
    pub other_session: SessionId,
}

impl Fixture {
    pub async fn new() -> Result<Self> {
        Self::with_output_bytes(256 * 1024).await
    }

    pub async fn with_output_bytes(output_bytes: usize) -> Result<Self> {
        let host_key = SecretKey::generate();
        let client_key = SecretKey::generate();
        let host_endpoint = terminal_endpoint(host_key.clone(), [client_key.public()]).await?;
        let client_endpoint = endpoint(client_key.clone(), [host_key.public()]).await?;
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", &format!("printf '%0{output_bytes}d' 0")]);
        let host = Host::with_recording(vec![
            Launch {
                command,
                options: Default::default(),
                history: None,
            },
            Launch {
                command: std::process::Command::new("/bin/true"),
                options: Default::default(),
                history: None,
            },
        ])?;
        let (pair, _unused) = tokio::sync::mpsc::channel(1);
        let server_addr = address(&host_endpoint);
        let server = Server::on_endpoint(
            host_endpoint,
            host,
            [(
                client_key.public(),
                Grant {
                    access: Access::ALL,
                    session: None,
                    expires: None,
                },
            )]
            .into(),
            None,
            pair,
        );
        let client = Client::connect_on(client_endpoint.clone(), server_addr).await?;
        let Response::Sessions(sessions) = client.call(Request::List).await? else {
            anyhow::bail!("expected sessions")
        };
        // Session enumeration is not ordered; identify the output-bearing session by its export.
        let mut exports = Vec::new();
        for session in sessions {
            client.call(Request::Attach { session }).await?;
            let mut request = Request::Sync { since: None };
            loop {
                let Response::Update(update) = client.call(request).await? else {
                    anyhow::bail!("expected terminal update")
                };
                if update.drained {
                    break;
                }
                request = Request::Watch {
                    since: update.cursor,
                };
            }
            exports.push(client.artifact_export(Kind::Recording).await?);
        }
        exports.sort_by_key(|manifest| manifest.size);
        let manifest = exports.pop().unwrap();
        let other_session = exports.pop().unwrap().session;
        ensure!(
            manifest.size > output_bytes as u64,
            "recording must contain enough actual terminal output for interruption"
        );
        client
            .call(Request::Attach {
                session: manifest.session,
            })
            .await?;
        let grant = Grant {
            access: Access::ALL,
            session: Some(manifest.session),
            expires: Some(terminal_engine_remote::device::now() + 600),
        };
        server.set_grant(client_key.public(), Some(grant.clone()));
        // Reconnect after the real grant replacement, before measuring either transport.
        client.reconnect().await?;
        let mut material = tempfile::NamedTempFile::new()?;
        client
            .download_artifact(&manifest, material.as_file_mut())
            .await?;
        Ok(Self {
            server,
            client,
            client_endpoint,
            manifest,
            material,
            grant,
            other_session,
        })
    }

    pub async fn close(self) {
        self.client.close().await;
        self.client_endpoint.close().await;
        self.server.shutdown().await;
    }
}
