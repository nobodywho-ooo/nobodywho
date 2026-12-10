//! What the selection needs to know about a device: its memory pools, which accelerator runs
//! the model, and the memory bandwidth that sets the decode speed.

use super::table;
use crate::errors::MemoryDetectionError;
use crate::host_memory;
use llama_cpp_2::LlamaBackendDeviceType as DeviceType;

const GIB: f64 = (1u64 << 30) as f64;

/// What runs the model's layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accelerator {
    /// Apple silicon: the GPU shares the RAM, up to Metal's working-set limit.
    Metal,
    /// A GPU with its own VRAM, next to the host RAM.
    DiscreteGpu,
    /// A GPU that shares the host RAM.
    IntegratedGpu,
    Cpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Ios,
    Android,
    Linux,
    Windows,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "ios") {
            Platform::Ios
        } else if cfg!(target_os = "android") {
            Platform::Android
        } else if cfg!(target_os = "linux") {
            Platform::Linux
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Other
        }
    }

    /// Phones: the OS decides how much the foreground app may use, and kills others for it.
    pub fn is_mobile(self) -> bool {
        matches!(self, Platform::Ios | Platform::Android)
    }
}

#[derive(Clone, Debug)]
pub struct Device {
    pub platform: Platform,
    pub accelerator: Accelerator,
    /// The Metal or discrete/integrated GPU's name, as llama.cpp reports it.
    pub gpu_name: Option<String>,
    pub cpu_name: String,
    pub ram_total: u64,
    /// Free RAM now. Only used on phones, where it is what the app may use.
    pub ram_available: u64,
    /// A discrete GPU's VRAM; 0 otherwise.
    pub vram_total: u64,
    /// Metal's `recommendedMaxWorkingSetSize`: the most the GPU may use of the shared RAM.
    pub gpu_working_set: Option<u64>,
    /// Memory bandwidth of the VRAM (discrete GPU) or of the shared RAM (everything else), GB/s.
    pub gpu_gbs: f64,
    /// Memory bandwidth of the host RAM, GB/s.
    pub ram_gbs: f64,
    /// True when `gpu_gbs` is a default because the GPU isn't in our table.
    pub gpu_bandwidth_guessed: bool,
    /// True when `ram_gbs` is a default because the CPU isn't in our table.
    pub ram_bandwidth_guessed: bool,
}

impl Device {
    /// Describe a device that isn't this one (a what-if), with bandwidths from the chip table.
    pub fn describe(
        platform: Platform,
        accelerator: Accelerator,
        gpu_name: Option<String>,
        cpu_name: String,
        ram_total: u64,
        vram_total: u64,
    ) -> Self {
        let gpu_working_set = (accelerator == Accelerator::Metal).then(|| {
            // Apple's limit is about two thirds of RAM on 8 GB Macs and three quarters above.
            let share = if ram_total as f64 <= 8.0 * GIB {
                0.67
            } else {
                0.75
            };
            (ram_total as f64 * share) as u64
        });
        Self::with_bandwidths(Device {
            platform,
            accelerator,
            gpu_name,
            cpu_name,
            ram_total,
            ram_available: ram_total,
            vram_total: if accelerator == Accelerator::DiscreteGpu {
                vram_total
            } else {
                0
            },
            gpu_working_set,
            gpu_gbs: 0.0,
            ram_gbs: 0.0,
            gpu_bandwidth_guessed: false,
            ram_bandwidth_guessed: false,
        })
    }

