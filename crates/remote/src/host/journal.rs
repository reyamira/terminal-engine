use crate::{Cursor, Delta, SessionId};
use crate::{Error, Result, images};
use std::{cell::Cell, collections::VecDeque, rc::Rc};
use std::{collections::BTreeMap, sync::Arc};
use terminal_engine::stream;

const MAX_EVENTS: usize = 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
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
    image_batches: VecDeque<(u64, images::Batch)>,
    image_bytes: usize,
    last_output: Option<(u64, u64)>,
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
            image_batches: VecDeque::new(),
            image_bytes: 0,
            last_output: None,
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
        if let stream::Data::Images {
            output_sequence,
            images,
        } = event.data
        {
            self.capture_images(output_sequence, images);
            return;
        }
        if let stream::Data::Output(bytes) = event.data
            && bytes.len() > MAX_BYTES
        {
            self.advance();
            self.dirty = true;
            self.events.clear();
            self.bytes = 0;
            self.image_batches.clear();
            self.image_bytes = 0;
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
        if matches!(event.data, stream::Data::Output(_)) {
            self.last_output = Some((event.sequence, self.sequence));
        }
    }

    fn push(&mut self, delta: Delta) {
        self.advance();
        self.dirty = true;
        let bytes = weight(&delta);
        if bytes > MAX_BYTES {
            self.events.clear();
            self.image_batches.clear();
            self.image_bytes = 0;
            self.bytes = 0;
            return;
        }
        while self.events.len() >= MAX_EVENTS || self.bytes + bytes > MAX_BYTES {
            self.bytes -= weight(&self.events.pop_front().unwrap().1);
        }
        self.bytes += bytes;
        self.events.push_back((self.sequence, delta));
        self.prune_images();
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
                .map(|(sequence, delta)| match delta {
                    Delta::Output(bytes)
                        if self
                            .image_batches
                            .binary_search_by_key(sequence, |(seq, _)| *seq)
                            .is_ok() =>
                    {
                        Delta::OutputWithImages(bytes.clone())
                    }
                    _ => delta.clone(),
                })
                .collect(),
        )
    }

    fn prune_images(&mut self) {
        let oldest = self
            .events
            .front()
            .map_or(self.sequence + 1, |(sequence, _)| *sequence);
        while self
            .image_batches
            .front()
            .is_some_and(|(sequence, _)| *sequence < oldest)
        {
            let (_, batch) = self.image_batches.pop_front().unwrap();
            self.image_bytes -= batch.blobs.values().map(|bytes| bytes.len()).sum::<usize>();
        }
    }

    fn capture_images(
        &mut self,
        output_sequence: u64,
        acquired: &[terminal_engine::ImageTransfer],
    ) {
        let Some((source, sequence)) = self.last_output else {
            return;
        };
        if source != output_sequence || acquired.is_empty() {
            return;
        }
        let mut transfers = Vec::with_capacity(acquired.len());
        let mut blobs = BTreeMap::new();
        let mut bytes = 0usize;
        for transfer in acquired {
            let Ok(encoded) = postcard::to_stdvec(&transfer.image) else {
                self.events.clear();
                self.bytes = 0;
                self.prune_images();
                return;
            };
            bytes = bytes.saturating_add(encoded.len());
            if bytes > MAX_IMAGE_BYTES || acquired.len() > 1024 {
                self.events.clear();
                self.bytes = 0;
                self.prune_images();
                return;
            }
            let id = *blake3::hash(&encoded).as_bytes();
            transfers.push(images::Transfer {
                offset: transfer.offset,
                id,
            });
            let resource = self
                .image_batches
                .iter()
                .find_map(|(_, batch)| batch.blobs.get(&id).cloned())
                .unwrap_or_else(|| Arc::from(encoded));
            blobs.entry(id).or_insert(resource);
        }
        let bytes = blobs
            .values()
            .map(|bytes: &Arc<[u8]>| bytes.len())
            .sum::<usize>();
        self.image_bytes += bytes;
        self.image_batches.push_back((
            sequence,
            images::Batch {
                records: vec![images::Record {
                    sequence,
                    transfers,
                }],
                blobs,
                ..Default::default()
            },
        ));
        while self.image_bytes > MAX_IMAGE_BYTES {
            if let Some((_, delta)) = self.events.pop_front() {
                self.bytes -= weight(&delta);
            }
            self.prune_images();
        }
    }

    pub(super) fn images(&self, plan: &images::Plan) -> Result<images::Batch> {
        let oldest = self
            .events
            .front()
            .map_or(self.sequence, |(sequence, _)| sequence - 1);
        if plan.next.sequence > self.sequence || plan.since.sequence < oldest {
            return Err(Error::Invalid(
                "image range expired; request a full sync".into(),
            ));
        }
        let mut batch = images::Batch {
            records: Vec::new(),
            blobs: BTreeMap::new(),
            bases: BTreeMap::new(),
        };
        for (sequence, retained) in &self.image_batches {
            if *sequence > plan.since.sequence && *sequence <= plan.next.sequence {
                batch.records.extend(retained.records.iter().cloned());
                batch.blobs.extend(
                    retained
                        .blobs
                        .iter()
                        .map(|(id, bytes)| (*id, bytes.clone())),
                );
            }
        }
        let mut bytes = 0usize;
        for (_, retained) in self.image_batches.iter().rev() {
            for (id, resource) in &retained.blobs {
                if plan.known.contains(id)
                    && !batch.bases.contains_key(id)
                    && bytes + resource.len() <= images::MAX_BYTES
                {
                    bytes += resource.len();
                    batch.bases.insert(*id, Arc::clone(resource));
                }
            }
        }
        Ok(batch)
    }
}

fn weight(delta: &Delta) -> usize {
    match delta {
        Delta::Output(bytes) | Delta::OutputWithImages(bytes) => bytes.len(),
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
