use super::*;
use crate::{FrameOptions, ScrollNavigation, SelectionInput, View};

struct Packet {
    delta: Value,
    full: Value,
}

struct Observer {
    view: View,
    options: FrameOptions,
    cursor: FrameDeltaCursor,
    accepted: Option<FrameDeltaToken>,
    frame: Option<Value>,
}

impl Observer {
    fn new(view: View, overscan: u16) -> Self {
        Self {
            view,
            options: FrameOptions {
                overscan_above: overscan,
                overscan_below: overscan,
            },
            cursor: FrameDeltaCursor::new(),
            accepted: None,
            frame: None,
        }
    }

    fn capture(&mut self) -> Packet {
        let delta = self
            .view
            .frame_delta_with_options(&mut self.cursor, self.options)
            .unwrap();
        let delta = serde_json::to_value(delta).unwrap();
        // A delayed packet must match its own view before intervening output.
        let full =
            serde_json::to_value(self.view.frame_with_options(self.options).unwrap()).unwrap();
        Packet { delta, full }
    }

    fn accept(&mut self, packet: Packet) {
        let base: Option<FrameDeltaToken> =
            serde_json::from_value(packet.delta["base"].clone()).unwrap();
        if base.is_some() {
            assert_eq!(base, self.accepted, "wrong observer baseline");
        }
        let token = serde_json::from_value(packet.delta["token"].clone()).unwrap();
        apply_wire(&mut self.frame, packet.delta);
        assert_eq!(self.frame.as_ref(), Some(&packet.full));
        self.accepted = Some(token);
    }

    fn deliver(&mut self) {
        let packet = self.capture();
        self.accept(packet);
    }
}

#[test]
fn generated_two_observer_delivery_traces_reconstruct_capture_time_views() {
    #[derive(Debug)]
    enum Mutation {
        Output,
        Select,
        Scroll,
        Resize,
    }
    use Mutation::*;
    // Rotate mutation order and alternate which observer falls behind. The test
    // harness retains the trace prefix on failure, including wire-applier panics.
    for rotation in 0..4 {
        let mut owner = session(8, 3);
        owner
            .feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven")
            .unwrap();
        let mut observers = [
            Observer::new(owner.view().unwrap(), 1),
            Observer::new(owner.view().unwrap(), 2),
        ];
        for observer in &mut observers {
            observer.deliver();
        }
        let mut mutations = [Output, Select, Scroll, Resize];
        mutations.rotate_left(rotation);
        for round in 0..3 {
            let lagging = (rotation + round) % 2;
            let other = 1 - lagging;
            for (step, mutation) in mutations.iter().enumerate() {
                eprintln!(
                    "rotation={rotation} round={round} observer={lagging} action={mutation:?}"
                );
                let view = &mut observers[lagging].view;
                match *mutation {
                    Output => owner
                        .feed("\r\n\x1b[31m界e\u{301}\x1b[0m".as_bytes())
                        .unwrap(),
                    Select => {
                        view.select(SelectionInput {
                            kind: "range".into(),
                            column: 1,
                            row: 0,
                            end_column: Some(4),
                            end_row: Some(1),
                            rectangle: round % 2 == 0,
                        })
                        .unwrap();
                    }
                    Scroll => {
                        view.scroll(ScrollNavigation::Top).unwrap();
                    }
                    Resize => owner
                        .resize(6 + round as u32, 4 + round as u32 % 2, 1, 1)
                        .unwrap(),
                };
                observers[(step + lagging) % 2].deliver();
            }
            eprintln!("hold, output, deliver to {other}, deliver held to {lagging}");
            let held = observers[lagging].capture();
            owner.feed(b"\r\nnew").unwrap();
            observers[other].deliver();
            observers[lagging].accept(held);

            eprintln!("drop, scroll, deliver to {other}, resume stale observer {lagging}");
            drop(observers[lagging].capture());
            observers[lagging]
                .view
                .scroll(ScrollNavigation::Bottom)
                .unwrap();
            observers[other].deliver();
            let observer = &mut observers[lagging];
            assert_ne!(observer.cursor.token(), observer.accepted);
            assert!(!observer.cursor.resume_from(observer.accepted));
            let reset = observer.capture();
            assert!(reset.delta["base"].is_null());
            observer.accept(reset);
        }
    }
}
