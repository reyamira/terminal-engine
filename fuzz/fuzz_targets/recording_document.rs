#![no_main]
use libfuzzer_sys::fuzz_target;
use std::time::Duration;
use terminal_engine::{
    ShellProtocol, document,
    interchange::{Command, Disclosure, Exchange, Screen},
    recording::{Playback, Recording},
};
use terminal_engine_fuzz::{MAX_INPUT, limits, options, portable, size, visible};

// The native asciicast importer has no dimension budget. Gate only geometry and
// work here; leave syntax, timestamps, event types and extensions to the public API.
fn bounded_cast(data: &[u8]) -> bool {
    let mut lines = data
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace));
    let Some(header) = lines
        .next()
        .and_then(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
    else {
        return false;
    };
    let small = |value: Option<u64>, max| value.is_some_and(|value| value > 0 && value <= max);
    if header["version"] != 2
        || !small(header["width"].as_u64(), 64)
        || !small(header["height"].as_u64(), 32)
    {
        return false;
    }
    for (index, line) in lines.enumerate() {
        if index >= 32 {
            return false;
        }
        if let Ok(event) = serde_json::from_slice::<serde_json::Value>(line) {
            if event[1] == "r" {
                if let Some((columns, rows)) =
                    event[2].as_str().and_then(|text| text.split_once('x'))
                {
                    if !small(columns.parse().ok(), 64) || !small(rows.parse().ok(), 32) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn exchange_roundtrip(exchange: Exchange) {
    let disclosure = Disclosure {
        recording: true,
        command_output: true,
        metadata: true,
        ..Default::default()
    };
    if let Ok(bytes) = exchange.export(disclosure, limits()) {
        let imported = Exchange::import(&bytes, limits()).unwrap();
        assert_eq!(bytes, imported.export(disclosure, limits()).unwrap());
        let redacted = Exchange::import(&bytes, limits())
            .unwrap()
            .export(Disclosure::default(), limits())
            .unwrap();
        let imported = Exchange::import(&redacted, limits()).unwrap();
        assert!(imported.metadata.is_empty());
        assert!(imported.images.is_empty());
        assert!(imported.recording.is_none());
        assert!(
            imported
                .commands
                .iter()
                .all(|command| command.output.text().is_none())
        );
        assert_eq!(
            redacted,
            imported.export(Disclosure::default(), limits()).unwrap()
        );
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    // Native JSON is validated, but arbitrary embedded native snapshots stay inert.
    if let Ok(recording) = Recording::from_json(data) {
        let encoded = recording.to_json().unwrap();
        let decoded = Recording::from_json(&encoded).unwrap();
        assert_eq!(recording.events(), decoded.events());
        assert_eq!(recording.initial_size(), decoded.initial_size());
    }
    if let Ok(exchange) = Exchange::import(data, limits()) {
        exchange_roundtrip(exchange);
    }
    if let Ok(exchange) = serde_json::from_slice::<Exchange>(data) {
        exchange_roundtrip(exchange);
    }
    if bounded_cast(data) {
        let _ = Recording::from_asciicast(data, options());
    }

    let portable = portable(data);
    let duration = portable.duration();
    let mut expected = portable.replay(duration, options(), limits()).unwrap();
    let expected_frame = visible(&mut expected.session);
    let mut exchange = Exchange::new(size());
    let output = String::from_utf8_lossy(&data[..data.len().min(2048)]);
    exchange.commands.push(Command {
        reference: document::Reference {
            document: serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap(),
            sequence: 1,
        },
        command_id: 1,
        protocol: ShellProtocol::Osc133,
        boundary: document::Boundary::Completed,
        exit_code: Some(7),
        output: document::Output::Available(output.to_string()),
        screen: Screen::Snapshot(vec![255, 0, 255]),
    });
    exchange.recording = Some(portable);
    let disclosure = Disclosure {
        recording: true,
        command_output: true,
        ..Default::default()
    };
    let bytes = exchange.export(disclosure, limits()).unwrap();
    let imported = Exchange::import(&bytes, limits()).unwrap();
    assert_eq!(imported.commands[0].output.text(), Some(output.as_ref()));
    assert!(matches!(
        imported.commands[0].screen,
        Screen::Unavailable(document::Unavailable::Privacy)
    ));
    let mut too_small = limits();
    too_small.max_commands = 0;
    assert!(Exchange::import(&bytes, too_small).is_err());
    let mut replay = imported
        .recording
        .unwrap()
        .replay(duration, options(), limits())
        .unwrap();
    assert_eq!(expected_frame, visible(&mut replay.session));

    let cast = format!(
        "{{\"version\":2,\"width\":32,\"height\":8}}\n[0.001,\"o\",{}]\n[0.002,\"r\",\"24x8\"]\n[0.003,\"x\",\"7\"]\n",
        serde_json::to_string(&output).unwrap()
    );
    let recording = Recording::from_asciicast(cast.as_bytes(), options()).unwrap();
    let mut playback = Playback::new(recording, options()).unwrap();
    playback.seek(Duration::from_secs(1)).unwrap();
    let end = visible(playback.session_mut());
    assert_eq!(playback.exit_code(), Some(7));
    playback.seek(Duration::ZERO).unwrap();
    playback.seek(Duration::from_secs(1)).unwrap();
    assert_eq!(end, visible(playback.session_mut()));
});
