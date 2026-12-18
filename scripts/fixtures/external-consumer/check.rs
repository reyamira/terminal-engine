fn main() {
    let _ = terminal_engine::Intelligence::default();
    #[cfg(any(
        feature = "session",
        feature = "pty",
        feature = "shared-io",
        feature = "png",
        feature = "accessibility",
        feature = "winit",
        feature = "render-cpu",
        feature = "render-gpu",
        feature = "automation",
        feature = "recording",
        feature = "document",
        feature = "interchange",
        feature = "history-store",
        feature = "recognition",
        feature = "persistence",
        feature = "native-offscreen"
    ))]
    {
        let mut options = terminal_engine::SessionOptions::default();
        options.columns = 37;
        options.rows = 5;
        options.cell_width = 8;
        options.cell_height = 16;
        options.event_retention = Some(7);
        let session = terminal_engine::Session::replay(options).unwrap();
        assert_eq!(session.mode(), terminal_engine::SessionMode::Replay);
        assert_eq!((session.info().columns, session.info().rows), (37, 5));
        assert_eq!((session.info().cell_width, session.info().cell_height), (8, 16));
        #[cfg(any(feature = "document", feature = "history-store"))]
        {
            let mut session = session;
            session.start_document(Default::default()).unwrap();
            session
                .feed(b"\x1b]133;C\x07archived\x1b]133;D;0\x07\r\x1b[2Knew")
                .unwrap();
            let document = session.document().unwrap();
            let hit = document.search("archived").next().unwrap();
            assert_eq!(document.resolve(hit.reference), Some("archived"));
        }
    }
    #[cfg(feature = "interchange")]
    check_interchange();
    #[cfg(feature = "render-cpu")]
    let _ = terminal_engine::headless::Renderer::new(Default::default());
    #[cfg(feature = "render-gpu")]
    let _ = std::mem::size_of::<terminal_engine::wgpu_renderer::GpuRenderer>();
    #[cfg(all(feature = "vulkan-interop", target_os = "linux"))]
    let _ = std::mem::size_of::<terminal_engine::dmabuf::wgpu::Texture>();
}

#[cfg(feature = "interchange")]
fn check_interchange() {
    use std::time::Duration;
    use terminal_engine::{
        Session, SessionMode, SessionOptions,
        interchange::{Disclosure, Exchange, Limits},
        recording::{Event, Size},
    };

    let mut options = SessionOptions::default();
    options.columns = 37;
    options.rows = 5;
    options.cell_width = 8;
    options.cell_height = 16;
    let size = Size {
        columns: options.columns,
        rows: options.rows,
        cell_width: options.cell_width,
        cell_height: options.cell_height,
    };
    let limits = Limits::default();
    let mut session = Session::replay(options.clone()).unwrap();
    session.start_document(Default::default()).unwrap();
    session.start_recording(Default::default()).unwrap();
    session
        .feed(b"\x1b]133;C\x07portable\x1b]133;D;0\x07\r\n")
        .unwrap();
    session.resize(41, 6, 8, 16).unwrap();
    session.feed(b"\xff").unwrap();
    let recording = session.stop_recording().unwrap();
    let document = session.stop_document().unwrap();
    let mut disclosure = Disclosure::default();
    disclosure.recording = true;
    disclosure.command_output = true;
    let mut exchange = Exchange::capture(
        size,
        Some(&recording),
        Some(&document),
        None,
        disclosure,
        limits,
    )
    .unwrap();
    exchange.metadata.insert("private".into(), "not shared".into());
    let bytes = exchange.export(disclosure, limits).unwrap();
    let imported = Exchange::import(&bytes, limits).unwrap();
    assert_eq!(imported.commands[0].output.text(), Some("portable"));
    assert!(imported.metadata.is_empty());
    assert!(imported.redactions.metadata);
    let recording = imported.recording.as_ref().unwrap();
    assert!(
        recording.events.iter().any(
            |event| matches!(&event.kind, Event::Output { bytes } if bytes == b"\xff")
        )
    );
    let mut replay = recording.replay(Duration::MAX, options, limits).unwrap();
    assert_eq!(replay.session.mode(), SessionMode::Replay);
    assert!(replay.session.screen_text().unwrap().contains("portable"));
    let frame = replay.session.frame().unwrap();
    assert_eq!((frame.columns, frame.rows), (41, 6));
    let mut bounded = limits;
    bounded.max_bytes = bytes.len() - 1;
    assert!(Exchange::import(&bytes, bounded).is_err());
    let mut corrupt = bytes;
    *corrupt.last_mut().unwrap() ^= 1;
    assert!(Exchange::import(&corrupt, limits).is_err());
}
