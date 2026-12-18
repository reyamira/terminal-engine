use super::*;
use crate::artifact::{Id, Kind, Manifest, Range};
use irpc::util::{AsyncReadVarintExt, WriteVarintExt};
use serde::de::DeserializeOwned;
use terminal_engine::{InputDeliveryState, KeyAction, KeyInput, PhysicalKey};

fn session() -> SessionId {
    serde_json::from_str("\"00000000-0000-0000-0000-000000000001\"").unwrap()
}

fn cursor() -> Cursor {
    Cursor {
        session: session(),
        sequence: 7,
    }
}

// Exercise the actual Postcard implementation used by local irpc, without
// depending on Postcard directly. The length prefix is not the enum identifier.
async fn serialized_with_identifier<T: Serialize>(identifier: u64, value: &T) -> Vec<u8> {
    let mut bytes = Vec::new();
    WriteVarintExt::write_length_prefixed(&mut bytes, value).unwrap();
    let mut payload = bytes.as_slice();
    let size = payload.read_varint_u64().await.unwrap().unwrap();
    assert_eq!(size as usize, payload.len());
    assert_eq!(
        payload.read_varint_u64().await.unwrap(),
        Some(identifier),
        "{}: {}",
        std::any::type_name::<T>(),
        serde_json::to_value(value).unwrap(),
    );
    bytes
}

async fn assert_identifier<T: Serialize + DeserializeOwned>(identifier: u64, value: T) {
    let bytes = serialized_with_identifier(identifier, &value).await;

    // This also checks the derived decoder, including each variant's payload.
    let decoded: T = bytes
        .as_slice()
        .read_length_prefixed(bytes.len())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(decoded).unwrap(),
        serde_json::to_value(value).unwrap(),
    );
}

#[tokio::test]
async fn request_identifiers_preserve_published_68ba120_tags() {
    let id = Uuid::from_u128(2);
    let requests = [
        (0, Request::List),
        (1, Request::Attach { session: session() }),
        (2, Request::Claim),
        (3, Request::Release),
        (
            4,
            Request::Sync {
                since: Some(cursor()),
            },
        ),
        (5, Request::Watch { since: cursor() }),
        (
            6,
            Request::View {
                since: Some(cursor()),
            },
        ),
        (7, Request::ViewWatch { since: cursor() }),
        (
            8,
            Request::Input {
                id,
                bytes: vec![0, 255],
            },
        ),
        (9, Request::Receipt { id }),
        (
            10,
            Request::Resize {
                columns: 80,
                rows: 24,
            },
        ),
        (
            11,
            Request::History {
                after: Some(3),
                limit: 4,
            },
        ),
        (12, Request::Checkpoint),
        (
            13,
            Request::Export {
                kind: Kind::Recording,
            },
        ),
        (
            14,
            Request::Artifact {
                id: Id([3; 32]),
                offset: 5,
            },
        ),
        (
            15,
            Request::Download {
                name: "file".into(),
                offset: 6,
            },
        ),
        (
            16,
            Request::Upload {
                name: "file".into(),
                offset: 7,
                bytes: vec![0, 255],
                finish: true,
            },
        ),
        (
            17,
            Request::Key {
                id,
                event: KeyInput {
                    action: KeyAction::Press,
                    physical_key: PhysicalKey::Enter,
                    modifiers: 0,
                    consumed_modifiers: 0,
                    unshifted_codepoint: None,
                    text: String::new(),
                    composing: false,
                },
            },
        ),
        // Extensions must follow every published identifier.
        (18, Request::Semantic),
        (
            19,
            Request::SemanticWatch {
                since: Some(SemanticCursor {
                    session: session(),
                    revision: 8,
                    enabled: true,
                }),
            },
        ),
        (
            25,
            Request::Paste {
                id,
                bytes: b"approved\n".to_vec(),
                approved: true,
                bracketed: true,
            },
        ),
        (
            26,
            Request::Mouse {
                id,
                event: terminal_engine::MouseInput {
                    action: "press".into(),
                    button: "left".into(),
                    column: 0,
                    row: 0,
                    column_fraction: 0.5,
                    row_fraction: 0.5,
                    modifiers: 0,
                },
            },
        ),
        (27, Request::Focus { id, focused: true }),
    ];
    for (identifier, request) in requests {
        assert_identifier(identifier, request).await;
    }
}

