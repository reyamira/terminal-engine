use super::{Args, Result};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::Duration,
};
#[path = "../gpu_support/memory.rs"]
mod counters;

#[derive(Clone, Debug, Default, serde::Serialize)]
pub(super) struct Snapshot {
    fds: usize,
    rss_bytes: u64,
    vram_bytes: u64,
    gtt_bytes: u64,
    drm_clients: usize,
    #[cfg(target_env = "gnu")]
    malloc_in_use_bytes: u64,
    #[cfg(target_env = "gnu")]
    malloc_free_bytes: u64,
}

impl Snapshot {
    pub(super) fn capture(node: &Path) -> Result<Self> {
        Self::sample(node, true)
    }
    pub(super) fn released(node: &Path) -> Result<Self> {
        Self::sample(node, false)
    }
    fn sample(node: &Path, require_active: bool) -> Result<Self> {
        let pci = counters::pci_device(node)?;
        let memory = counters::memory()?;
        // In-use glibc space includes thread caches; it is not a live-object count.
        #[cfg(target_env = "gnu")]
        let malloc = unsafe { libc::mallinfo2() };
        if require_active {
            memory.require_device(&pci)?;
        }
        let mut sample = Self {
            fds: fs::read_dir("/proc/self/fd")?.count(),
            rss_bytes: memory.rss_kib * 1024,
            vram_bytes: 0,
            #[cfg(target_env = "gnu")]
            malloc_in_use_bytes: (malloc.uordblks as u64).saturating_add(malloc.hblkhd as u64),
            #[cfg(target_env = "gnu")]
            malloc_free_bytes: malloc.fordblks as u64,
            ..Default::default()
        };
        for client in &memory.drm_clients {
            if client.pci_device == pci && client.memory_kib.contains_key("drm-memory-vram") {
                sample.drm_clients += 1;
                sample.vram_bytes += client.memory_kib["drm-memory-vram"] * 1024;
                sample.gtt_bytes += client
                    .memory_kib
                    .get("drm-memory-gtt")
                    .copied()
                    .unwrap_or(0)
                    * 1024;
            }
        }
        if require_active && sample.drm_clients == 0 {
            return Err("selected GPU has no per-client DRM VRAM counters".into());
        }
        Ok(sample)
    }
    fn high_water(&mut self, sample: &Self) {
        self.fds = self.fds.max(sample.fds);
        self.rss_bytes = self.rss_bytes.max(sample.rss_bytes);
        self.vram_bytes = self.vram_bytes.max(sample.vram_bytes);
        self.gtt_bytes = self.gtt_bytes.max(sample.gtt_bytes);
        self.drm_clients = self.drm_clients.max(sample.drm_clients);
        #[cfg(target_env = "gnu")]
        {
            self.malloc_in_use_bytes = self.malloc_in_use_bytes.max(sample.malloc_in_use_bytes);
            self.malloc_free_bytes = self.malloc_free_bytes.max(sample.malloc_free_bytes);
        }
    }
}

pub(super) struct Report<'a> {
    args: &'a Args,
    file: File,
    warm: Snapshot,
    peak: Snapshot,
    first: Option<Snapshot>,
    last: Snapshot,
}
impl<'a> Report<'a> {
    pub(super) fn new(args: &'a Args) -> Result<Self> {
        if let Some(parent) = args
            .output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let mut file = File::create(&args.output)?;
        writeln!(
            file,
            "{}",
            serde_json::json!({"event":"configuration", "args":args,
            "sampling":"retained owners and quiescent released-owner boundaries; unique selected-GPU DRM clients",
            "malloc":"glibc only: in-use=uordblks+hblkhd, free=fordblks; in-use includes thread caches, not just live objects",
            "limits":"growth above warmup high-water; allocator caches allowed within configured budgets"})
        )?;
        file.flush()?;
        Ok(Self {
            args,
            file,
            warm: Snapshot::default(),
            peak: Snapshot::default(),
            first: None,
            last: Snapshot::default(),
        })
    }
    pub(super) fn stage(
        &mut self,
        batch: Option<usize>,
        stage: &str,
        sample: Snapshot,
    ) -> Result<()> {
        writeln!(
            self.file,
            "{}",
            serde_json::json!({"event":"stage", "batch":batch, "stage":stage, "resources":sample})
        )?;
        self.file.flush()?;
        Ok(())
    }
    pub(super) fn batch(
        &mut self,
        batch: usize,
        elapsed: Duration,
        sample: Snapshot,
    ) -> Result<()> {
        let warmup = batch < self.args.warmup;
        if warmup {
            self.warm.high_water(&sample);
        } else if self.first.is_none() {
            self.first = Some(sample.clone());
        }
        self.peak.high_water(&sample);
        let fd_growth = sample.fds.saturating_sub(self.warm.fds);
        let rss_growth = sample.rss_bytes.saturating_sub(self.warm.rss_bytes);
        let vram_growth = sample.vram_bytes.saturating_sub(self.warm.vram_bytes);
        let passed = warmup
            || (fd_growth <= self.args.fd_growth
                && rss_growth <= self.args.rss_growth_mib.saturating_mul(1_048_576)
                && vram_growth <= self.args.vram_growth_mib.saturating_mul(1_048_576));
        writeln!(
            self.file,
            "{}",
            serde_json::json!({"event":"batch", "batch":batch, "warmup":warmup,
            "elapsed_ms":elapsed.as_secs_f64()*1000.0, "resources":sample,
            "growth":{"fds":fd_growth,"rss_bytes":rss_growth,"vram_bytes":vram_growth},
            "checks":{"resize_and_views":self.args.workload.portable() || self.args.workload.egl(),
            "real_device_loss_cpu_fallback_rebind":self.args.workload.loss(),
            "sampled_export_pixel_equality":self.args.workload.export(),
            "pool_backpressure_recovery":self.args.workload.export(),"resource_limits":passed}})
        )?;
        self.file.flush()?;
        println!(
            "batch={batch} warmup={warmup} elapsed_ms={:.1} fd={} rss_mib={:.2} vram_mib={:.2} gtt_mib={:.2} limits={passed}",
            elapsed.as_secs_f64() * 1000.0,
            sample.fds,
            sample.rss_bytes as f64 / 1048576.0,
            sample.vram_bytes as f64 / 1048576.0,
            sample.gtt_bytes as f64 / 1048576.0
        );
        self.last = sample;
        if !passed {
            return Err(format!("resource growth exceeded warmup limits: fds=+{fd_growth}, RSS=+{rss_growth} bytes, VRAM=+{vram_growth} bytes").into());
        }
        Ok(())
    }
    pub(super) fn finish(&mut self, elapsed: Duration) -> Result<()> {
        let first = self.first.as_ref().ok_or("no measured resource samples")?;
        writeln!(
            self.file,
            "{}",
            serde_json::json!({"event":"success","elapsed_ms":elapsed.as_secs_f64()*1000.0,
            "measured_batches":self.args.batches-self.args.warmup,"warmup_high_water":self.warm,
            "peak":self.peak,"last":self.last,"measured_net_growth":{
            "fds":self.last.fds as i64-first.fds as i64,
            "rss_bytes":self.last.rss_bytes as i64-first.rss_bytes as i64,
            "vram_bytes":self.last.vram_bytes as i64-first.vram_bytes as i64}})
        )?;
        self.file.flush()?;
        println!(
            "gpu_stability passed batches={} report={} elapsed_ms={:.1}",
            self.args.batches,
            self.args.output.display(),
            elapsed.as_secs_f64() * 1000.0
        );
        Ok(())
    }
}
