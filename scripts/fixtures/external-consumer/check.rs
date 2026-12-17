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
        let session =
            terminal_engine::Session::replay(terminal_engine::SessionOptions::default()).unwrap();
        assert_eq!(session.mode(), terminal_engine::SessionMode::Replay);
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
