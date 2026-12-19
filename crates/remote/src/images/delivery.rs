//! Per-connection compression decisions. No timers or additional wire messages.
use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

use flate2::{Compression, write::ZlibEncoder};
use iroh::endpoint::{Connection, PathId};

use super::{Id, Result};

// One DEFLATE history window. Continue the same encoder if the sample pays off.
const SAMPLE: usize = 32 * 1024;

pub(crate) struct Delivery<'a> {
    connection: &'a Connection,
    previous: Mutex<Option<Transfer>>,
}

struct Transfer {
    path: PathId,
    last: Id,
    started: Instant,
    bytes: usize,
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
        // Some controllers (notably CUBIC) do not report delivery rate. When
        // the peer confirms our last payload, the elapsed time also includes
        // application/idle time, so the inferred rate errs toward compression.
        path.stats()
            .bandwidth_estimate
            .filter(|rate| *rate > 0)
            .or_else(|| {
                let previous = self.previous.lock().unwrap();
                let transfer = previous.as_ref()?;
                if transfer.path != path.id() || !known.contains(&transfer.last) {
                    return None;
                }
                let elapsed = transfer.started.elapsed().as_nanos();
                let bits = transfer.bytes as u128 * 8;
                u64::try_from((bits * 1_000_000_000).checked_div(elapsed)?).ok()
            })
    }

    pub(super) fn record(&self, last: Id, bytes: usize, started: Instant) {
        // A tiny patch mostly measures round-trip latency, not bulk transfer.
        if bytes < SAMPLE {
            return;
        }
        if let Some(path) = self
            .connection
            .paths()
            .iter()
            .find(|path| path.is_selected())
        {
            *self.previous.lock().unwrap() = Some(Transfer {
                path: path.id(),
                last,
                bytes,
                started,
            });
        }
    }
}

fn worthwhile(saved: usize, cost: Duration, bits_per_second: u64) -> bool {
    (saved as u128 * 8 * 1_000_000_000) > cost.as_nanos() * bits_per_second as u128
}

pub(super) fn compress(raw: &[u8], bandwidth: Option<u64>) -> Result<Option<Vec<u8>>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let mut remaining = raw;
    if let Some(rate) = bandwidth.filter(|_| raw.len() >= 2 * SAMPLE) {
        let started = Instant::now();
        encoder.write_all(&raw[..SAMPLE])?;
        encoder.flush()?;
        let saved = SAMPLE.saturating_sub(encoder.get_ref().len());
        if !worthwhile(saved, started.elapsed(), rate) {
            return Ok(None);
        }
        remaining = &raw[SAMPLE..];
    }
    encoder.write_all(remaining)?;
    let bytes = encoder.finish()?;
    Ok((bytes.len() < raw.len()).then_some(bytes))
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
    }
}
