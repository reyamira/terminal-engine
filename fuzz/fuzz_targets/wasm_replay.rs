#![no_main]
use libfuzzer_sys::fuzz_target;
use terminal_engine_fuzz::{MAX_INPUT, portable};
use terminal_engine_wasm::Replay;

// JsError construction needs a JS runtime. This native coverage target supplies
// valid containers with arbitrary output bytes; wasm-smoke.mjs checks rejections
// through the actual WASM exports, including malformed containers and seek times.
fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    let mut recording = portable(data);
    let json = serde_json::to_string(&recording).unwrap();
    let mut replay = Replay::from_portable_json(&json).unwrap();
    let duration = replay.duration_ms();
    let end: serde_json::Value = serde_json::from_str(&replay.seek(duration).unwrap()).unwrap();
    replay.seek(0.0).unwrap();
    assert_eq!(
        end,
        serde_json::from_str::<serde_json::Value>(&replay.seek(duration).unwrap()).unwrap()
    );
    assert_eq!(
        end,
        serde_json::from_str::<serde_json::Value>(&replay.seek(f64::MAX).unwrap()).unwrap()
    );
    // Imported input and untrusted native snapshots must not change visible output.
    recording.events.insert(
        1,
        terminal_engine::recording::RecordedEvent {
            at: std::time::Duration::ZERO,
            kind: terminal_engine::recording::Event::Input {
                bytes: data[..data.len().min(2048)].to_vec(),
            },
        },
    );
    recording.native_initial = Some(terminal_engine::interchange::NativeState {
        snapshot: vec![255, 0, 255],
        continuation: None,
    });
    let mut inert =
        Replay::from_portable_json(&serde_json::to_string(&recording).unwrap()).unwrap();
    assert_eq!(
        end,
        serde_json::from_str::<serde_json::Value>(&inert.seek(duration).unwrap()).unwrap()
    );
});
