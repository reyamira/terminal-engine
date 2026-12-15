use super::Session;
use crate::{HostTransport, MouseInput, PtySize, SessionOptions, input};
use std::{
    cell::RefCell,
    io::{self, Write},
    rc::Rc,
};

struct Host(Rc<RefCell<Vec<u8>>>);

impl Write for Host {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl HostTransport for Host {
    fn resize(&mut self, _: PtySize) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn keyboard_budget_rejection_preserves_composition_and_input() {
    let writes = Rc::new(RefCell::new(Vec::new()));
    let mut session = Session::attach(SessionOptions::default(), Host(writes.clone())).unwrap();
    session.set_preedit("composing").unwrap();
    assert_eq!(
        session
            .keyboard_with_budget(input::agent_key("enter").unwrap(), 0)
            .unwrap(),
        None,
    );
    assert!(writes.borrow().is_empty());
    assert_eq!(session.renderer.frame.preedit, "composing");
    assert_eq!(
        session
            .keyboard_with_budget(input::agent_key("enter").unwrap(), 1)
            .unwrap(),
        Some(1),
    );
    assert_eq!(&*writes.borrow(), b"\r");
}

fn motion() -> MouseInput {
    MouseInput {
        action: "move".into(),
        button: "none".into(),
        column: 0,
        row: 0,
        column_fraction: 0.5,
        row_fraction: 0.5,
        modifiers: 0,
    }
}

#[test]
fn rejected_mouse_motion_does_not_suppress_the_next_real_report() {
    let writes = Rc::new(RefCell::new(Vec::new()));
    let mut session = Session::attach(SessionOptions::default(), Host(writes.clone())).unwrap();
    session.feed(b"\x1b[?1003h\x1b[?1006h").unwrap();
    assert_eq!(session.mouse_with_budget(motion(), 0).unwrap(), None);
    assert!(writes.borrow().is_empty());
    assert_eq!(session.mouse_buttons, 0);
    let report = b"\x1b[<35;1;1M";
    assert_eq!(
        session.mouse_with_budget(motion(), report.len()).unwrap(),
        Some(report.len()),
    );
    assert_eq!(&*writes.borrow(), report);
    assert_eq!(session.mouse_with_budget(motion(), 0).unwrap(), Some(0));
    assert_eq!(&*writes.borrow(), report);
}
