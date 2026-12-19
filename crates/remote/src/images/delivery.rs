//! Per-connection compression decisions. No timers or additional wire messages.
use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

use flate2::{Compression, Decompress, FlushDecompress, write::ZlibEncoder};
use iroh::endpoint::{Connection, PathId};

use super::{Id, Result, invalid};

// Bound the probe independently of image size. Spread it across the payload,
// since image headers and the first rows rarely represent the whole frame.
const SAMPLE: usize = 32 * 1024;
const WINDOWS: usize = 4;

pub(crate) struct Delivery<'a> {
    connection: &'a Connection,
    previous: Mutex<Option<Transfer>>,
}

struct Transfer {
    path: PathId,
    last: Id,
    elapsed: Duration,
    bytes: usize,
}

pub(super) struct Measurement {
    path: PathId,
    started: Instant,
}

impl<'a> Delivery<'a> {
    pub(crate) fn new(connection: &'a Connection) -> Self {
        Self {
            connection,
            previous: Mutex::new(None),
        }
    }

    pub(super) fn bandwidth(&self, known: &std::collections::BTreeSet<Id>) -> Option<u64> {
        let paths = self.connection.paths();
        let path = paths.iter().find(|path| path.is_selected())?;
        // Some controllers (notably CUBIC) do not report delivery rate.
        // Fall back to active writes, not time until the next viewer request.
        path.stats()
            .bandwidth_estimate
            .filter(|rate| *rate > 0)
            .or_else(|| {
                let previous = self.previous.lock().unwrap();
                let transfer = previous.as_ref()?;
                if transfer.path != path.id() || !known.contains(&transfer.last) {
                    return None;
                }
                transfer_rate(transfer.bytes, transfer.elapsed)
            })
    }

    pub(super) fn start(&self) -> Option<Measurement> {
        let paths = self.connection.paths();
        let path = paths.iter().find(|path| path.is_selected())?;
        Some(Measurement {
            path: path.id(),
            started: Instant::now(),
        })
    }

    pub(super) fn record(&self, last: Id, bytes: usize, measurement: Option<Measurement>) {
        let Some(measurement) = measurement else {
            return;
        };
        let elapsed = measurement.started.elapsed();
        // Small writes mostly measure buffering and latency, not bulk transfer.
        if bytes < SAMPLE {
            return;
        }
        let paths = self.connection.paths();
        let Some(path) = paths.iter().find(|path| path.is_selected()) else {
            return;
        };
        let mut previous = self.previous.lock().unwrap();
        if path.id() != measurement.path {
            *previous = None;
            return;
        }
        // Queueing makes this an optimistic rate, which avoids over-compressing.
        // Freeze the interval here: later idle time must not lower the estimate.
        *previous = Some(Transfer {
            path: path.id(),
            last,
            bytes,
            elapsed,
        });
    }
}

fn transfer_rate(bytes: usize, elapsed: Duration) -> Option<u64> {
    let bits = bytes as u128 * 8 * 1_000_000_000;
    u64::try_from(bits.checked_div(elapsed.as_nanos())?).ok()
}

fn worthwhile(saved: usize, cost: Duration, bits_per_second: u64) -> bool {
    (saved as u128 * 8 * 1_000_000_000) > cost.as_nanos() * bits_per_second as u128
}

struct Sample {
    bytes: Vec<u8>,
    raw: usize,
    encoding: Duration,
}

fn sample(raw: &[u8]) -> Result<Sample> {
    let started = Instant::now();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let size = raw.len().min(SAMPLE);
    if raw.len() <= SAMPLE {
        encoder.write_all(raw)?;
    } else {
        let window = SAMPLE / WINDOWS;
        for index in 0..WINDOWS {
            let offset = (raw.len() - window) * index / (WINDOWS - 1);
            encoder.write_all(&raw[offset..offset + window])?;
        }
    }
    let bytes = encoder.finish()?;
    let encoding = started.elapsed();
    Ok(Sample {
        bytes,
        raw: size,
        encoding,
    })
}

fn decode_cost(bytes: &[u8], raw: usize) -> Result<Duration> {
    let started = Instant::now();
    let mut decoded = [0; SAMPLE];
    Decompress::new(true)
        .decompress(bytes, &mut decoded[..raw], FlushDecompress::Finish)
        .map_err(|_| invalid("invalid compression sample"))?;
    Ok(started.elapsed())
}

pub(super) fn compress(raw: &[u8], bandwidth: Option<u64>) -> Result<Option<Vec<u8>>> {
    let started = Instant::now();
    let mut decoding = Duration::ZERO;
    if let Some(rate) = bandwidth {
        let sample = sample(raw)?;
        let saved = sample.raw.saturating_sub(sample.bytes.len());
        if !worthwhile(saved, sample.encoding, rate) {
            return Ok(None);
        }
        // Do not even inflate the bounded sample if encoding alone loses.
        let decode_time = decode_cost(&sample.bytes, sample.raw)?;
        if !worthwhile(saved, sample.encoding + decode_time, rate) {
            return Ok(None);
        }
        if raw.len() <= SAMPLE {
            return Ok(
                worthwhile(saved, started.elapsed() + decode_time, rate).then_some(sample.bytes)
            );
        }
        // Use local inflate throughput as an estimate, not a claim about the
        // peer's CPU. Never decode a full image merely to choose its encoding.
        decoding = decode_time.mul_f64(raw.len() as f64 / sample.raw as f64);
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw)?;
    let bytes = encoder.finish()?;
    let saved = raw.len().saturating_sub(bytes.len());
    // Recheck actual savings and all sender work: separated sample windows can
    // still differ from the full image. Include estimated receiver decode time.
    Ok((saved > 0
        && bandwidth.is_none_or(|rate| worthwhile(saved, started.elapsed() + decoding, rate)))
    .then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_savings_pay_on_a_slow_path_but_not_on_a_fast_one() {
        let cost = Duration::from_micros(100);
        assert!(worthwhile(4096, cost, 100_000_000));
        assert!(!worthwhile(4096, cost, 1_000_000_000));
        assert!(worthwhile(30_000, cost, 1_000_000_000));
        assert!(!worthwhile(
            4096,
            cost + Duration::from_micros(300),
            100_000_000
        ));
    }

    #[test]
    fn transfer_rate_uses_active_write_duration() {
        assert_eq!(
            transfer_rate(1024 * 1024, Duration::from_millis(10)),
            Some(838_860_800)
        );
        assert_eq!(transfer_rate(1024 * 1024, Duration::ZERO), None);
    }

    #[test]
    fn noisy_first_rows_do_not_hide_compressible_pixels() {
        let mut raw = vec![0; SAMPLE * 8];
        let mut state = 0x12345678u32;
        for byte in &mut raw[..SAMPLE] {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = state as u8;
        }
        let bytes = compress(&raw, Some(1)).unwrap().unwrap();
        let mut decoded = vec![0; raw.len()];
        let mut decoder = Decompress::new(true);
        assert_eq!(
            decoder
                .decompress(&bytes, &mut decoded, FlushDecompress::Finish)
                .unwrap(),
            flate2::Status::StreamEnd
        );
        assert_eq!(decoded, raw);
        assert!(compress(&raw, Some(u64::MAX)).unwrap().is_none());
    }
}
