//! Per-connection compression decisions. No timers or additional wire messages.
use std::{
    io::Write,
    time::{Duration, Instant},
};

use flate2::{Compression, Decompress, FlushDecompress, write::ZlibEncoder};
use iroh::endpoint::{Connection, PathStats};

use super::{Result, invalid};

// Bound the probe independently of image size. Spread it across the payload,
// since image headers and the first rows rarely represent the whole frame.
const SAMPLE: usize = 32 * 1024;
const WINDOWS: usize = 4;

pub(crate) struct Delivery<'a> {
    connection: &'a Connection,
}

impl<'a> Delivery<'a> {
    pub(crate) fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    pub(super) fn bandwidth(&self) -> Option<u64> {
        let paths = self.connection.paths();
        let path = paths.iter().find(|path| path.is_selected())?;
        path_bandwidth(&path.stats())
    }
}

fn path_bandwidth(stats: &PathStats) -> Option<u64> {
    // An initial RTT or controller rate is not measured path feedback yet.
    if stats.frame_rx.acks == 0 && stats.frame_rx.path_acks == 0 {
        return None;
    }
    // Controller estimates use QUIC delivery feedback, not local write speed.
    // CUBIC does not report one. Its window/RTT is a conservative upper bound
    // on sustained throughput: loss and protocol overhead can only reduce it.
    // Neither source includes application idle time or buffered write time.
    stats
        .bandwidth_estimate
        .filter(|rate| *rate > 0)
        .or_else(|| {
            let bits = stats.cwnd as u128 * 8 * 1_000_000_000;
            let rate = bits.checked_div(stats.rtt.as_nanos())?;
            u64::try_from(rate).ok().filter(|rate| *rate > 0)
        })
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
    fn buffered_writes_cannot_hide_a_slow_quic_path() {
        let mut stats = PathStats::default();
        stats.cwnd = 64 * 1024;
        stats.rtt = Duration::from_millis(100);
        stats.frame_rx.acks = 1;
        let rate = path_bandwidth(&stats).unwrap();
        assert_eq!(rate, 5_242_880);
        let cost = Duration::from_micros(100);
        assert!(worthwhile(4096, cost, rate));
        // A MiB accepted by a local buffer in 10 us is not path throughput.
        let buffered_rate = 1024 * 1024 * 8 * 100_000;
        assert!(!worthwhile(4096, cost, buffered_rate));
        stats.bandwidth_estimate = Some(1_000_000);
        assert_eq!(path_bandwidth(&stats), Some(1_000_000));
    }

    #[test]
    fn idle_traffic_and_lifetime_totals_do_not_lower_the_rate() {
        let mut stats = PathStats::default();
        stats.cwnd = 64 * 1024;
        stats.rtt = Duration::from_millis(10);
        stats.frame_rx.acks = 1;
        stats.udp_tx.bytes = 1024 * 1024;
        assert_eq!(path_bandwidth(&stats), Some(52_428_800));
        // Idle keepalives and acknowledgements change counters, not capacity.
        stats.udp_tx.bytes += 1200;
        stats.udp_rx.bytes += 1200;
        stats.sent_packets += 10;
        assert_eq!(path_bandwidth(&stats), Some(52_428_800));
        stats.rtt = Duration::from_millis(100);
        assert_eq!(path_bandwidth(&stats), Some(5_242_880));
    }

    #[test]
    fn missing_transport_feedback_keeps_bandwidth_unknown() {
        let mut stats = PathStats::default();
        stats.cwnd = 64 * 1024;
        stats.rtt = Duration::from_millis(10);
        stats.bandwidth_estimate = Some(1_000_000);
        assert_eq!(path_bandwidth(&stats), None);
        stats.frame_rx.acks = 1;
        assert_eq!(path_bandwidth(&stats), Some(1_000_000));
        stats.bandwidth_estimate = Some(0);
        stats.rtt = Duration::ZERO;
        assert_eq!(path_bandwidth(&stats), None);
        stats.rtt = Duration::from_millis(10);
        stats.cwnd = 0;
        assert_eq!(path_bandwidth(&stats), None);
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
