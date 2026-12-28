//! What the selection reads from a device: its memory, and the memory bandwidth that sets
//! the decode speed.

use crate::errors::MemoryDetectionError;
use crate::memory;
use llama_cpp_2::LlamaBackendDeviceType as DeviceType;

const GIB: f64 = (1u64 << 30) as f64;

/// What runs the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accelerator {
    /// Apple silicon: the GPU shares the RAM.
    Metal,
    /// A GPU with its own VRAM, next to the host RAM.
    DiscreteGpu,
    /// A GPU that shares the host RAM.
    IntegratedGpu,
    Cpu,
}

/// Memory bandwidth in GB/s, and whether it is a default because the chip isn't in our table.
#[derive(Clone, Copy, Debug)]
pub struct Bandwidth {
    pub gbs: f64,
    pub guessed: bool,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub accelerator: Accelerator,
    pub gpu_name: Option<String>,
    pub cpu_name: String,
    pub ram_total: u64,
    /// RAM free now. Only the context, which is allocated now, is limited by it.
    pub ram_free: u64,
    /// The OS's or driver's cap on the RAM the model can have: what a GPU that shares the RAM
    /// may use of it (Metal's working-set limit), and what the OS lets the app have on a phone.
    pub ram_cap: Option<u64>,
    /// Free VRAM of the discrete GPUs; 0 without one.
    pub vram_free: u64,
    pub discrete_gpus: u64,
    /// The memory the GPU reads: VRAM on a discrete GPU, else the RAM.
    pub gpu_bandwidth: Bandwidth,
    pub ram_bandwidth: Bandwidth,
}

impl Device {
    /// A device that isn't this one (a what-if), idle, with bandwidths from the chip table and no
    /// `ram_cap` (set it to a shared GPU's limit). `vram_free` only counts for a discrete GPU.
    pub fn describe(
        accelerator: Accelerator,
        gpu_name: Option<String>,
        cpu_name: String,
        ram_total: u64,
        vram_free: u64,
    ) -> Self {
        let (gpu_bandwidth, ram_bandwidth) =
            bandwidths(accelerator, gpu_name.as_deref(), &cpu_name);
        Device {
            accelerator,
            gpu_name,
            cpu_name,
            ram_total,
            ram_free: ram_total,
            ram_cap: None,
            vram_free: if accelerator == Accelerator::DiscreteGpu {
                vram_free
            } else {
                0
            },
            discrete_gpus: u64::from(accelerator == Accelerator::DiscreteGpu),
            gpu_bandwidth,
            ram_bandwidth,
        }
    }

    /// This device, as llama.cpp's backends see it.
    pub fn detect(use_gpu: bool) -> Result<Self, MemoryDetectionError> {
        let memory = memory::detect_memory(use_gpu)?;
        let cpu_name = llama_cpp_2::list_llama_ggml_backend_devices()
            .into_iter()
            .find(|d| matches!(d.device_type, DeviceType::Cpu))
            .map_or_else(|| "unknown CPU".to_string(), |d| d.description);
        let gpu = use_gpu.then(memory::select_best_gpu).flatten();
        // Apple silicon and phones share RAM with the GPU, whatever type the backend reports.
        let apple_silicon = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));
        let phone = cfg!(any(target_os = "ios", target_os = "android"));
        let accelerator = match &gpu {
            None => Accelerator::Cpu,
            Some(_) if apple_silicon => Accelerator::Metal,
            Some(d) if !phone && matches!(d.device_type, DeviceType::Gpu) => {
                Accelerator::DiscreteGpu
            }
            Some(_) => Accelerator::IntegratedGpu,
        };
        let mut device = Device::describe(
            accelerator,
            gpu.as_ref().map(|d| d.description.clone()),
            cpu_name,
            memory.ram.total,
            memory.vram.map_or(0, |vram| vram.free),
        );
        device.ram_free = memory.ram.free;
        // x86 CPUs aren't in the chip table: their RAM varies. Linux may say what is installed.
        if device.ram_bandwidth.guessed
            && let Some(gbs) = installed_ram_bandwidth()
        {
            device.ram_bandwidth = Bandwidth {
                gbs,
                guessed: false,
            };
            if accelerator != Accelerator::DiscreteGpu {
                device.gpu_bandwidth = device.ram_bandwidth;
            }
        }
        if accelerator == Accelerator::DiscreteGpu {
            device.discrete_gpus = memory::discrete_gpus().count() as u64;
        }
        // A GPU that shares the RAM may only use part of it (Metal's working-set limit), and a
        // phone gives the app what it has free.
        let gpu_share = gpu
            .filter(|_| accelerator != Accelerator::DiscreteGpu)
            .map(|d| d.memory_total as u64);
        device.ram_cap = gpu_share
            .into_iter()
            .chain(phone.then_some(memory.ram.free))
            .min();
        Ok(device)
    }

    /// Short description for logs and the selection's reason.
    pub fn summary(&self) -> String {
        let gib = |b: u64| b as f64 / GIB;
        let guessed = |b: Bandwidth| if b.guessed { " (guessed)" } else { "" };
        let cap = self
            .ram_cap
            .map_or(String::new(), |c| format!(" ({:.1} GiB usable)", gib(c)));
        let ram = format!(
            "{:.0} GiB RAM{cap} at {:.0} GB/s{}",
            gib(self.ram_total),
            self.ram_bandwidth.gbs,
            guessed(self.ram_bandwidth)
        );
        let memory = if self.accelerator == Accelerator::DiscreteGpu {
            format!(
                "{:.1} GiB free VRAM at {:.0} GB/s{} + {ram}",
                gib(self.vram_free),
                self.gpu_bandwidth.gbs,
                guessed(self.gpu_bandwidth)
            )
        } else {
            ram
        };
        let gpu = self.gpu_name.as_deref().unwrap_or("no GPU");
        format!(
            "{:?} on {gpu} / {}, {memory}",
            self.accelerator, self.cpu_name
        )
    }
}

