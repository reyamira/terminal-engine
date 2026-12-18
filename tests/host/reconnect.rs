use super::Host;
use std::{num::NonZeroUsize, time::Instant};
use terminal_engine::{
    Session, SessionOptions,
    attachment::{AttachmentRegistry, StateSync, WriterLease},
    document::{Options, Reference},
    interaction::{
        IgnoreReason, InteractionController, InteractionEffect as Effect,
        InteractionEvent as Event, InteractionTarget,
    },
};

#[test]
fn reconnect_recovers_public_history_but_not_pending_input()
-> Result<(), Box<dyn std::error::Error>> {
    let host = Host::default();
    let mut session = Session::attach(SessionOptions::default(), host.clone())?;
    let id = session.id();
    session.start_document({
        let mut options: Options = Options::default();
        options.max_commands = 2;
        options
    })?;
    // Publish references, not a second copy of sensitive command text.
    let mut clients = AttachmentRegistry::new(NonZeroUsize::new(1).unwrap());
    clients.insert(id, None);
    let first = clients.attach(id)?;
    let old = clients.claim_writer(&first)?;
    let cursor = clients.cursor(&first)?;
    let mut controller = InteractionController::for_session(&session);
    let mut dispatch = |session: &mut Session,
                        clients: &AttachmentRegistry<Option<Reference>, Reference>,
                        lease: &WriterLease,
                        event| {
        controller.handle_with_lease(
            InteractionTarget::Session(session),
            event,
            Instant::now(),
            clients,
            lease,
        )
    };
    dispatch(&mut session, &clients, &old, Event::Focus(true))?;
    let Effect::ReadClipboard(token) = dispatch(&mut session, &clients, &old, Event::RequestPaste)?
    else {
        panic!("expected a clipboard request");
    };
    let provide = Event::ProvidePaste {
        token,
        bytes: b"pending\n".to_vec(),
    };
    assert!(matches!(
        dispatch(&mut session, &clients, &old, provide)?,
        Effect::ReviewPaste { .. }
    ));
    clients.disconnect(&first)?;

    // Overflow both the journal and the document while the writer is offline.
    for (capture, output) in [
        (true, b"previous".as_slice()),
        (false, b"secret"),
        (true, b"public"),
    ] {
        session.set_document_capture(capture);
        session.feed(b"\x1b]133;C\x07")?;
        session.feed(output)?;
        session.feed(b"\x1b]133;D;0\x07\r\n")?;
        let latest = session
            .document()
            .unwrap()
            .commands()
            .next_back()
            .unwrap()
            .reference;
        clients.publish(id, Some(latest), latest)?;
    }
    let second = clients.attach(id)?;
    let StateSync::Full {
        state: Some(latest),
        ..
    } = clients.sync(&second, Some(cursor))?
    else {
        panic!("a journal gap requires a full state");
    };
    let document = session.stop_document().unwrap();
    assert_eq!(document.resolve(*latest), Some("public"));
    assert_eq!(document.gaps().evicted_commands, 1);
    assert!(document.search("secret").next().is_none());
    assert!(!String::from_utf8(document.to_json()?)?.contains("secret"));

    let new = clients.claim_writer(&second)?;
    dispatch(&mut session, &clients, &new, Event::Focus(true))?;
    let approve = || Event::DecidePaste {
        token,
        accept: true,
    };
    assert!(matches!(
        dispatch(&mut session, &clients, &old, approve())?,
        Effect::Ignored(IgnoreReason::ReadOnly)
    ));
    assert!(matches!(
        dispatch(&mut session, &clients, &new, approve())?,
        Effect::Ignored(IgnoreReason::StalePaste)
    ));
    dispatch(&mut session, &clients, &new, Event::CommitText("ok".into()))?;
    assert_eq!(host.bytes.borrow().as_slice(), b"ok");
    Ok(())
}
