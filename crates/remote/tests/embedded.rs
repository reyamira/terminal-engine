use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::{self, Write},
    num::NonZeroUsize,
    rc::Rc,
    sync::Arc,
};
use terminal_engine::{
    HostTransport, PtySize, Scheduler, Session, SessionId, SessionOptions, SessionService,
    automation::owner::OwnerConfig,
    stream::{Data, Event, Options, Sink},
};
use terminal_engine_remote::{EmbeddedHost, Host, HostedSessions};

type Bytes = Rc<RefCell<Vec<u8>>>;

struct AppSink {
    bytes: Bytes,
    flushes: Rc<Cell<usize>>,
}

impl Sink for AppSink {
    fn event(&mut self, event: Event<'_>) -> io::Result<()> {
        if let Data::Output(bytes) = event.data {
            self.bytes.borrow_mut().extend_from_slice(bytes);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes.set(self.flushes.get() + 1);
        Ok(())
    }
}

fn source() -> (Session, Bytes, Rc<Cell<usize>>) {
    let mut source = Session::replay(SessionOptions::default()).unwrap();
    let bytes = Bytes::default();
    let flushes = Rc::new(Cell::new(0));
    source
        .start_stream(
            Options::default(),
            AppSink {
                bytes: bytes.clone(),
                flushes: flushes.clone(),
            },
        )
        .unwrap();
    source.start_document(Default::default()).unwrap();
    source.start_recording(Default::default()).unwrap();
    source
        .feed(b"\x1b]133;C\x07app-before\x1b]133;D;0\x07")
        .unwrap();
    (source, bytes, flushes)
}

fn preserve_application_capture(
    sessions: &mut impl HostedSessions,
    id: SessionId,
    host: &Host,
    embedded: &mut EmbeddedHost,
    bytes: Bytes,
    flushes: Rc<Cell<usize>>,
) {
    let mut membership = host.membership();
    embedded.share(sessions, id).unwrap();
    assert!(membership.has_changed().unwrap());
    membership.borrow_and_update();
    embedded.share(sessions, id).unwrap();
    assert!(!membership.has_changed().unwrap());
    sessions
        .with_session(id, |source| source.feed(b"during-share").unwrap())
        .unwrap();
    embedded.pump(sessions).unwrap();
    assert!(
        !membership.has_changed().unwrap(),
        "output is not membership"
    );
    assert_eq!(flushes.get(), 0);
    assert!(embedded.unshare(id));
    assert!(membership.has_changed().unwrap());
    membership.borrow_and_update();
    assert!(!embedded.unshare(id));
    assert!(!membership.has_changed().unwrap());
    embedded.share(sessions, id).unwrap();
    membership.borrow_and_update();
    embedded.shutdown();
    assert!(membership.has_changed().unwrap());
    assert!(embedded.pump(sessions).is_err());
    sessions
        .with_session(id, |source| {
            assert_eq!(source.id(), id);
            assert!(source.is_streaming());
            assert!(source.is_recording());
            assert_eq!(
                source
                    .document()
                    .unwrap()
                    .commands()
                    .next()
                    .unwrap()
                    .output
                    .text(),
                Some("app-before")
            );
            source.feed(b"after-shutdown").unwrap();
            assert_eq!(flushes.get(), 0);
            let recording = source.stop_recording().unwrap();
            let output: Vec<u8> = recording
                .events()
                .iter()
                .filter_map(|event| match &event.kind {
                    terminal_engine::recording::Event::Output { bytes } => Some(bytes.as_slice()),
                    _ => None,
                })
                .flatten()
                .copied()
                .collect();
            assert_eq!(output, *bytes.borrow());
            assert!(output.ends_with(b"during-shareafter-shutdown"));
            source.stop_stream().unwrap();
            assert_eq!(flushes.get(), 1);
        })
        .unwrap();
}

#[test]
fn embedded_rejects_unrepresentable_mailbox_capacity() {
    let scheduler = Scheduler::default();
    let mut config = OwnerConfig::default();
    config.mailbox_capacity = NonZeroUsize::MAX;
    assert!(matches!(
        Host::embedded_with_config(&scheduler, config),
        Err(terminal_engine_remote::Error::Io(error))
            if error.kind() == io::ErrorKind::InvalidInput
    ));
    assert!(matches!(
        Host::embedded_with_waker_config(Arc::new(|| {}), config),
        Err(terminal_engine_remote::Error::Io(error))
            if error.kind() == io::ErrorKind::InvalidInput
    ));
}

#[test]
fn embedded_limits_reject_overload_and_resume_one_call_per_turn() {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(source().0).unwrap();
    let mut config = OwnerConfig::default();
    config.mailbox_capacity = 2.try_into().unwrap();
    config.requests_per_turn = 1.try_into().unwrap();
    let (host, mut embedded) = Host::embedded_with_config(&scheduler, config).unwrap();
    embedded.share(&mut scheduler, id).unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut first = pin!(host.writer(id));
    let mut second = pin!(host.writer(id));
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert!(second.as_mut().poll(&mut cx).is_pending());
    assert!(matches!(
        pin!(host.writer(id)).poll(&mut cx),
        Poll::Ready(Err(terminal_engine_remote::Error::Busy))
    ));
    embedded.pump(&mut scheduler).unwrap();
    assert!(matches!(first.poll(&mut cx), Poll::Ready(Ok(None))));
    assert!(second.as_mut().poll(&mut cx).is_pending());
    embedded.pump(&mut scheduler).unwrap();
    assert!(matches!(second.poll(&mut cx), Poll::Ready(Ok(None))));
}

#[test]
fn scheduler_keeps_application_capture_and_private_sessions() {
    let (source, bytes, flushes) = source();
    let mut scheduler = Scheduler::default();
    let id = scheduler.insert(source).unwrap();
    let private = scheduler
        .insert(Session::replay(Default::default()).unwrap())
        .unwrap();
    let (host, mut embedded) = Host::embedded(&scheduler);
    let mut other = Scheduler::default();
    assert!(embedded.share(&mut other, id).is_err());
    preserve_application_capture(&mut scheduler, id, &host, &mut embedded, bytes, flushes);
    assert_eq!(scheduler.len(), 2);
    assert!(scheduler.session(private).is_some());
}

#[test]
fn session_service_keeps_direct_map_ownership_and_detects_removal() {
    let (source, bytes, flushes) = source();
    let id = source.id();
    let mut sessions = HashMap::from([(id, source)]);
    let mut service = SessionService::default();
    let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    service.set_waker(notify.clone());
    let (host, mut embedded) = Host::embedded_with_waker(notify);
    service.service(sessions.values_mut());
    preserve_application_capture(&mut sessions, id, &host, &mut embedded, bytes, flushes);
    assert_eq!(service.service(sessions.values_mut())[0].id, id);

    let (host, mut embedded) = Host::embedded_with_waker(Arc::new(|| {}));
    let mut membership = host.membership();
    embedded.share(&mut sessions, id).unwrap();
    membership.borrow_and_update();
    let mut removed = sessions.remove(&id).unwrap();
    embedded.pump(&mut sessions).unwrap();
    assert!(membership.has_changed().unwrap());
    assert!(!embedded.unshare(id));
    removed.feed(b"still-app-owned").unwrap();
    assert_eq!(removed.id(), id);
}

#[derive(Clone, Default)]
struct Transport(Bytes);
impl Write for Transport {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl HostTransport for Transport {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn independent_observers_never_inherit_primary_input_consent() {
    let transport = Transport::default();
    let mut source = Session::attach(Default::default(), transport.clone()).unwrap();
    source
        .start_stream(
            {
                let mut options: Options = Options::default();
                options.input = true;
                options.replies = true;
                options.delivery = true;
                options
            },
            |_: Event<'_>| Ok(()),
        )
        .unwrap();
    let observed = Bytes::default();
    let sink = observed.clone();
    let subscription = source.observe_output(move |event| match event.data {
        Data::Output(bytes) => sink.borrow_mut().extend_from_slice(bytes),
        Data::Input(..) | Data::Reply(..) | Data::Delivered(..) => {
            panic!("private input reached output observer")
        }
        _ => {}
    });
    source.send(b"private-input").unwrap();
    source.report_attached_delivery(13).unwrap();
    source.feed(b"\x1b[6n").unwrap();
    source.stop_stream().unwrap();
    assert!(!source.is_streaming());
    source.feed(b"independent").unwrap();
    assert_eq!(&*observed.borrow(), b"\x1b[6nindependent");
    assert!(transport.0.borrow().starts_with(b"private-input"));
    assert_eq!(Rc::strong_count(&observed), 2);
    drop(subscription);
    assert_eq!(
        Rc::strong_count(&observed),
        1,
        "unsubscribe releases captured output immediately"
    );
    source.feed(b"not-observed").unwrap();
    assert_eq!(&*observed.borrow(), b"\x1b[6nindependent");
}
