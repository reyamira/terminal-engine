//! Bounded, paced input and concurrent output/receipt checks during path migration.
use tokio::sync::{mpsc, watch};

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Direct,
    Fault(Instant),
    Recovery(Instant),
    Stop,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub frames: usize,
    pub fault_frames: usize,
    pub recovery_frames: usize,
    pub fault_echo_us: Option<u128>,
    pub recovery_echo_us: Option<u128>,
    max_echo_us: u128,
}

struct Frame {
    sequence: usize,
    id: Uuid,
    receipt: InputReceipt,
    started: Instant,
    phase: Phase,
}

fn byte(sequence: usize, offset: usize, size: usize) -> u8 {
    if offset == size - 1 {
        b'\n'
    } else if offset < 16 {
        b"0123456789abcdef"[((sequence as u64) >> ((15 - offset) * 4)) as usize & 15]
    } else {
        b'A' + ((sequence + offset) % 26) as u8
    }
}

pub(super) async fn run(
    client: &Client,
    cursor: &mut Cursor,
    size: usize,
    phase: watch::Receiver<Phase>,
    progress: watch::Sender<Progress>,
) -> Result<()> {
    // Bound accepted inputs ahead of output verification. Pace at 200 frames/s;
    // this is offered load, not a timer for detecting transport state.
    let (sender, mut receiver) = mpsc::channel::<Frame>(16);
    let start = Instant::now();
    let producer = async {
        let mut pace = tokio::time::interval(Duration::from_millis(5));
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sequence = 0;
        loop {
            pace.tick().await;
            let permit = sender.reserve().await?;
            let phase = *phase.borrow();
            if matches!(phase, Phase::Stop) {
                break;
            }
            let id = Uuid::new_v4();
            let started = Instant::now();
            let bytes = (0..size)
                .map(|offset| byte(sequence, offset, size))
                .collect();
            // Submit once. A failed or uncertain call ends the experiment, never retries.
            let Response::Input(InputStatus::Accepted { receipt, delivery }) =
                client.call(Request::Input { id, bytes }).await?
            else {
                return Err("sustained input not accepted".into());
            };
            assert_eq!(receipt.end - receipt.start, size as u64);
            assert_eq!(delivery.accepted_bytes, size as u64);
            permit.send(Frame {
                sequence,
                id,
                receipt,
                started,
                phase,
            });
            sequence += 1;
        }
        drop(sender);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    let consumer = async {
        let mut checked = Progress::default();
        let mut output_bytes = 0;
        let mut receipt_end = None;
        while let Some(frame) = receiver.recv().await {
            assert_eq!(frame.sequence, checked.frames);
            if let Some(end) = receipt_end {
                assert_eq!(frame.receipt.start, end, "input receipt gap or replay");
            }
            receipt_end = Some(frame.receipt.end);
            let target = (frame.sequence + 1) * size;
            while output_bytes < target {
                let Response::Update(update) =
                    client.call(Request::Watch { since: *cursor }).await?
                else {
                    return Err("sustained watch failed".into());
                };
                let Change::Delta(events) = update.change else {
                    return Err("sustained output journal gap".into());
                };
                *cursor = update.cursor;
                for event in events {
                    if let Delta::Output(data) = event {
                        for value in data {
                            assert_eq!(
                                value,
                                byte(output_bytes / size, output_bytes % size, size),
                                "unordered, missing, or replayed output at byte {output_bytes}"
                            );
                            output_bytes += 1;
                        }
                    }
                }
            }
            checked.max_echo_us = checked.max_echo_us.max(frame.started.elapsed().as_micros());
            // Only a frame submitted after the phase transition can satisfy its probe.
            match frame.phase {
                Phase::Fault(start) => {
                    checked.fault_frames += 1;
                    checked
                        .fault_echo_us
                        .get_or_insert_with(|| start.elapsed().as_micros());
                }
                Phase::Recovery(start) => {
                    checked.recovery_frames += 1;
                    checked
                        .recovery_echo_us
                        .get_or_insert_with(|| start.elapsed().as_micros());
                }
                _ => {}
            }
            receipt(client, (frame.id, frame.receipt)).await?;
            checked.frames += 1;
            progress.send_replace(checked);
        }
        assert_eq!(
            output_bytes,
            checked.frames * size,
            "extra output or replay"
        );
        let Response::Update(update) = client
            .call(Request::Sync {
                since: Some(*cursor),
            })
            .await?
        else {
            return Err("sustained final sync failed".into());
        };
        let Change::Delta(events) = update.change else {
            return Err("sustained final journal gap".into());
        };
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Delta::Output(data) if !data.is_empty())),
            "unexpected output after final frame"
        );
        *cursor = update.cursor;
        let elapsed = start.elapsed();
        println!(
            "sustained_frames={} fault_frames={} recovery_frames={} sustained_bytes={output_bytes} sustained_elapsed_us={} sustained_echo_MiB_per_s={:.2} sustained_max_echo_us={} ordered_output=true all_receipts_delivered=true no_input_replay=true",
            checked.frames,
            checked.fault_frames,
            checked.recovery_frames,
            elapsed.as_micros(),
            output_bytes as f64 / 1048576.0 / elapsed.as_secs_f64(),
            checked.max_echo_us,
        );
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    tokio::try_join!(producer, consumer)?;
    Ok(())
}
