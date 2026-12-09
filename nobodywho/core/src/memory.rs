use crate::errors::{MemoryDetectionError, MemoryError};
use crate::host_memory;
use std::path::Path;
use tracing::warn;

pub(crate) struct GgufModelInfo {
    pub n_layers: u32,
    pub file_size: u64,
}

pub(crate) struct ModelArchitecture {
    pub n_layers: u32,
    pub n_embd: u32,
    pub n_head: u32,
    pub n_head_kv: u32,
}

pub struct LoadingPlan {
    pub gpu_layers: u32,
    pub warnings: Vec<String>,
}

/// Free and total bytes of one memory pool.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Memory {
    pub free: u64,
    pub total: u64,
}

/// Where model weights and the KV cache can live.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SystemMemory {
    /// Host RAM, which integrated GPUs and Apple silicon share.
    pub ram: Memory,
    /// The discrete GPU with the most free VRAM. llama.cpp also uses any others, so we undercount.
    pub vram: Option<Memory>,
}

impl SystemMemory {
    /// Free memory for model weights, which llama.cpp can split across RAM and VRAM.
    pub(crate) fn free(self) -> u64 {
        self.ram.free + self.vram.map_or(0, |vram| vram.free)
    }

    /// Free memory, leaving a quarter of the total for the OS and other apps.
    pub(crate) fn usable(self) -> u64 {
        let total = self.ram.total + self.vram.map_or(0, |vram| vram.total);
        self.free().min(total * 3 / 4)
    }
}

fn device_free(d: &llama_cpp_2::LlamaBackendDevice) -> u64 {
    let memory_free = d.memory_free as u64;
    let memory_total = d.memory_total as u64;

    if memory_free > memory_total {
        warn!(?memory_free, ?memory_total, "Detected more free memory on the device than the total memory of the device. This should not happen.");
    }

    memory_free.min(memory_total)
}

fn backend_devices() -> Vec<llama_cpp_2::LlamaBackendDevice> {
    llama_cpp_2::list_llama_ggml_backend_devices()
}

/// Avoid the observed Adreno Q4_K shader abort (llama.cpp#12421), except Turnip.
fn is_unusable_android_gpu(device: &llama_cpp_2::LlamaBackendDevice) -> bool {
    if device.backend != "Vulkan" {
        return false;
    }
    let ident = format!("{} {}", device.description, device.name);
    let qualcomm = ident.contains("Adreno") || ident.contains("Qualcomm");
    qualcomm && !ident.contains("Turnip")
}

pub(crate) fn select_best_gpu() -> Option<llama_cpp_2::LlamaBackendDevice> {
    select_gpu_from(backend_devices())
}

fn usable_gpus(
    devices: Vec<llama_cpp_2::LlamaBackendDevice>,
) -> impl Iterator<Item = llama_cpp_2::LlamaBackendDevice> {
    devices
        .into_iter()
        .filter(|d| {
            matches!(
                d.device_type,
                llama_cpp_2::LlamaBackendDeviceType::Gpu
                    | llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu
            )
        })
        .filter(move |d| {
            let skip = cfg!(target_os = "android") && is_unusable_android_gpu(d);
            if skip {
                warn!(device = %d.description, "Skipping Adreno Vulkan shader failure; using OpenCL or CPU");
            }
            !skip
        })
}

fn select_gpu_from(
    devices: Vec<llama_cpp_2::LlamaBackendDevice>,
) -> Option<llama_cpp_2::LlamaBackendDevice> {
    usable_gpus(devices).max_by_key(|d| {
        let is_gpu = matches!(d.device_type, llama_cpp_2::LlamaBackendDeviceType::Gpu);
        let is_integrated_gpu = matches!(
            d.device_type,
            llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu
        );
        // Android can expose the same GPU through two APIs. Prefer Vulkan,
        // even though the OpenCL backend may be slightly faster, the
        // implementation in llama.cpp is... of questionable quality.
        //
        // FIXME(madsmtm): Could we select OpenCL on certain GPUs where we
        // know it works and is faster?
        let backend_priority = if cfg!(target_os = "android") {
            match d.backend.as_str() {
                "Vulkan" => 2,
                "OpenCL" => 1,
                _ => 0,
            }
        } else {
            0
        };
        (backend_priority, is_gpu, is_integrated_gpu, device_free(d))
    })
}

