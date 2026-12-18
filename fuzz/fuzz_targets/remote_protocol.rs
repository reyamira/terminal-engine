#![no_main]
use libfuzzer_sys::fuzz_target;
use terminal_engine::{
    Session,
    persistence::{Checkpoint, Metadata, Options},
};
use terminal_engine_fuzz::{MAX_INPUT, MAX_OUTPUT, options, roundtrip};
use terminal_engine_remote::{
    Capabilities, Change, Cursor, Delta, NegotiatedProtocol, PROTOCOL_VERSION, Replica, Request,
    Response, Update,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT {
        return;
    }
    roundtrip::<Request>(data);
    roundtrip::<Response>(data);
    roundtrip::<Update>(data);
    roundtrip::<NegotiatedProtocol>(data);
    if let Ok(request) = serde_json::from_slice::<Request>(data) {
        let protocol = NegotiatedProtocol {
            version: PROTOCOL_VERSION,
            legacy: false,
            capabilities: Capabilities::default(),
        };
        // Exercise local negotiation only; never transmit the imported request.
        let _ = protocol.preflight(&request);
    }
    let mut source = Session::replay(options()).unwrap();
    let metadata = Metadata::capture(&source, 1);
    let checkpoint = Checkpoint::capture(&mut source, metadata, None, &Options::default()).unwrap();
    let id = source.id();
    let mut replica = Replica::new();
    let full = || Update {
        cursor: Cursor {
            session: id,
            sequence: 0,
        },
        change: Change::Full(checkpoint.as_bytes().to_vec()),
        exit_code: None,
        exited: false,
        drained: false,
    };
    // Only locally captured snapshots enter native restoration.
    replica.apply(full()).unwrap();
    assert_ne!(replica.session().unwrap().id(), id);
    let bytes = &data[..data.len().min(MAX_OUTPUT)];
    source.feed(bytes).unwrap();
    let events: Vec<_> = bytes
        .chunks(128)
        .map(|chunk| Delta::Output(chunk.to_vec()))
        .collect();
    let sequence = events.len() as u64;
    let exited = data.first().copied().unwrap_or(0) & 1 != 0;
    let drained = data.first().copied().unwrap_or(0) & 2 != 0;
    replica
        .apply(Update {
            cursor: Cursor {
                session: id,
                sequence,
            },
            change: Change::Delta(events),
            exit_code: exited.then_some(7),
            exited,
            drained,
        })
        .unwrap();
    assert_eq!(replica.is_complete(), exited && drained);
    assert_eq!(replica.exit_code(), exited.then_some(7));
    assert_eq!(
        source.read(terminal_engine::ReadScope::Screen, terminal_engine::ReadFormat::Vt).unwrap(),
        replica.session().unwrap().read(terminal_engine::ReadScope::Screen, terminal_engine::ReadFormat::Vt).unwrap()
    );
    let stale = Update {
        cursor: Cursor {
            session: id,
            sequence: sequence + 1,
        },
        change: Change::Delta(Vec::new()),
        exit_code: None,
        exited: false,
        drained: false,
    };
    assert!(replica.apply(stale).is_err());
    assert!(replica.cursor().is_none());
    assert!(replica.session().is_err());
    replica.apply(full()).unwrap();
    assert_eq!(replica.cursor().unwrap().sequence, 0);
    assert!(!replica.is_complete());
});
