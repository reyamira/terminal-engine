use super::*;
use crate::collaboration::Command;
#[test]
fn approval_transfers_the_real_lease_and_owner_revocation_preserves_observers() {
    let (mut host, session, _) = owner();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    for id in [first, second] {
        respond(&mut host, id, Request::Attach { session }).unwrap();
    }
    respond(&mut host, first, Request::Claim).unwrap();
    let old_lease = host.connections[&first].writer.unwrap();
    let Response::Collaboration(requested) = respond(
        &mut host,
        second,
        Request::Collaborate(Command::RequestControl),
    )
    .unwrap() else {
        panic!("snapshot")
    };
    let request = requested.requests[0].id;
    respond(
        &mut host,
        first,
        Request::Collaborate(Command::DecideControl {
            request,
            approve: true,
        }),
    )
    .unwrap();
    assert!(host.attachments.validate_writer(&old_lease).is_err());
    assert!(host.writer(first, Access::ALL).is_err());
    assert_eq!(host.writer(second, Access::ALL).unwrap(), session);
    let (reply, _) = oneshot::channel();
    host.dispatch(&mut Call {
        connection: first,
        peer: peer(1),
        access: Access::ALL,
        request: HostRequest::RevokeControl(session),
        expected: None,
        reply,
    })
    .unwrap();
    assert!(host.writer(second, Access::ALL).is_err());
    let Response::Collaboration(snapshot) =
        respond(&mut host, first, Request::Collaboration).unwrap()
    else {
        panic!("snapshot")
    };
    assert_eq!(snapshot.writer, None);
    assert_eq!(snapshot.participants.len(), 2);
    respond(&mut host, first, Request::Claim).unwrap();
    let (reply, _) = oneshot::channel();
    host.controls.lock().unwrap().push(Disconnect {
        connection: first,
        reply,
    });
    host.drain_controls();
    let Response::Collaboration(snapshot) =
        respond(&mut host, second, Request::Collaboration).unwrap()
    else {
        panic!("snapshot")
    };
    assert_eq!(snapshot.writer, None);
    assert_eq!(snapshot.participants.len(), 1);
}