pub(crate) fn detect_memory(use_gpu: bool) -> Result<SystemMemory, MemoryDetectionError> {
    let host = host_memory::available()?;
    Ok(SystemMemory {
        ram: Memory {
            free: host.available_bytes,
            total: host.total_bytes,
        },
        vram: detect_vram(use_gpu),
    })
}

/// The VRAM of the discrete GPU with the most free, or `None` if device memory is host memory.
fn detect_vram(use_gpu: bool) -> Option<Memory> {
    // Integrated GPUs share RAM, and so does Apple silicon's Metal device, which reports `Gpu`.
    let apple_silicon = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));
    if !use_gpu || apple_silicon {
        return None;
    }
    usable_gpus(backend_devices())
        .filter(|d| matches!(d.device_type, llama_cpp_2::LlamaBackendDeviceType::Gpu))
        .max_by_key(device_free)
        .map(|gpu| Memory {
            free: device_free(&gpu),
            total: gpu.memory_total as u64,
        })
}

/// Whether a discrete GPU has `bytes` free. Without one, device memory is host memory.
pub(crate) fn gpu_has_room(bytes: u64) -> bool {
    detect_vram(true).is_none_or(|vram| vram.free >= bytes)
}

fn read_gguf_model_info(path: &Path) -> Option<GgufModelInfo> {
    let ctx = llama_cpp_2::gguf::GgufContext::from_file(path)?;
    let file_size = std::fs::metadata(path).ok()?.len();

    let find_u32 = |suffix: &str| {
        (0..ctx.n_kv())
            .find(|&i| ctx.key_at(i).is_some_and(|k| k.ends_with(suffix)))
            .map(|i| ctx.val_u32(i))
    };

    // llama.cpp counts offloadable layers as block_count + 1. The extra layer
    // is the output/embedding layer. If we only offload block_count layers,
    // layer 0 stays on CPU and every token requires a CPU<->GPU round-trip,
    // which can degrade performance by 3-30x depending on model size.
    let block_count = find_u32(".block_count")?;
    Some(GgufModelInfo {
        n_layers: block_count + 1,
        file_size,
    })
}

fn estimate_kv_cache_bytes(arch: &ModelArchitecture, n_ctx: u32) -> u64 {
    // KV cache: 2 (K+V) * n_layers * n_ctx * n_head_kv * head_dim * 2 bytes (f16)
    let head_dim = arch.n_embd.checked_div(arch.n_head).unwrap_or(64) as u64;
    2 * arch.n_layers as u64 * n_ctx as u64 * arch.n_head_kv as u64 * head_dim * 2
}

/// Compute how many GPU layers to offload based on available VRAM.
/// This function never fails: on any estimation error it falls back to current behavior.
pub(crate) fn plan_model_loading(
    model_path: &Path,
    mmproj_path: Option<&Path>,
    use_gpu: bool,
) -> LoadingPlan {
    if !use_gpu {
        return LoadingPlan {
            gpu_layers: 0,
            warnings: vec![],
        };
    }

    let Some(info) = read_gguf_model_info(model_path) else {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            warnings: vec![format!(
                "Could not parse GGUF metadata from {}. Falling back to full GPU offload.",
                model_path.display()
            )],
        };
    };

    let Some(gpu) = select_best_gpu() else {
        return LoadingPlan {
            gpu_layers: 0,
            warnings: vec![],
        };
    };

    let gpu_free = device_free(&gpu);
    let mut available = gpu_free;

    // Reserve space for projection model
    if let Some(mmproj) = mmproj_path {
        match std::fs::metadata(mmproj) {
            Ok(meta) => {
                let mmproj_size = meta.len();
                available = available.saturating_sub(mmproj_size);
            }
            Err(e) => {
                warn!(
                    "Could not read mmproj file size for {}: {}",
                    mmproj.display(),
                    e
                );
            }
        }
    }

    // Only zero if `block_count` is corrupt; offload everything and let llama.cpp complain.
    let per_layer = info
        .file_size
        .checked_div(info.n_layers as u64)
        .unwrap_or(0);
    let gpu_layers_estimate = available
        .checked_div(per_layer)
        .unwrap_or(u64::MAX)
        .min(info.n_layers as u64) as u32;
    let min_useful_layers = (info.n_layers as f64 * 0.1).ceil() as u32;

    let mut warnings = vec![];

    if gpu_layers_estimate < min_useful_layers {
        let available_gb = gpu_free as f64 / 1e9;
        let model_gb = info.file_size as f64 / 1e9;
        warnings.push(format!(
            "Only {gpu_layers_estimate}/{} layers would fit in GPU VRAM \
             ({available_gb:.1} GB free, model is {model_gb:.1} GB). \
             Skipping GPU offload and running on CPU only.",
            info.n_layers
        ));
        return LoadingPlan {
            gpu_layers: 0,
            warnings,
        };
    }

    if gpu_layers_estimate < info.n_layers {
        let available_gb = gpu_free as f64 / 1e9;
        warnings.push(format!(
            "Model does not fully fit in GPU VRAM ({available_gb:.1} GB free). \
             Offloading {gpu_layers_estimate}/{} layers to GPU; \
             remaining layers will run on CPU.",
            info.n_layers
        ));
    }

    LoadingPlan {
        gpu_layers: gpu_layers_estimate,
        warnings,
    }
}