#[tokio::test]
async fn response_identifiers_preserve_published_68ba120_tags() {
    let responses = [
        (0, Response::Sessions(vec![session()])),
        (1, Response::Attached(session())),
        (2, Response::Ok),
        (
            3,
            Response::Update(Update {
                cursor: cursor(),
                change: Change::Delta(vec![Delta::Drained]),
                exit_code: Some(0),
                drained: true,
                exited: true,
            }),
        ),
        (4, Response::Input(InputStatus::Unknown)),
        (
            5,
            Response::History(History {
                entries: vec![],
                evicted: 3,
                more: true,
            }),
        ),
        (6, Response::Checkpoint(vec![0, 255])),
        (
            7,
            Response::Export(Manifest {
                session: session(),
                kind: Kind::Checkpoint,
                id: Id([3; 32]),
                size: 2,
                chunks: vec![Id([4; 32])],
            }),
        ),
        (
            8,
            Response::Artifact(Range {
                id: Id([3; 32]),
                offset: 5,
                bytes: vec![0, 255],
            }),
        ),
        (
            9,
            Response::Chunk {
                offset: 6,
                bytes: vec![0, 255],
                eof: true,
            },
        ),
        (10, Response::Uploaded { offset: 7 }),
        (11, Response::Failure("denied".into())),
        (12, Response::Uncertain("disconnected".into())),
        (
            13,
            Response::Semantic {
                session: session(),
                intelligence: terminal_engine::TerminalIntelligence::default(),
                active_command_id: Some(1),
                commands: vec![],
            },
        ),
        (
            14,
            Response::SemanticUpdate(SemanticUpdate {
                cursor: SemanticCursor {
                    session: session(),
                    revision: 8,
                    enabled: true,
                },
                timeline: terminal_engine::SemanticTimelineBatch {
                    entries: vec![],
                    next_revision: 8,
                    oldest_revision: 1,
                    gap: true,
                    enabled: true,
                },
                snapshot: Some(SemanticSnapshot {
                    intelligence: terminal_engine::TerminalIntelligence::default(),
                    active_command_id: Some(1),
                    commands: vec![],
                }),
            }),
        ),
        (
            16,
            Response::EngineFailure(
                terminal_engine::Error::new(terminal_engine::ErrorKind::Rejected, "rejected")
                    .into(),
            ),
        ),
        (17, Response::RemoteFailure(crate::Error::Busy.into())),
    ];
    for (identifier, response) in responses {
        assert_identifier(identifier, response).await;
    }
}

#[tokio::test]
async fn nested_protocol_identifiers_preserve_published_68ba120_tags() {
    assert_identifier(0, Change::Full(vec![0, 255])).await;
    assert_identifier(1, Change::Delta(vec![])).await;
    assert_identifier(0, Delta::Output(vec![0, 255])).await;
    assert_identifier(
        1,
        Delta::Resize {
            columns: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        },
    )
    .await;
    assert_identifier(2, Delta::Exit { code: Some(1) }).await;
    assert_identifier(3, Delta::Drained).await;
    assert_identifier(0, InputStatus::Unknown).await;
    assert_identifier(
        1,
        InputStatus::Accepted {
            receipt: InputReceipt {
                session_id: session(),
                start: 1,
                end: 3,
            },
            delivery: InputDelivery {
                accepted_bytes: 2,
                delivered_bytes: 1,
                state: InputDeliveryState::Pending,
            },
        },
    )
    .await;
    assert_identifier(0, Kind::Checkpoint).await;
    assert_identifier(1, Kind::Recording).await;
    assert_identifier(0, KeyAction::Press).await;
    assert_identifier(1, KeyAction::Repeat).await;
    assert_identifier(2, KeyAction::Release).await;
    assert_identifier(0, InputDeliveryState::Pending).await;
    assert_identifier(1, InputDeliveryState::Delivered).await;
    assert_identifier(2, InputDeliveryState::Closed).await;
    assert_identifier(
        0,
        NegotiationReply::Supported(NegotiatedProtocol {
            version: PROTOCOL_VERSION,
            legacy: false,
            capabilities: Capabilities::default(),
        }),
    )
    .await;
    assert_identifier(1, NegotiationReply::Unsupported).await;
}

#[tokio::test]
async fn shared_signal_identifiers_preserve_published_68ba120_tags() {
    use terminal_engine::{InteractiveApplicationState, SignalTransitionKind};

    // Adjacent serde tagging still uses positional identifiers in Postcard.
    // New signals must not shift the published lifecycle and notification tags.
    let signals = [
        (7, SignalTransitionKind::Reset),
        (8, SignalTransitionKind::Acknowledge),
        (9, SignalTransitionKind::Exited(2)),
        (10, SignalTransitionKind::Title),
        (11, SignalTransitionKind::Cwd),
        (12, SignalTransitionKind::Bell),
        (13, SignalTransitionKind::Notification),
        (
            14,
            SignalTransitionKind::InteractiveApplication(InteractiveApplicationState::default()),
        ),
    ];
    for (identifier, signal) in signals {
        // Postcard cannot decode Serde's adjacent content representation.
        // Its serialized identifier still forms a compatibility contract.
        serialized_with_identifier(identifier, &signal).await;
    }
}

#[tokio::test]
async fn collaboration_requests_round_trip_through_local_rpc_encoding() {
    use crate::collaboration::{Command, Point, Selection};
    assert_identifier(20, Request::Collaboration).await;
    assert_identifier(
        21,
        Request::CollaborationWatch {
            since: Some(crate::collaboration::Cursor {
                session: session(),
                incarnation: Uuid::from_u128(3),
                revision: 7,
            }),
        },
    )
    .await;
    assert_identifier(
        23,
        Request::AttachControlled {
            session: session(),
            write: false,
            expires: Some(123),
        },
    )
    .await;
    assert_identifier(24, Request::DetachIdle).await;
    let id = Uuid::from_u128(4);
    let point = Point { row: 1, column: 2 };
    let selection = Selection {
        start: point,
        end: point,
    };
    for command in [
        Command::Presence {
            name: "peer".into(),
        },
        Command::Cursor { point: Some(point) },
        Command::Selection {
            selection: Some(selection),
        },
        Command::RequestControl,
        Command::CancelControl,
        Command::DecideControl {
            request: id,
            approve: true,
        },
        Command::Handoff { participant: id },
        Command::Annotate {
            id,
            selection,
            text: "note".into(),
        },
        Command::RemoveAnnotation { id },
        Command::Notify {
            participant: Some(id),
            text: "notice".into(),
        },
    ] {
        assert_identifier(22, Request::Collaborate(command)).await;
    }
}
