//! Opt-in stage timings for the experimental Mio transport.
use std::{
    fmt::Write,
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("TERMINAL_ENGINE_MIO_TIMING").is_some());
static COUNTERS: [Counter; 8] = [const { Counter::new() }; 8];

#[derive(Clone, Copy)]
pub(super) enum Stage {
    RegistrationAdd,
    RegistrationRemove,
    ReadyQueue,
    Dispatch,
    WorkerQueue,
    Service,
    CompletionQueue,
    Completion,
}

const STAGES: [(Stage, &str); 8] = [
    (Stage::RegistrationAdd, "registration_add"),
    (Stage::RegistrationRemove, "registration_remove"),
    (Stage::ReadyQueue, "ready_queue"),
    (Stage::Dispatch, "dispatch"),
    (Stage::WorkerQueue, "worker_queue"),
    (Stage::Service, "service"),
    (Stage::CompletionQueue, "completion_queue"),
    (Stage::Completion, "completion"),
];

struct Counter {
    count: AtomicU64,
    nanos: AtomicU64,
}

impl Counter {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            nanos: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
pub(super) struct Stamp(Option<Instant>);

impl Stamp {
    #[inline]
    pub(super) fn now() -> Self {
        Self(if *ENABLED { Some(Instant::now()) } else { None })
    }

    #[inline]
    pub(super) fn record(self, stage: Stage) {
        if let Some(start) = self.0 {
            let nanos = start.elapsed().as_nanos() as u64;
            let counter = &COUNTERS[stage as usize];
            counter.nanos.fetch_add(nanos, Ordering::Relaxed);
            counter.count.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct Span {
    start: Stamp,
    stage: Stage,
}

impl Span {
    #[inline]
    pub(super) fn start(stage: Stage) -> Self {
        Self {
            start: Stamp::now(),
            stage,
        }
    }
}

impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        std::mem::take(&mut self.start).record(self.stage);
    }
}

pub(super) fn report() {
    if !*ENABLED {
        return;
    }
    // Reporting is explicit and may race active workers. Counts and means are
    // cumulative observations, not a synchronized snapshot of in-flight turns.
    let mut json = String::from("{\"event\":\"terminal_engine_mio_timing\",\"stages\":{");
    for (index, (stage, name)) in STAGES.iter().enumerate() {
        let counter = &COUNTERS[*stage as usize];
        let count = counter.count.load(Ordering::Relaxed);
        let nanos = counter.nanos.load(Ordering::Relaxed);
        let mean = if count == 0 {
            0.0
        } else {
            nanos as f64 / count as f64
        };
        if index != 0 {
            json.push(',');
        }
        write!(json, "\"{name}\":{{\"count\":{count},\"mean_ns\":{mean}}}").unwrap();
    }
    json.push_str("}}");
    eprintln!("{json}");
}
