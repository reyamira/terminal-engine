//! Gizmo-style split panes and shared observers over real, isolated PTYs.
//! Consumer evidence: rune-terminal/src/desktop/panes.rs and rune_adapter.rs;
//! engine/backend/src/host.rs (layout, paste, copy, search, and attachment changes).
#![cfg(feature = "shared-io")]

use std::{
    process::Command,
    time::{Duration, Instant},
};
use terminal_engine::{
    Frame, Result, Scheduler, ScrollNavigation, SelectionInput, Session, SessionId, SessionOptions,
    transport::{self, Backend},
};

// The child accepts only this test's line protocol. No interactive shell startup,
// user configuration, external service, or user working directory is involved.
const CHILD: &str = r#"
stty -echo -opost || exit 1
printf '\033[?25l\033]2;gizmo-%s\007' "$1"
if [ "$1" = build ]; then
    n=1
    while [ "$n" -le 10 ]; do
        printf 'build-%02d\r\n' "$n"
        n=$((n + 1))
    done
else
    printf 'shell-pane\r\n'
fi
printf 'READY'
while IFS= read -r line; do
    case "$line" in
        append) printf '\r\n\033[32mbuild-11\033[0m\r\nTAIL' ;;
        size)
            set -- $(stty size)
            printf '\r\nSIZE:%s:%s' "$1" "$2"
            ;;
        'reviewed input') printf '\r\nINPUT:reviewed input' ;;
        quit) printf '\r\nFINAL'; exit 0 ;;
        *) printf '\r\nUNEXPECTED:%s' "$line"; exit 2 ;;
    esac
done
"#;

fn mutate<T>(
    scheduler: &mut Scheduler,
    id: SessionId,
    operation: impl FnOnce(&mut Session) -> Result<T>,
) -> Result<T> {
    scheduler
        .with_session(id, operation)
        .ok_or("Gizmo workload session disappeared")?
        .1
}

fn until(
    scheduler: &mut Scheduler,
    mut complete: impl FnMut(&Scheduler) -> Result<bool>,
) -> Result<()> {
    // This timer limits a failed child. Only scheduler events discover progress.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for update in scheduler.service() {
            if let Some(error) = update.error {
                return Err(error);
            }
        }
        if complete(scheduler)? {
            return Ok(());
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Gizmo workload timed out")?;
        if !scheduler.wait(Some(remaining)) {
            return Err("Gizmo workload timed out".into());
        }
    }
}

fn text_arrived(scheduler: &mut Scheduler, id: SessionId, text: &str) -> Result<()> {
    until(scheduler, |scheduler| {
        Ok(scheduler
            .session(id)
            .unwrap()
            .read("screen", "plain")?
            .contains(text))
    })
}

fn panes(backend: Backend) -> Result<(Scheduler, [SessionId; 2])> {
    let mut scheduler = Scheduler::default();
    let mut spawn = |name: &str| {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", CHILD, "gizmo-workload", name])
            .current_dir("/")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C");
        transport::with_backend(backend, || {
            scheduler.spawn_command(
                {
                    let mut options: SessionOptions = SessionOptions::default();
                    options.columns = 32;
                    options.rows = 4;
                    options.shell_integration = false;
                    options.event_retention = Some(32);
                    options
                },
                command,
            )
        })
    };
    let ids = [spawn("build")?, spawn("shell")?];
    for id in ids {
        text_arrived(&mut scheduler, id, "READY")?;
    }
    Ok((scheduler, ids))
}

fn send(scheduler: &mut Scheduler, id: SessionId, bytes: &[u8]) -> Result<()> {
    mutate(scheduler, id, |session| session.send(bytes))
}

fn row(frame: &Frame, index: usize) -> String {
    frame.lines[index]
        .cells
        .iter()
        .map(|cell| cell.text.as_str())
        .collect()
}

fn first_word() -> SelectionInput {
    SelectionInput {
        kind: "range".into(),
        column: 0,
        row: 0,
        end_column: Some(7),
        end_row: Some(0),
        rectangle: false,
    }
}

fn finish(scheduler: &mut Scheduler, ids: [SessionId; 2]) -> Result<()> {
    for id in ids {
        send(scheduler, id, b"quit\n")?;
    }
    until(scheduler, |scheduler| {
        Ok(ids.iter().all(|id| {
            let session = scheduler.session(*id).unwrap();
            !session.is_alive() && session.output_drained()
        }))
    })?;
    for id in ids {
        let session = scheduler.session(id).unwrap();
        assert_eq!(session.info().exit_code, Some(0));
        assert!(session.read("screen", "plain")?.contains("FINAL"));
    }
    Ok(())
}

