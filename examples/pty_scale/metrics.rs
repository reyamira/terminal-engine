use std::{collections::BTreeMap, time::Duration};
use terminal_engine::Result;

#[derive(Default)]
pub struct Metrics(BTreeMap<String, f64>);

impl Metrics {
    pub fn number(&mut self, key: &str, value: impl Into<f64>) {
        self.0.insert(key.to_owned(), value.into());
    }

    pub fn duration(&mut self, key: &str, value: Duration) {
        self.number(key, value.as_secs_f64() * 1_000_000.0);
    }

    pub fn latencies(&mut self, prefix: &str, samples: &mut [Duration]) {
        samples.sort_unstable();
        self.number(&format!("{prefix}_samples"), samples.len() as f64);
        for (suffix, percentile) in [("p50", 50), ("p95", 95), ("p99", 99), ("max", 100)] {
            let sample = if samples.is_empty() {
                Duration::ZERO
            } else {
                samples[(samples.len() * percentile / 100).min(samples.len() - 1)]
            };
            self.duration(&format!("{prefix}_{suffix}_us"), sample);
        }
    }

    pub fn usage(&mut self, prefix: &str, before: Usage, after: Usage, wall: Duration) {
        self.duration(&format!("{prefix}_wall_us"), wall);
        self.duration(&format!("{prefix}_cpu_us"), after.cpu - before.cpu);
        self.number(
            &format!("{prefix}_voluntary_context_switches"),
            (after.voluntary - before.voluntary) as f64,
        );
        self.number(
            &format!("{prefix}_involuntary_context_switches"),
            (after.involuntary - before.involuntary) as f64,
        );
    }

    pub fn resources(&mut self, prefix: &str, resources: Resources) {
        self.number(&format!("{prefix}_rss_kib"), resources.rss as f64);
        self.number(&format!("{prefix}_vm_kib"), resources.vm as f64);
        self.number(&format!("{prefix}_fds"), resources.fds as f64);
        self.number(&format!("{prefix}_threads"), resources.threads as f64);
    }

    pub fn print(self) -> Result<()> {
        println!("{}", serde_json::to_string(&self.0)?);
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Usage {
    cpu: Duration,
    voluntary: i64,
    involuntary: i64,
}

impl Usage {
    pub fn read() -> Result<Self> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: both calls write their respective output structures on success.
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) } != 0
            || unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: getrusage succeeded and initialized the structure.
        let usage = unsafe { usage.assume_init() };
        Ok(Self {
            cpu: Duration::new(time.tv_sec as u64, time.tv_nsec as u32),
            voluntary: usage.ru_nvcsw as i64,
            involuntary: usage.ru_nivcsw as i64,
        })
    }
}

pub struct Resources {
    rss: u64,
    vm: u64,
    fds: u64,
    threads: u64,
}

impl Resources {
    #[cfg(target_os = "linux")]
    pub fn read() -> Result<Self> {
        let status = std::fs::read_to_string("/proc/self/status")?;
        let value = |name| -> Result<u64> {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|value| value.split_whitespace().next())
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("missing or invalid process resource {name}").into())
        };
        let mut fds = 0;
        for entry in std::fs::read_dir("/proc/self/fd")? {
            entry?;
            fds += 1;
        }
        Ok(Self {
            rss: value("VmRSS:")?,
            vm: value("VmSize:")?,
            // The directory iterator itself owns one descriptor during the count.
            fds: fds - 1,
            threads: value("Threads:")?,
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn read() -> Result<Self> {
        Err("pty_scale process resource metrics require Linux".into())
    }
}
