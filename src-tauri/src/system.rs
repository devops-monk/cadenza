//! What the machine has, for recommending model sizes.

use std::sync::OnceLock;

use serde::Serialize;

use crate::{ace, catalog};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Gpu {
    /// "apple", "nvidia", "amd", or "" when none was recognised.
    pub vendor: &'static str,
    pub name: String,
    /// Its own memory; 0 on a Mac, where the GPU shares the main memory.
    pub vram_gb: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub ram_gb: f64,
    pub cpu: String,
    pub os: String,
    pub arch: &'static str,
    pub cores: usize,
    pub gpu: Gpu,
    pub recommended_backbone: &'static str,
    pub recommended_llm: &'static str,
    pub recommended_ace: Option<&'static str>,
    pub recommended_step: &'static str,
    pub largest_backbone: Option<&'static str>,
    pub largest_llm: Option<&'static str>,
    pub largest_ace: Option<&'static str>,
}

pub fn ram_gb() -> f64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.total_memory() as f64 / 1024f64.powi(3)
}

fn cpu_name() -> (String, usize) {
    let mut system = sysinfo::System::new();
    system.refresh_cpu_all();
    (system.cpus().first().map(|cpu| cpu.brand().trim().to_string()).unwrap_or_default(), system.cpus().len())
}

/// The graphics card, looked up once: asking the NVIDIA driver takes a moment.
pub fn gpu() -> &'static Gpu {
    static GPU: OnceLock<Gpu> = OnceLock::new();
    GPU.get_or_init(|| {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Gpu { vendor: "apple", name: cpu_name().0, vram_gb: 0.0 };
        }
        nvidia().or_else(amd).unwrap_or_default()
    })
}

fn nvidia() -> Option<Gpu> {
    let mut command = std::process::Command::new("nvidia-smi");
    command.args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]);
    crate::engine::hide_window(&mut command);
    parse_nvidia(&String::from_utf8_lossy(&command.output().ok()?.stdout))
}

/// The card with the most memory, from lines like "NVIDIA GeForce RTX 4090, 24564".
fn parse_nvidia(text: &str) -> Option<Gpu> {
    text.lines()
        .filter_map(|line| {
            let (name, mib) = line.rsplit_once(',')?;
            Some(Gpu { vendor: "nvidia", name: name.trim().into(), vram_gb: mib.trim().parse::<f64>().ok()? / 1024.0 })
        })
        .max_by(|a, b| a.vram_gb.total_cmp(&b.vram_gb))
}

/// The AMD driver on Linux states each card's memory in a file.
fn amd() -> Option<Gpu> {
    let cards = std::fs::read_dir("/sys/class/drm").ok()?;
    cards
        .flatten()
        .filter_map(|card| {
            let device = card.path().join("device");
            if std::fs::read_to_string(device.join("vendor")).ok()?.trim() != "0x1002" {
                return None;
            }
            let bytes: f64 = std::fs::read_to_string(device.join("mem_info_vram_total")).ok()?.trim().parse().ok()?;
            let name = std::fs::read_to_string(device.join("product_name")).ok().map(|name| name.trim().to_string()).filter(|name| !name.is_empty());
            Some(Gpu { vendor: "amd", name: name.unwrap_or_else(|| "AMD graphics card".into()), vram_gb: bytes / 1024f64.powi(3) })
        })
        .max_by(|a, b| a.vram_gb.total_cmp(&b.vram_gb))
}

/// Without a graphics card the processor writes the lyrics, so a big model
/// would be slow however much memory there is.
pub fn recommended_llm() -> &'static str {
    let ram = if gpu().vendor.is_empty() { ram_gb().min(32.0) } else { ram_gb() };
    catalog::recommended_llm(ram, gpu().vram_gb)
}

/// How ACE Music would run on this machine.
pub fn ace_runtime() -> ace::Runtime {
    static RUNTIME: OnceLock<ace::Runtime> = OnceLock::new();
    *RUNTIME.get_or_init(|| ace::runtime_of(gpu(), ram_gb()))
}

pub fn info() -> SystemInfo {
    let ram = ram_gb();
    let (cpu, cores) = cpu_name();
    let runtime = ace_runtime();
    let vram = gpu().vram_gb;
    SystemInfo {
        ram_gb: (ram * 10.0).round() / 10.0,
        cpu,
        os: sysinfo::System::long_os_version().unwrap_or_default(),
        arch: std::env::consts::ARCH,
        cores,
        gpu: gpu().clone(),
        recommended_backbone: catalog::recommended_backbone(ram, vram),
        recommended_llm: recommended_llm(),
        recommended_ace: ace::best(runtime).filter(|_| ace::supported()),
        recommended_step: crate::step::best(ram, vram),
        largest_backbone: catalog::largest(catalog::Kind::Backbone, ram, vram),
        largest_llm: catalog::largest(catalog::Kind::Llm, ram, 0.0),
        largest_ace: ace::largest(runtime).filter(|_| ace::supported()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_largest_nvidia_card() {
        let gpu = parse_nvidia("NVIDIA GeForce GTX 1650, 4096\nNVIDIA GeForce RTX 4090, 24564\n").unwrap();
        assert_eq!(gpu.name, "NVIDIA GeForce RTX 4090");
        assert!((gpu.vram_gb - 23.99).abs() < 0.01);
        assert!(parse_nvidia("NVIDIA-SMI has failed").is_none());
    }
}
