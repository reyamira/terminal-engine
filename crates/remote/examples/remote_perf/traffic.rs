//! Bounded, paced input with independent writer and read-only observer verification.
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

#[derive(Clone, Copy)]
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

fn check_bytes(data: &[u8], output_bytes: &mut usize, size: usize) -> Result<()> {
    for &value in data {
        let offset = *output_bytes;
        if value != byte(offset / size, offset % size, size) {
            return Err(format!("unordered, missing, or replayed output at byte {offset}").into());
        }
        *output_bytes += 1;
    }
    Ok(())
}

pub(super) async fn run(
    client: &Client,
    observer: &Client,
    cursor: &mut Cursor,
    observer_cursor: &mut Cursor,
    size: usize,
    phase: watch::Receiver<Phase>,
    progress: watch::Sender<Progress>,
) -> Result<()> {
    if size < 17 {
        return Err("numbered frames need at least 17 bytes".into());
    }
    // Bound each consumer's backlog. The timer defines offered load, not state detection.
    let (sender, receiver) = mpsc::channel::<Frame>(4);
    let (observing, observations) = mpsc::channel::<Frame>(4);
    let producer = async {
        let mut pace = tokio::time::interval(Duration::from_millis(5));
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sequence = 0;
        loop {
            pace.tick().await;
            let permit = sender.reserve().await?;
            let observer_permit = observing.reserve().await?;
            let phase = *phase.borrow();
            if matches!(phase, Phase::Stop) {
                break;
            }
            let id = Uuid::new_v4();
            let started = Instant::now();
            let bytes = (0..size)
                .map(|offset| byte(sequence, offset, size))
                .collect();
            // Submit once. An uncertain call ends the experiment, never retries.
            let Response::Input(InputStatus::Accepted { receipt, delivery }) =
                client.call(Request::Input { id, bytes }).await?
            else {
                return Err("sustained input not accepted".into());
            };
            assert_eq!(receipt.end - receipt.start, size as u64);
            assert_eq!(delivery.accepted_bytes, size as u64);
            let frame = Frame {
                sequence,
                id,
                receipt,
                started,
                phase,
            };
            permit.send(frame);
            observer_permit.send(frame);
            sequence += 1;
        }
        drop(sender);
        drop(observing);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    tokio::try_join!(
        producer,
        verify(client, cursor, receiver, size, Some(progress)),
        verify(observer, observer_cursor, observations, size, None),
    )?;
    Ok(())
}

async fn verify(
    client: &Client,
    cursor: &mut Cursor,
    mut receiver: mpsc::Receiver<Frame>,
    size: usize,
    progress: Option<watch::Sender<Progress>>,
) -> Result<()> {
    let start = Instant::now();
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
            let Response::Update(update) = client.call(Request::Watch { since: *cursor }).await?
            else {
                return Err("sustained watch failed".into());
            };
            let Change::Delta(events) = update.change else {
                return Err("sustained output journal gap".into());
            };
            *cursor = update.cursor;
            for event in events {
                if let Delta::Output(data) = event {
                    check_bytes(&data, &mut output_bytes, size)?;
                }
            }
        }
        checked.max_echo_us = checked.max_echo_us.max(frame.started.elapsed().as_micros());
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
        // Receipt access requires write permission. The observer only reads output.
        if progress.is_some() {
            receipt(client, (frame.id, frame.receipt)).await?;
        }
        checked.frames += 1;
        if let Some(progress) = &progress {
            progress.send_replace(checked);
        }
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
    if events
        .iter()
        .any(|event| matches!(event, Delta::Output(data) if !data.is_empty()))
    {
        return Err("unexpected output after final frame".into());
    }
    *cursor = update.cursor;
    let elapsed = start.elapsed();
    println!(
        "consumer={} sustained_frames={} fault_frames={} recovery_frames={} sustained_bytes={output_bytes} sustained_elapsed_us={} sustained_echo_MiB_per_s={:.2} sustained_max_echo_us={} ordered_output=true no_input_replay=true",
        if progress.is_some() {
            "writer"
        } else {
            "read_only_observer"
        },
        checked.frames,
        checked.fault_frames,
        checked.recovery_frames,
        elapsed.as_micros(),
        output_bytes as f64 / 1048576.0 / elapsed.as_secs_f64(),
        checked.max_echo_us
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: usize, size: usize) -> Vec<u8> {
        (0..size)
            .map(|offset| byte(sequence, offset, size))
            .collect()
    }

    #[test]
    fn numbered_output_checks_split_frames_and_rejects_replay_or_gaps() {
        let size = 17;
        let mut stream = frame(0, size);
        stream.extend(frame(1, size));
        let mut offset = 0;
        for part in stream.chunks(3) {
            check_bytes(part, &mut offset, size).unwrap();
        }
        assert_eq!(offset, size * 2);
        assert!(check_bytes(&frame(1, size), &mut offset, size).is_err());
        let mut offset = size * 2;
        assert!(check_bytes(&frame(3, size), &mut offset, size).is_err());
        // Carry across the hexadecimal sequence boundary, not just one-digit numbers.
        let mut offset = 255 * size;
        check_bytes(&frame(255, size), &mut offset, size).unwrap();
        check_bytes(&frame(256, size), &mut offset, size).unwrap();
    }
}
