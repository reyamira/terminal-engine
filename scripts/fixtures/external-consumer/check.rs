fn main() {
    let _ = terminal_engine::Intelligence::default();
    #[cfg(any(
        feature = "session",
        feature = "pty",
        feature = "shared-io",
        feature = "png",
        feature = "accessibility",
        feature = "render-cpu",
        feature = "render-gpu",
        feature = "automation",
        feature = "recording",
        feature = "document",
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
    #[cfg(feature = "render-cpu")]
    let _ = terminal_engine::headless::Renderer::new(Default::default());
    #[cfg(feature = "render-gpu")]
    let _ = std::mem::size_of::<terminal_engine::wgpu_renderer::GpuRenderer>();
    #[cfg(all(feature = "vulkan-interop", target_os = "linux"))]
    let _ = std::mem::size_of::<terminal_engine::dmabuf::wgpu::Texture>();
}
