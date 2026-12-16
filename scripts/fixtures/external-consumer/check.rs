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
        feature = "recognition",
        feature = "persistence",
        feature = "native-offscreen"
    ))]
    let _ = terminal_engine::Session::replay(terminal_engine::SessionOptions::default());
    #[cfg(feature = "document")]
    let _ = terminal_engine::document::Options::default();
    #[cfg(feature = "render-cpu")]
    let _ = terminal_engine::headless::Renderer::new(Default::default());
    #[cfg(feature = "render-gpu")]
    let _ = std::mem::size_of::<terminal_engine::wgpu_renderer::GpuRenderer>();
    #[cfg(all(feature = "vulkan-interop", target_os = "linux"))]
    let _ = std::mem::size_of::<terminal_engine::dmabuf::wgpu::Texture>();
}
