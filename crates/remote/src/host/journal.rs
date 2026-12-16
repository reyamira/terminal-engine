use crate::{Cursor, Delta, SessionId};
use std::{cell::Cell, collections::VecDeque, rc::Rc};
use terminal_engine::stream;

const MAX_EVENTS: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
// Projected checkpoints cannot continue the original terminal's delta stream.
// Keep both cursor ranges exactly representable by JSON clients using doubles.
pub(super) const PROJECTED_SEQUENCE: u64 = 1 << 52;

#[derive(Default)]
pub(super) struct Journal {
    pub sequence: u64,
    pub exit_code: Option<i32>,
    pub exited: bool,
    pub drained: bool,
    pub dirty: bool,
    events: VecDeque<(u64, Delta)>,
    bytes: usize,
    clock: Option<Rc<Cell<u64>>>,
}

impl Journal {
    pub(super) fn with_clock(clock: Rc<Cell<u64>>) -> Self {
        let mut journal = Self {
            clock: Some(clock),
            ..Default::default()
        };
        journal.advance();
        journal
    }

    pub fn event(&mut self, event: stream::Event<'_>) {
        if let stream::Data::Output(bytes) = event.data
            && bytes.len() > MAX_BYTES
        {
            self.advance();
            self.dirty = true;
            self.events.clear();
            self.bytes = 0;
            return;
        }
        let delta = match event.data {
            stream::Data::Output(bytes) => Delta::Output(bytes.to_vec()),
            stream::Data::Resize(size) => Delta::Resize {
                columns: size.columns.into(),
                rows: size.rows.into(),
                cell_width: u32::from(size.width) / u32::from(size.columns),
                cell_height: u32::from(size.height) / u32::from(size.rows),
            },
            stream::Data::Exit(exit) => {
                self.exit_code = Some(exit.exit_code());
                self.exited = true;
                Delta::Exit {
                    code: self.exit_code,
                }
            }
            stream::Data::Drained => {
                self.drained = true;
                Delta::Drained
            }
            _ => return,
        };
        self.push(delta);
    }

    fn push(&mut self, delta: Delta) {
        self.advance();
        self.dirty = true;
        let bytes = weight(&delta);
        if bytes > MAX_BYTES {
            self.events.clear();
            self.bytes = 0;
            return;
        }
        while self.events.len() >= MAX_EVENTS || self.bytes + bytes > MAX_BYTES {
            self.bytes -= weight(&self.events.pop_front().unwrap().1);
        }
        self.bytes += bytes;
        self.events.push_back((self.sequence, delta));
    }
    fn advance(&mut self) {
        self.sequence = self
            .clock
            .as_ref()
            .map_or(self.sequence, |clock| clock.get())
            .checked_add(1)
            .filter(|sequence| *sequence < PROJECTED_SEQUENCE)
            .expect("stream sequence exhausted");
        if let Some(clock) = &self.clock {
            clock.set(self.sequence);
        }
    }

    pub fn deltas(&self, session: SessionId, since: Option<Cursor>) -> Option<Vec<Delta>> {
        let since = since?;
        if since.session != session
            || since.sequence & PROJECTED_SEQUENCE != 0
            || since.sequence > self.sequence
        {
            return None;
        }
        let oldest = self
            .events
            .front()
            .map_or(self.sequence, |(seq, _)| seq - 1);
        if since.sequence < oldest {
            return None;
        }
        Some(
            self.events
                .iter()
                .filter(|(seq, _)| *seq > since.sequence)
                .map(|(_, delta)| delta.clone())
                .collect(),
        )
    }
}

fn weight(delta: &Delta) -> usize {
    match delta {
        Delta::Output(bytes) => bytes.len(),
        _ => std::mem::size_of::<Delta>(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversize_gap_never_returns_a_partial_delta_tail() {
        let session = serde_json::from_value(serde_json::json!(uuid::Uuid::new_v4())).unwrap();
        let mut journal = Journal::default();
        journal.push(Delta::Output(vec![0; MAX_BYTES + 1]));
        journal.push(Delta::Output(b"tail".to_vec()));
        assert!(
            journal
                .deltas(
                    session,
                    Some(Cursor {
                        session,
                        sequence: 0
                    })
                )
                .is_none()
        );
        assert_eq!(
            journal
                .deltas(
                    session,
                    Some(Cursor {
                        session,
                        sequence: 1
                    })
                )
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn count_gap_requires_full_state() {
        let session = serde_json::from_value(serde_json::json!(uuid::Uuid::new_v4())).unwrap();
        let mut journal = Journal::default();
        for _ in 0..=MAX_EVENTS {
            journal.push(Delta::Output(vec![0]));
        }
        assert!(
            journal
                .deltas(
                    session,
                    Some(Cursor {
                        session,
                        sequence: 0
                    })
                )
                .is_none()
        );
        assert_eq!(
            journal
                .deltas(
                    session,
                    Some(Cursor {
                        session,
                        sequence: 1
                    })
                )
                .unwrap()
                .len(),
            MAX_EVENTS
        );
    }

    #[test]
    fn exit_before_tail_output_does_not_mark_stream_drained() {
        let session = serde_json::from_value(serde_json::json!(uuid::Uuid::new_v4())).unwrap();
        let mut journal = Journal::default();
        let at = std::time::Instant::now();
        journal.event(stream::Event {
            sequence: 1,
            at,
            data: stream::Data::Exit(terminal_engine::ProcessTermination::Exited { code: 7 }),
        });
        assert!(journal.exited);
        assert!(!journal.drained);
        journal.event(stream::Event {
            sequence: 2,
            at,
            data: stream::Data::Output(b"tail"),
        });
        journal.event(stream::Event {
            sequence: 3,
            at,
            data: stream::Data::Drained,
        });
        let deltas = journal
            .deltas(
                session,
                Some(Cursor {
                    session,
                    sequence: 0,
                }),
            )
            .unwrap();
        assert!(
            matches!(deltas.as_slice(), [Delta::Exit { code: Some(7) }, Delta::Output(bytes), Delta::Drained] if bytes == b"tail")
        );
        assert!(journal.drained);
        assert_eq!(journal.sequence, 3);
    }
}