/// (GPU, RAM) bandwidths, by the CPU's name or a shared GPU's. Unknown RAM gets one channel of
/// DDR5-5600 (a common slow laptop), an unknown discrete GPU an RTX 4050 Laptop's.
fn bandwidths(
    accelerator: Accelerator,
    gpu_name: Option<&str>,
    cpu_name: &str,
) -> (Bandwidth, Bandwidth) {
    let look = |names: &[Option<&str>], default: f64| match names
        .iter()
        .flatten()
        .find_map(|n| chip_bandwidth(n))
    {
        Some(gbs) => Bandwidth {
            gbs,
            guessed: false,
        },
        None => Bandwidth {
            gbs: default,
            guessed: true,
        },
    };
    let ram = match accelerator {
        Accelerator::DiscreteGpu => look(&[Some(cpu_name)], 45.0),
        _ => look(&[Some(cpu_name), gpu_name], 45.0),
    };
    let gpu = match accelerator {
        Accelerator::DiscreteGpu => look(&[gpu_name], 192.0),
        _ => ram,
    };
    (gpu, ram)
}

/// The installed RAM's bandwidth in GB/s, from the SMBIOS memory devices systemd's udev records
/// (`udevadm info -p /devices/virtual/dmi/id`, readable without root). Linux only.
fn installed_ram_bandwidth() -> Option<f64> {
    if !cfg!(all(target_os = "linux", not(target_os = "android"))) {
        return None;
    }
    let udev = std::fs::read_to_string("/run/udev/data/+dmi:id").ok()?;
    let gbs = udev_ram_bandwidth(&udev);
    tracing::debug!(?gbs, "RAM bandwidth from udev's SMBIOS memory devices");
    gbs
}

/// Sum over the memory devices of transfers per second times bus width. `None` if no device has
/// both, or the sum is implausible.
fn udev_ram_bandwidth(udev: &str) -> Option<f64> {
    use std::collections::HashMap;
    let props: HashMap<&str, &str> = udev
        .lines()
        .filter_map(|l| l.strip_prefix("E:")?.split_once('='))
        .collect();
    let num = |key: String| props.get(key.as_str())?.trim().parse::<f64>().ok();
    let n: u32 = props.get("MEMORY_ARRAY_NUM_DEVICES")?.trim().parse().ok()?;
    let gbs: f64 = (0..n.min(64))
        .filter(|i| props.get(format!("MEMORY_DEVICE_{i}_PRESENT").as_str()) != Some(&"0"))
        .filter_map(|i| {
            let mts = num(format!("MEMORY_DEVICE_{i}_CONFIGURED_SPEED_MTS"))
                .or_else(|| num(format!("MEMORY_DEVICE_{i}_SPEED_MTS")))?;
            let bits = num(format!("MEMORY_DEVICE_{i}_DATA_WIDTH"))?;
            Some(mts * bits / 8.0 / 1000.0)
        })
        .sum();
    (5.0..2000.0).contains(&gbs).then_some(gbs)
}

/// The bandwidth of the chip whose pattern is the longest substring of `name`.
fn chip_bandwidth(name: &str) -> Option<f64> {
    CHIPS
        .iter()
        .filter(|(pattern, _)| name.contains(pattern))
        .max_by_key(|(pattern, _)| pattern.len())
        .map(|&(_, gbs)| gbs)
}