    /// This device, as llama.cpp's backends see it.
    pub fn detect(use_gpu: bool) -> Result<Self, MemoryDetectionError> {
        let host = host_memory::available()?;
        let devices = llama_cpp_2::list_llama_ggml_backend_devices();
        let cpu_name = devices
            .iter()
            .find(|d| matches!(d.device_type, DeviceType::Cpu))
            .map(|d| d.description.clone())
            .unwrap_or_else(|| "unknown CPU".to_string());
        let apple_silicon = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));
        let gpus: Vec<_> = if use_gpu {
            crate::memory::usable_gpus(devices).collect()
        } else {
            vec![]
        };
        let largest = |ty: fn(&DeviceType) -> bool| {
            gpus.iter()
                .filter(|d| ty(&d.device_type))
                .max_by_key(|d| d.memory_total)
        };
        let (accelerator, gpu, vram_total, gpu_working_set) = if apple_silicon {
            // Metal reports its device as a `Gpu`; its memory_total is the working-set limit.
            match largest(|t| matches!(t, DeviceType::Gpu | DeviceType::IntegratedGpu)) {
                Some(d) => (Accelerator::Metal, Some(d), 0, Some(d.memory_total as u64)),
                None => (Accelerator::Cpu, None, 0, None),
            }
        } else if let Some(d) = largest(|t| matches!(t, DeviceType::Gpu)) {
            (
                Accelerator::DiscreteGpu,
                Some(d),
                d.memory_total as u64,
                None,
            )
        } else if let Some(d) = largest(|t| matches!(t, DeviceType::IntegratedGpu)) {
            (Accelerator::IntegratedGpu, Some(d), 0, None)
        } else {
            (Accelerator::Cpu, None, 0, None)
        };
        Ok(Self::with_bandwidths(Device {
            platform: Platform::current(),
            accelerator,
            gpu_name: gpu.map(|d| d.description.clone()),
            cpu_name,
            ram_total: host.total_bytes,
            ram_available: host.available_bytes,
            vram_total,
            gpu_working_set,
            gpu_gbs: 0.0,
            ram_gbs: 0.0,
            gpu_bandwidth_guessed: false,
            ram_bandwidth_guessed: false,
        }))
    }

    fn with_bandwidths(mut self) -> Self {
        let t = table::devices();
        // (bandwidth, guessed)
        let look = |name: Option<&str>, default: f64| {
            name.and_then(|n| t.bandwidth(n))
                .map_or((default, true), |gbs| (gbs, false))
        };
        // Apple silicon: the CPU's name is the chip's too, so either one finds it.
        let apple_name = self.gpu_name.as_deref().or(Some(self.cpu_name.as_str()));
        let ram_gbs = match self.accelerator {
            Accelerator::Metal => look(apple_name, t.unknown.apple_gbs),
            _ if self.cpu_name.starts_with("Apple") => look(apple_name, t.unknown.apple_gbs),
            _ => look(Some(self.cpu_name.as_str()), t.unknown.ram_gbs),
        };
        let gpu_gbs = match self.accelerator {
            Accelerator::DiscreteGpu => look(self.gpu_name.as_deref(), t.unknown.discrete_gpu_gbs),
            _ => ram_gbs,
        };
        (self.ram_gbs, self.ram_bandwidth_guessed) = ram_gbs;
        (self.gpu_gbs, self.gpu_bandwidth_guessed) = gpu_gbs;
        self
    }

    /// True when either bandwidth is a default.
    pub fn bandwidth_guessed(&self) -> bool {
        self.gpu_bandwidth_guessed || self.ram_bandwidth_guessed
    }

    /// RAM the OS itself always uses (GUESSED until we measure it, see devices.toml).
    pub(crate) fn os_baseline(&self) -> u64 {
        let rules = &table::devices().budget;
        let steps = if self.platform == Platform::MacOs {
            &rules.macos_baseline
        } else {
            &rules.other_baseline
        };
        let total_gib = self.ram_total as f64 / GIB;
        let gib = steps
            .iter()
            .find(|[up_to, _]| total_gib <= *up_to + 0.5)
            .or(steps.last())
            .map(|[_, baseline]| *baseline)
            .unwrap_or(4.0);
        (gib * GIB) as u64
    }

    /// Short description for logs and the selection's reason.
    pub fn summary(&self) -> String {
        let gib = |b: u64| b as f64 / GIB;
        let gpu = self.gpu_name.as_deref().unwrap_or("no GPU");
        let mem = match self.accelerator {
            Accelerator::DiscreteGpu => format!(
                "{:.0} GiB VRAM at {:.0} GB/s + {:.0} GiB RAM at {:.0} GB/s",
                gib(self.vram_total),
                self.gpu_gbs,
                gib(self.ram_total),
                self.ram_gbs
            ),
            _ => format!(
                "{:.0} GiB RAM at {:.0} GB/s",
                gib(self.ram_total),
                self.ram_gbs
            ),
        };
        let guess = match (self.gpu_bandwidth_guessed, self.ram_bandwidth_guessed) {
            (true, true) if self.accelerator != Accelerator::DiscreteGpu => {
                " (bandwidth guessed: chip not in our table)"
            }
            (true, true) => " (bandwidths guessed: GPU and CPU not in our table)",
            (true, false) => " (VRAM bandwidth guessed: GPU not in our table)",
            (false, true) => " (RAM bandwidth guessed: CPU not in our table)",
            (false, false) => "",
        };
        format!(
            "{:?} on {gpu} / {}, {mem}{guess}",
            self.accelerator, self.cpu_name
        )
    }
}