// --- Context planning ---

pub struct ContextPlan {
    pub n_ctx: u32,
    pub n_ubatch: u32,
    pub warnings: Vec<String>,
}

/// Plan context parameters and validate memory for the requested context size.
/// Computes n_ubatch, checks both CPU and GPU memory,
/// and returns warnings (e.g. multimodal context too small).
pub(crate) fn plan_context(
    n_ctx: u32,
    has_projection_model: bool,
    arch: ModelArchitecture,
) -> Result<ContextPlan, MemoryError> {
    let n_ubatch = if has_projection_model {
        n_ctx.min(2048)
    } else {
        n_ctx.min(512)
    };

    let mut warnings = vec![];
    if has_projection_model && n_ctx < 2048 {
        warnings.push(
            "Context size is less than 2048, which is the default minimum for ingesting images. \
             This can cause issues."
                .to_string(),
        );
    }

    let devices = backend_devices();
    let cpu_free: u64 = devices
        .iter()
        .find(|d| matches!(d.device_type, llama_cpp_2::LlamaBackendDeviceType::Cpu))
        .map(device_free)
        .unwrap_or(0);

    let (total_available, available_gb_label) = match select_best_gpu() {
        Some(gpu) => (device_free(&gpu) + cpu_free, device_free(&gpu) as f64 / 1e9),
        None => (cpu_free, cpu_free as f64 / 1e9),
    };

    let kv_estimate = estimate_kv_cache_bytes(&arch, n_ctx);

    if kv_estimate > total_available {
        let max_n_ctx = (total_available * n_ctx as u64 / kv_estimate) as u32;
        return Err(MemoryError::InsufficientMemory {
            required_gb: kv_estimate as f64 / 1e9,
            available_gb: available_gb_label,
            suggestion: format!("reduce n_ctx to {max_n_ctx}"),
        });
    }

    Ok(ContextPlan {
        n_ctx,
        n_ubatch,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn reserves_a_quarter_of_total_memory() {
        let memory = SystemMemory {
            ram: Memory {
                free: 15 * GIB,
                total: 16 * GIB,
            },
            vram: None,
        };
        assert_eq!(memory.free(), 15 * GIB);
        assert_eq!(memory.usable(), 12 * GIB);
    }

    #[test]
    fn uses_constrained_available_host_memory() {
        let memory = SystemMemory {
            ram: Memory {
                free: 3 * GIB,
                total: 16 * GIB,
            },
            vram: None,
        };
        assert_eq!(memory.free(), 3 * GIB);
        assert_eq!(memory.usable(), 3 * GIB);
    }

    #[test]
    fn adds_discrete_gpu_memory() {
        let memory = SystemMemory {
            ram: Memory {
                free: 6 * GIB,
                total: 8 * GIB,
            },
            vram: Some(Memory {
                free: 7 * GIB,
                total: 8 * GIB,
            }),
        };
        assert_eq!(memory.free(), 13 * GIB);
        assert_eq!(memory.usable(), 12 * GIB);
    }
}