/// GB/s by a substring of llama.cpp's device name, from vendor specs. Only chips with fixed
/// memory: x86 CPUs take RAM of many speeds (a Ryzen AI 7 350 has 45 to 128 GB/s).
const CHIPS: &[(&str, f64)] = &[
    ("Apple M1", 68.0),
    ("Apple M1 Pro", 200.0),
    ("Apple M1 Max", 400.0),
    ("Apple M1 Ultra", 800.0),
    ("Apple M2", 100.0),
    ("Apple M2 Pro", 200.0),
    ("Apple M2 Max", 400.0),
    ("Apple M2 Ultra", 800.0),
    ("Apple M3", 100.0),
    ("Apple M3 Pro", 150.0),
    ("Apple M3 Max", 300.0), // the lower bin; the top one has 400
    ("Apple M3 Ultra", 819.0),
    ("Apple M4", 120.0),
    ("Apple M4 Pro", 273.0),
    ("Apple M4 Max", 410.0), // the lower bin; the top one has 546
    ("Apple M5", 153.0),
    ("Apple M5 Pro", 307.0),
    ("Apple M5 Max", 460.0), // the lower bin; the top one has 614
    ("Apple M5 Ultra", 1200.0),
    ("Apple M6", 153.0), // 170 with 24 GB or more
    ("Apple A17 Pro", 51.2),
    ("Apple A18", 60.0), // and the A18 Pro of the MacBook Neo
    ("Apple A19", 68.2), // 75.8 in the iPhone 17 Pro
    ("RTX 3050 Laptop", 192.0),
    ("RTX 3060 Laptop", 336.0),
    ("RTX 3070 Laptop", 448.0),
    ("RTX 3080 Laptop", 448.0),
    ("RTX 3080 Ti Laptop", 512.0),
    ("RTX 4050 Laptop", 192.0),
    ("RTX 4060 Laptop", 256.0),
    ("RTX 4070 Laptop", 256.0),
    ("RTX 4080 Laptop", 432.0),
    ("RTX 4090 Laptop", 576.0),
    ("RTX 5060 Laptop", 384.0),
    ("RTX 5070 Laptop", 384.0),
    ("RTX 5070 Ti Laptop", 672.0),
    ("RTX 5080 Laptop", 896.0),
    ("RTX 5090 Laptop", 896.0),
    ("RTX 3060", 360.0),
    ("RTX 3060 Ti", 448.0),
    ("RTX 3070", 448.0),
    ("RTX 3070 Ti", 608.0),
    ("RTX 3080", 760.0),
    ("RTX 3080 Ti", 912.0),
    ("RTX 3090", 936.0),
    ("RTX 4060", 272.0),
    ("RTX 4060 Ti", 288.0),
    ("RTX 4070", 504.0),
    ("RTX 4070 Ti Super", 672.0),
    ("RTX 4080", 717.0),
    ("RTX 4090", 1008.0),
    ("RTX 5060", 448.0),
    ("RTX 5060 Ti", 448.0),
    ("RTX 5070", 672.0),
    ("RTX 5070 Ti", 896.0),
    ("RTX 5080", 960.0),
    ("RTX 5090", 1792.0),
    ("Radeon 8050S", 256.0), // Strix Halo: LPDDR5X-8000, 256-bit
    ("Radeon 8060S", 256.0),
    ("Ultra 5 226V", 136.0), // Lunar Lake: LPDDR5X-8533 on the package
    ("Ultra 5 228V", 136.0),
    ("Ultra 5 236V", 136.0),
    ("Ultra 5 238V", 136.0),
    ("Ultra 7 256V", 136.0),
    ("Ultra 7 258V", 136.0),
    ("Ultra 7 266V", 136.0),
    ("Ultra 7 268V", 136.0),
    ("Ultra 9 288V", 136.0),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_match_wins() {
        assert_eq!(chip_bandwidth("Apple M4 Pro"), Some(273.0));
        assert_eq!(chip_bandwidth("Apple M4"), Some(120.0));
        assert_eq!(
            chip_bandwidth("NVIDIA GeForce RTX 5070 Laptop GPU"),
            Some(384.0)
        );
        assert_eq!(
            chip_bandwidth("NVIDIA GeForce RTX 5070 Ti Laptop GPU"),
            Some(672.0)
        );
        assert_eq!(chip_bandwidth("NVIDIA GeForce RTX 5070"), Some(672.0));
        assert_eq!(chip_bandwidth("Some unknown CPU"), None);
    }

    #[test]
    fn ram_bandwidth_from_udev() {
        // The RTX 5070 laptop: one DDR5-5600 SODIMM, the other slot empty.
        let laptop = "E:MEMORY_ARRAY_NUM_DEVICES=2\nE:MEMORY_DEVICE_0_PRESENT=0\n\
            E:MEMORY_DEVICE_1_DATA_WIDTH=64\nE:MEMORY_DEVICE_1_SPEED_MTS=5600\n\
            E:MEMORY_DEVICE_1_CONFIGURED_SPEED_MTS=5600\n";
        assert_eq!(udev_ram_bandwidth(laptop), Some(44.8));
        // Soldered LPDDR5X-8000 as 8 devices of 16 bits: 128 GB/s.
        let lpddr: String = std::iter::once("E:MEMORY_ARRAY_NUM_DEVICES=8\n".to_string())
            .chain((0..8).map(|i| {
                format!("E:MEMORY_DEVICE_{i}_DATA_WIDTH=16\nE:MEMORY_DEVICE_{i}_SPEED_MTS=8000\n")
            }))
            .collect();
        assert_eq!(udev_ram_bandwidth(&lpddr), Some(128.0));
        assert_eq!(udev_ram_bandwidth("E:MEMORY_ARRAY_NUM_DEVICES=2\n"), None);
        assert_eq!(udev_ram_bandwidth(""), None);
    }
}
