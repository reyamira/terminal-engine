use crate::{Cursor, Delta, SessionId};
use std::{cell::Cell, collections::VecDeque, rc::Rc};
use terminal_engine::stream;

const MAX_EVENTS: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
// Projected checkpoints cannot continue the original terminal's delta stream.
// Keep both cursor ranges exactly representable by JSON clients using doubles.
pub(super) const PROJECTED_SEQUENCE: u64 = 1 << 52;

impl Cursor {
    /// Visible-only checkpoints and normal history have separate cursor ranges.
    /// Compare sequence numbers only within the same session and projection.
    pub fn is_projected(self) -> bool {
        self.sequence & PROJECTED_SEQUENCE != 0
    }
}

pub(super) struct Journal {
    pub sequence: u64,
    pub exit_code: Option<i32>,
    pub exited: bool,
    pub drained: bool,
    pub dirty: bool,
    pub changed: tokio::sync::watch::Sender<()>,
    pub semantic_changed: tokio::sync::watch::Sender<()>,
    pub semantic_state: (u64, bool),
    #[cfg(feature = "delivery-store")]
    pub checkpoint: Option<crate::delivery::CheckpointRef>,
    events: VecDeque<(u64, Delta)>,
    bytes: usize,
    clock: Option<Rc<Cell<u64>>>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            sequence: 0,
            exit_code: None,
            exited: false,
            drained: false,
            dirty: false,
            changed: tokio::sync::watch::channel(()).0,
            semantic_changed: tokio::sync::watch::channel(()).0,
            semantic_state: (0, false),
            #[cfg(feature = "delivery-store")]
            checkpoint: None,
            events: VecDeque::new(),
            bytes: 0,
            clock: None,
        }
    }
}

impl Journal {
    pub(super) fn with_clock(clock: Rc<Cell<u64>>) -> Self {
        let mut journal = Self {
            sequence: clock.get(),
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
        // Each live journal is contiguous. The shared high-water mark only seeds
        // a new share above all old cursors, without retaining removed session IDs.
        self.sequence = self
            .sequence
            .checked_add(1)
            .filter(|sequence| *sequence < PROJECTED_SEQUENCE)
            .expect("stream sequence exhausted");
        if let Some(clock) = &self.clock {
            clock.set(clock.get().max(self.sequence));
        }
    }

    pub fn deltas(&self, session: SessionId, since: Option<Cursor>) -> Option<Vec<Delta>> {
        let since = since?;
        if since.session != session || since.is_projected() || since.sequence > self.sequence {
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
    fn interleaved_generations_keep_contiguous_exact_json_cursors() {
        let clock = Rc::new(Cell::new(PROJECTED_SEQUENCE - 8));
        let mut first = Journal::with_clock(clock.clone());
        let first_base = first.sequence;
        let mut second = Journal::with_clock(clock.clone());
        first.push(Delta::Output(b"first".to_vec()));
        second.push(Delta::Output(b"second".to_vec()));
        first.push(Delta::Output(b"tail".to_vec()));
        assert_eq!(first.sequence, first_base + 2);
        let previous = first.sequence;
        drop(first);
        let replacement = Journal::with_clock(clock);
        assert!(replacement.sequence > previous);
        for sequence in [second.sequence, replacement.sequence] {
            for sequence in [sequence, sequence | PROJECTED_SEQUENCE] {
                let json = serde_json::to_string(&sequence).unwrap();
                let value: f64 = serde_json::from_str(&json).unwrap();
                assert_eq!(value as u64, sequence);
            }
        }
    }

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