#[test]
fn gizmo_split_panes_keep_history_copy_search_and_input_independent() -> Result<()> {
    for backend in [Backend::Dedicated, Backend::Sharded] {
        let (mut scheduler, [build, shell]) = panes(backend)?;
        let mut history = scheduler.session(build).unwrap().view()?;
        let mut tail = scheduler.session(build).unwrap().view()?;
        let mut shell_view = scheduler.session(shell).unwrap().view()?;
        let owner_revision = scheduler.session(build).unwrap().revision();

        history.scroll(ScrollNavigation::Top)?;
        assert!(row(history.frame()?, 0).starts_with("build-01"));
        assert_eq!(history.select(first_word())?, "build-01");
        assert!(history.frame()?.lines[0].cells[0].selected);
        assert_eq!(history.search("build-03", None)?.total_matches, 1);
        assert_eq!(tail.selection_text()?, "");
        assert_eq!(tail.viewport_offset()?, 0);
        assert!(
            !tail
                .frame()?
                .lines
                .iter()
                .flat_map(|line| &line.cells)
                .any(|cell| cell.selected)
        );
        assert_eq!(scheduler.session(build).unwrap().revision(), owner_revision);
        assert_eq!(scheduler.session(build).unwrap().info().viewport_offset, 0);
        assert_eq!(
            mutate(&mut scheduler, build, |session| session.selection_text())?,
            ""
        );

        history.clear_selection()?;
        history.search("", None)?;
        history.scroll(ScrollNavigation::Top)?;
        let held = tail.frame()?;
        assert!(row(held, 3).starts_with("READY"));
        send(&mut scheduler, build, b"append\n")?;
        text_arrived(&mut scheduler, build, "TAIL")?;
        // A compositor may retain its last CPU frame while the owner services PTY output.
        assert!(row(held, 3).starts_with("READY"));
        assert!(row(tail.frame()?, 3).starts_with("TAIL"));
        assert!(row(history.frame()?, 0).starts_with("build-01"));
        assert!(shell_view.read("screen", "plain")?.contains("shell-pane"));
        assert!(!shell_view.read("screen", "plain")?.contains("build-11"));

        mutate(&mut scheduler, build, |session| {
            session.resize(48, 6, 10, 20)
        })?;
        send(&mut scheduler, build, b"size\n")?;
        text_arrived(&mut scheduler, build, "SIZE:6:48")?;
        for view in [&mut history, &mut tail] {
            let frame = view.frame()?;
            assert_eq!((frame.columns, frame.rows), (48, 6));
        }
        assert_eq!(
            (shell_view.frame()?.columns, shell_view.frame()?.rows),
            (32, 4)
        );
        mutate(&mut scheduler, build, |session| {
            session.focus(true)?;
            session.set_preedit("reviewed")?;
            session.paste(b"reviewed input\n")
        })?;
        text_arrived(&mut scheduler, build, "INPUT:reviewed input")?;
        assert_eq!(scheduler.session(build).unwrap().info().preedit, "");
        assert!(
            tail.read("screen", "plain")?
                .contains("INPUT:reviewed input")
        );
        assert_eq!(
            history.viewport_offset()?,
            history.scrollback_rows()? as u64
        );

        // Replacing a pane must discard the previous binding's history and overlays.
        history.select(first_word())?;
        let previous_binding = history.id();
        history.bind(scheduler.session(shell).unwrap())?;
        assert_ne!(history.id(), previous_binding);
        assert_eq!(history.source_id(), shell);
        assert_eq!(history.selection_text()?, "");
        assert_eq!(history.viewport_offset()?, 0);
        assert_eq!(
            history.read("screen", "plain")?,
            shell_view.read("screen", "plain")?
        );
        assert_eq!(history.search("build-03", None)?.total_matches, 0);

        finish(&mut scheduler, [build, shell])?;
        drop(scheduler);
        assert!(tail.read("screen", "plain")?.contains("FINAL"));
        assert!(history.read("screen", "plain")?.contains("FINAL"));
    }
    Ok(())
}

#[cfg(all(feature = "native-offscreen", target_os = "linux"))]
mod gpu {
    use super::*;
    use std::hash::{DefaultHasher, Hasher};
    use terminal_engine::{EglDevice, GpuRenderer};

    fn renderer(device: &EglDevice) -> Result<GpuRenderer> {
        // SAFETY: The test closes every renderer before closing this EGL device.
        let renderer = unsafe { GpuRenderer::from_egl("monospace", 10.0, device.handles())? };
        let graphics = renderer.graphics_info()?.to_ascii_lowercase();
        if ["llvmpipe", "softpipe", "swrast", "software"]
            .iter()
            .any(|name| graphics.contains(name))
        {
            return Err(format!("hardware OpenGL required: {graphics}").into());
        }
        Ok(renderer)
    }

