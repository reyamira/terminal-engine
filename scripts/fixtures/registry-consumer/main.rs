use terminal_engine::{ReadFormat, ReadScope, Session, SessionOptions};
use terminal_engine_operations::{Permissions, TerminalOperations};
fn main() -> terminal_engine::Result<()> {
    // Compile app-facing calls without contacting a device or consuming private data.
    #[cfg(feature = "registry-device")]
    let _ = device_api;
    #[cfg(feature = "registry-discovery")]
    let _ = terminal_engine_remote::device::discovery::Discovery::default().mdns;
    #[cfg(feature = "registry-relay")]
    let _ = terminal_engine_remote::device::relay::Config::spawn;
    #[cfg(feature = "registry-tailnet")]
    let _ = terminal_engine_remote::device::tailnet::Tailnet::peers;
    #[cfg(feature = "registry-directory")]
    let _ = directory_api;
    #[cfg(feature = "registry-blobs")]
    let _ = blobs_api;
    #[cfg(feature = "registry-delivery")]
    let _ = terminal_engine_remote::Host::with_delivery;
    let mut scheduler = terminal_engine::Scheduler::default();
    let (_host, mut owner) = terminal_engine_remote::Host::embedded(&scheduler);
    owner.pump(&mut scheduler).expect("service existing scheduler");
    let _local = terminal_engine_remote::target::Target::local(
        std::sync::Arc::new(_host), terminal_engine_remote::Access::READ_ONLY,
    );
    let _operations = TerminalOperations::new(Permissions::read_only());
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_document(Default::default())?;
    session.set_semantic_timeline_capacity(16);
    session.feed(b"\x1b]133;C\x07registry-ready\x1b]133;D;0\x07")?;
    assert_eq!(session.diagnostics().shell_phase, Some(terminal_engine::ShellPhase::CommandEnd));
    assert!(session.semantic_timeline(0).entries.iter().any(|entry|
        entry.command.as_ref().is_some_and(|command| command.completion_observed)));
    let history = session.document().unwrap();
    let hit = history.search("registry-ready").next().unwrap();
    assert_eq!(history.resolve(hit.reference), Some("registry-ready"));
    drop(history);
    assert!(session.read(ReadScope::Viewport, ReadFormat::Plain)?.contains("registry-ready"));
    Ok(())
}

#[cfg(feature = "registry-device")]
async fn device_api(
    client: &std::sync::Arc<terminal_engine_remote::device::DeviceClient>,
    host: terminal_engine_remote::EndpointId,
    session: terminal_engine_remote::SessionId,
    replica: &mut terminal_engine_remote::Replica,
    event: terminal_engine_remote::KeyInput,
) -> terminal_engine_remote::Result<()> {
    let _: std::collections::HashMap<terminal_engine_remote::EndpointId, String> = client.hosts().await?;
    let _: Vec<terminal_engine_remote::SessionId> = client.sessions(host).await?;
    let source = terminal_engine_remote::target::Target::device(client.clone(), host);
    let mut target = source.attach(session).await?;
    let _refresh = target.observe().await?;
    target.close().await?;
    client.sync(host, session, replica).await?;
    client.watch(host, session, replica).await?;
    client.claim(host, session).await?;
    let id = terminal_engine_remote::Uuid::new_v4();
    let _: terminal_engine_remote::InputStatus = client.input(host, session, id, b"app-input".to_vec()).await?;
    let _: terminal_engine_remote::InputStatus = client.receipt(host, session, id).await?;
    let _: terminal_engine_remote::InputStatus =
        client.key(host, session, terminal_engine_remote::Uuid::new_v4(), event).await?;
    client.resize(host, session, 80, 24).await?;
    client.release(host, session).await
}

#[cfg(feature = "registry-directory")]
async fn directory_api(
    client: &terminal_engine_remote::device::DeviceClient,
    host: terminal_engine_remote::EndpointId,
) -> terminal_engine_remote::Result<terminal_engine_remote::device::DirectoryEntry> {
    let entry: terminal_engine_remote::device::DirectoryEntry = client.directory(host).await?;
    client.watch_directory(&entry).await
}

#[cfg(feature = "registry-blobs")]
async fn blobs_api(
    client: &terminal_engine_remote::Client,
    file: &mut std::fs::File,
) -> terminal_engine_remote::Result<()> {
    let manifest: terminal_engine_remote::artifact::Manifest =
        client.artifact_export(terminal_engine_remote::artifact::Kind::Checkpoint).await?;
    client.download_artifact_blobs(&manifest, file).await
}
