//! Quiescent process memory snapshots, deduplicated by DRM device and client.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

pub(crate) fn pci_device(node: &Path) -> Result<String> {
    let name = node.file_name().ok_or("invalid DRM node")?;
    let device = fs::canonicalize(Path::new("/sys/class/drm").join(name).join("device"))?;
    Ok(device
        .file_name()
        .ok_or("missing PCI device")?
        .to_string_lossy()
        .into_owned())
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct DrmClient {
    pub pci_device: String,
    client_id: String,
    pub memory_kib: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Memory {
    pub rss_kib: u64,
    pub drm_vram_kib: u64,
    pub drm_clients: Vec<DrmClient>,
}

impl Memory {
    pub(crate) fn require_device(&self, expected: &str) -> Result<()> {
        // Adapter enumeration can also leave empty clients on other devices.
        let mut active = false;
        for client in &self.drm_clients {
            if ["drm-memory-vram", "drm-memory-gtt"]
                .iter()
                .any(|key| client.memory_kib.get(*key).is_some_and(|&value| value != 0))
            {
                if client.pci_device != expected {
                    return Err(format!(
                        "GPU mismatch: allocations on {}, expected {expected}",
                        client.pci_device
                    )
                    .into());
                }
                active = true;
            }
        }
        if !active {
            return Err("no allocated DRM fdinfo client proves the requested GPU".into());
        }
        Ok(())
    }
}

fn kib(value: &str) -> Result<u64> {
    let mut words = value.split_whitespace();
    let amount: u64 = words.next().ok_or("missing memory value")?.parse()?;
    match words.next() {
        Some("KiB" | "kB") => Ok(amount),
        Some("B") => Ok(amount.div_ceil(1024)),
        _ => Err(format!("unknown memory unit: {value}").into()),
    }
}

pub(crate) fn memory() -> Result<Memory> {
    let status = fs::read_to_string("/proc/self/status")?;
    let rss_kib = kib(status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .ok_or("missing RSS")?)?;
    let mut clients = BTreeMap::new();
    for entry in fs::read_dir("/proc/self/fdinfo")? {
        let text = match fs::read_to_string(entry?.path()) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .map(str::trim)
        };
        let (Some(pci), Some(id)) = (field("drm-pdev:"), field("drm-client-id:")) else {
            continue;
        };
        let client = clients
            .entry((pci.to_owned(), id.to_owned()))
            .or_insert_with(|| DrmClient {
                pci_device: pci.into(),
                client_id: id.into(),
                memory_kib: BTreeMap::new(),
            });
        for (key, value) in text.lines().filter_map(|line| line.split_once(':')) {
            if key.starts_with("drm-memory-") {
                let count = kib(value)?;
                client
                    .memory_kib
                    .entry(key.into())
                    .and_modify(|old| *old = (*old).max(count))
                    .or_insert(count);
            }
        }
    }
    let drm_clients: Vec<_> = clients.into_values().collect();
    let drm_vram_kib = drm_clients
        .iter()
        .filter_map(|c| c.memory_kib.get("drm-memory-vram"))
        .sum();
    Ok(Memory {
        rss_kib,
        drm_vram_kib,
        drm_clients,
    })
}