    fn fingerprint(bytes: &[u8]) -> u64 {
        let mut hasher = DefaultHasher::new();
        hasher.write(bytes);
        hasher.finish()
    }

    #[test]
    #[ignore = "requires GIZMO_DRM_RENDER_NODE and hardware EGL/OpenGL with installed fonts"]
    fn gizmo_gpu_panes_present_leased_frames_during_output_resize_and_rebind() -> Result<()> {
        let node = std::env::var("GIZMO_DRM_RENDER_NODE")
            .map_err(|_| "set GIZMO_DRM_RENDER_NODE for this hardware check")?;
        for backend in [Backend::Dedicated, Backend::Sharded] {
            let mut device = EglDevice::new(&node)?;
            let mut history_gpu = renderer(&device)?;
            let mut tail_gpu = renderer(&device)?;
            let mut history_host = history_gpu.create_host()?;
            let mut tail_host = tail_gpu.create_host()?;
            let (mut scheduler, [build, shell]) = panes(backend)?;
            let mut history = scheduler.session(build).unwrap().view()?;
            let mut tail = scheduler.session(build).unwrap().view()?;
            history.scroll(ScrollNavigation::Top)?;
            assert_eq!(history.select(first_word())?, "build-01");
            let mut held = history
                .render_gpu(&mut history_gpu)?
                .ok_or("missing history texture")?;
            let context = held.info().context;
            let old_extent = (held.info().width, held.info().height);
            {
                let mut frame = tail
                    .render_gpu(&mut tail_gpu)?
                    .ok_or("missing tail texture")?;
                tail_host.present(&mut frame)?;
                frame.release()?;
            }
            assert_eq!(tail_gpu.stats()?.readbacks, 0);
            assert_eq!(tail_host.diagnostic_readbacks(), 0);
            let before = fingerprint(tail_host.readback()?.data);

            send(&mut scheduler, build, b"append\n")?;
            text_arrived(&mut scheduler, build, "TAIL")?;
            mutate(&mut scheduler, build, |session| {
                session.resize(48, 6, 10, 20)
            })?;
            send(&mut scheduler, build, b"size\n")?;
            text_arrived(&mut scheduler, build, "SIZE:6:48")?;
            // Held GPU leases remain presentable across owner output and replica resize.
            assert_eq!((held.info().width, held.info().height), old_extent);
            history_host.present(&mut held)?;
            held.release()?;
            assert_eq!(history_gpu.stats()?.readbacks, 0);
            {
                let pixels = history_host.readback()?;
                assert!(
                    pixels
                        .data
                        .chunks_exact(4)
                        .any(|pixel| pixel != &pixels.data[..4])
                );
            }
            for (view, gpu, host) in [
                (&mut history, &mut history_gpu, &mut history_host),
                (&mut tail, &mut tail_gpu, &mut tail_host),
            ] {
                let metrics = gpu.metrics();
                let mut frame = view.render_gpu(gpu)?.ok_or("missing resized texture")?;
                assert_eq!(
                    (frame.info().width, frame.info().height),
                    (48 * metrics.width, 6 * metrics.height)
                );
                host.present(&mut frame)?;
                frame.release()?;
            }
            assert_ne!(fingerprint(tail_host.readback()?.data), before);
            assert_eq!(tail.selection_text()?, "");
            assert_eq!(scheduler.session(build).unwrap().info().viewport_offset, 0);

            history.bind(scheduler.session(shell).unwrap())?;
            {
                let metrics = history_gpu.metrics();
                let mut frame = history
                    .render_gpu(&mut history_gpu)?
                    .ok_or("missing replacement texture")?;
                assert_eq!(frame.info().context, context);
                assert_eq!(
                    (frame.info().width, frame.info().height),
                    (32 * metrics.width, 4 * metrics.height)
                );
                history_host.present(&mut frame)?;
                frame.release()?;
            }
            assert_eq!(history.selection_text()?, "");
            assert!(history.read("screen", "plain")?.starts_with("shell-pane"));
            assert_eq!(history_gpu.stats()?.readbacks, 0);
            assert_eq!(tail_gpu.stats()?.readbacks, 0);
            finish(&mut scheduler, [build, shell])?;
            history_host.close()?;
            tail_host.close()?;
            history_gpu.close()?;
            tail_gpu.close()?;
            device.close()?;
        }
        Ok(())
    }
}
