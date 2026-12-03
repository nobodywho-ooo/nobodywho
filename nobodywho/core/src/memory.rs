use crate::errors::{MemoryDetectionError, MemoryError};
use crate::host_memory::{self, HostMemory};
use std::ffi::CStr;
use std::path::Path;
use tracing::warn;

/// Matches the tensors holding the experts of a mixture-of-experts model.
/// This is llama.cpp's `LLM_FFN_EXPS_REGEX`, which its `--cpu-moe` uses.
pub(crate) const EXPERT_TENSORS: &CStr = c"\\.ffn_(up|down|gate|gate_up)_(ch|)exps";

/// Free VRAM needed for a 2048-token ubatch when the experts are in host memory. Measured
/// on Gemma 4 26B-A4B: the compute buffer is 2.7 GiB at 2048 tokens and 0.5 GiB at 512.
const HOST_EXPERTS_BIG_UBATCH_VRAM: u64 = 4 * 1024 * 1024 * 1024;

pub(crate) struct GgufModelInfo {
    pub n_layers: u32,
    pub file_size: u64,
    /// Size of the tensors matching `EXPERT_TENSORS`, zero if there are none.
    pub expert_bytes: u64,
}

pub(crate) struct ModelArchitecture {
    pub n_layers: u32,
    pub n_embd: u32,
    pub n_head: u32,
    pub n_head_kv: u32,
}

pub struct LoadingPlan {
    pub gpu_layers: u32,
    /// Keep mixture-of-experts tensors in host memory (the rest goes to the GPU).
    pub host_experts: bool,
    pub warnings: Vec<String>,
}

pub(crate) struct AvailableMemory {
    pub free_bytes: u64,
    pub usable_bytes: u64,
}

#[derive(Clone, Copy)]
struct GpuMemory {
    free_bytes: u64,
    total_bytes: u64,
    shares_host_memory: bool,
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

fn gpu_shares_host_memory(
    device_type: llama_cpp_2::LlamaBackendDeviceType,
    apple_unified_memory: bool,
) -> bool {
    apple_unified_memory
        || matches!(
            device_type,
            llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu
        )
}

fn available_model_memory_from(
    host: HostMemory,
    gpus: &[GpuMemory],
    use_gpu: bool,
) -> AvailableMemory {
    let dedicated_gpu = if use_gpu {
        gpus.iter()
            .filter(|gpu| !gpu.shares_host_memory)
            .max_by_key(|gpu| gpu.free_bytes)
            .copied()
    } else {
        None
    };
    let total_bytes = host
        .total_bytes
        .saturating_add(dedicated_gpu.map(|gpu| gpu.total_bytes).unwrap_or(0));
    let free_bytes = host
        .available_bytes
        .saturating_add(dedicated_gpu.map(|gpu| gpu.free_bytes).unwrap_or(0))
        .min(total_bytes);

    AvailableMemory {
        free_bytes,
        usable_bytes: free_bytes.min(total_bytes.saturating_mul(3) / 4),
    }
}

pub(crate) fn available_model_memory(
    use_gpu: bool,
) -> Result<AvailableMemory, MemoryDetectionError> {
    let host = host_memory::available()?;
    let gpus = usable_gpus(backend_devices())
        .map(|device| GpuMemory {
            free_bytes: device_free(&device),
            total_bytes: device.memory_total as u64,
            shares_host_memory: gpu_shares_host_memory(
                device.device_type,
                cfg!(all(target_vendor = "apple", target_arch = "aarch64")),
            ),
        })
        .collect::<Vec<_>>();
    Ok(available_model_memory_from(host, &gpus, use_gpu))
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
    let expert_tensors = regex::Regex::new(&EXPERT_TENSORS.to_string_lossy()).ok()?;
    let expert_bytes = (0..ctx.n_tensors())
        .filter_map(|i| Some((ctx.tensor_name(i)?, ctx.tensor_size(i)?)))
        .filter(|(name, _)| expert_tensors.is_match(name))
        .map(|(_, size)| size as u64)
        .sum();
    Some(GgufModelInfo {
        n_layers: block_count + 1,
        file_size,
        expert_bytes,
    })
}

/// Whether everything but the experts of a mixture-of-experts model fits in `vram_bytes`.
fn fits_with_host_experts(info: &GgufModelInfo, vram_bytes: u64) -> bool {
    info.expert_bytes > 0 && info.file_size.saturating_sub(info.expert_bytes) <= vram_bytes
}

fn estimate_per_layer_bytes(info: &GgufModelInfo) -> u64 {
    if info.n_layers == 0 {
        return info.file_size;
    }
    info.file_size / info.n_layers as u64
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
            host_experts: false,
            warnings: vec![],
        };
    }

    let Some(info) = read_gguf_model_info(model_path) else {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            host_experts: false,
            warnings: vec![format!(
                "Could not parse GGUF metadata from {}. Falling back to full GPU offload.",
                model_path.display()
            )],
        };
    };

    let Some(gpu) = select_best_gpu() else {
        return LoadingPlan {
            gpu_layers: 0,
            host_experts: false,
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

    let per_layer = estimate_per_layer_bytes(&info);
    if per_layer == 0 {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            host_experts: false,
            warnings: vec![],
        };
    }

    let gpu_layers_estimate = (available / per_layer).min(info.n_layers as u64) as u32;
    let min_useful_layers = (info.n_layers as f64 * 0.1).ceil() as u32;

    // A mixture-of-experts model that doesn't fit: keep the experts in host memory and the
    // rest on the GPU. Few experts run per token, so this beats offloading whole layers.
    if gpu_layers_estimate < info.n_layers && fits_with_host_experts(&info, available) {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            host_experts: true,
            warnings: vec![format!(
                "Model does not fully fit in GPU VRAM ({:.1} GB free, model is {:.1} GB). \
                 Keeping its experts ({:.1} GB) in host memory, the rest on the GPU.",
                gpu_free as f64 / 1e9,
                info.file_size as f64 / 1e9,
                info.expert_bytes as f64 / 1e9
            )],
        };
    }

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
            host_experts: false,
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
        host_experts: false,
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
    host_experts: bool,
    arch: ModelArchitecture,
) -> Result<ContextPlan, MemoryError> {
    let kv_estimate = estimate_kv_cache_bytes(&arch, n_ctx);

    // Host-resident experts are copied to the GPU once per ubatch, so bigger ubatches
    // amortize the copy (measured on Gemma 4 26B-A4B: 512 -> 2048 is 1.7x faster prefill),
    // if the GPU has room for the bigger compute buffer.
    let host_experts_big_ubatch = host_experts
        && select_best_gpu().is_some_and(|gpu| {
            device_free(&gpu).saturating_sub(kv_estimate) >= HOST_EXPERTS_BIG_UBATCH_VRAM
        });
    let n_ubatch = if has_projection_model || host_experts_big_ubatch {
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
    use llama_cpp_2::LlamaBackendDeviceType::{Gpu, IntegratedGpu};

    const GIB: u64 = 1024 * 1024 * 1024;

    fn host(available: u64, total: u64) -> HostMemory {
        HostMemory {
            available_bytes: available,
            total_bytes: total,
        }
    }

    fn gpu(free: u64, total: u64, shares_host_memory: bool) -> GpuMemory {
        GpuMemory {
            free_bytes: free,
            total_bytes: total,
            shares_host_memory,
        }
    }

    #[test]
    fn expert_tensor_pattern_matches_only_experts() {
        let pattern = regex::Regex::new(&EXPERT_TENSORS.to_string_lossy()).unwrap();
        let experts = [
            "blk.0.ffn_gate_exps.weight",
            "blk.12.ffn_gate_up_exps.weight",
            "blk.3.ffn_down_exps.weight",
            "blk.7.ffn_up_chexps.weight",
        ];
        let others = [
            "blk.0.ffn_gate_inp.weight",
            "blk.0.ffn_up_shexp.weight",
            "blk.0.ffn_down.weight",
            "blk.0.attn_q.weight",
        ];
        assert!(experts.iter().all(|name| pattern.is_match(name)));
        assert!(!others.iter().any(|name| pattern.is_match(name)));
    }

    #[test]
    fn keeps_experts_in_host_memory_only_if_the_rest_fits() {
        let info = |expert_bytes| GgufModelInfo {
            n_layers: 31,
            file_size: 14 * GIB,
            expert_bytes,
        };
        assert!(fits_with_host_experts(&info(12 * GIB), 2 * GIB));
        assert!(!fits_with_host_experts(&info(12 * GIB), GIB));
        assert!(!fits_with_host_experts(&info(0), 16 * GIB));
    }

    #[test]
    fn reserves_a_quarter_of_total_memory() {
        let memory = available_model_memory_from(host(15 * GIB, 16 * GIB), &[], false);
        assert_eq!(memory.free_bytes, 15 * GIB);
        assert_eq!(memory.usable_bytes, 12 * GIB);
    }

    #[test]
    fn uses_constrained_available_host_memory() {
        let memory = available_model_memory_from(host(3 * GIB, 16 * GIB), &[], false);
        assert_eq!(memory.free_bytes, 3 * GIB);
        assert_eq!(memory.usable_bytes, 3 * GIB);
    }

    #[test]
    fn does_not_double_count_integrated_gpu_memory() {
        let memory = available_model_memory_from(
            host(6 * GIB, 8 * GIB),
            &[gpu(6 * GIB, 8 * GIB, true)],
            true,
        );
        assert_eq!(memory.free_bytes, 6 * GIB);
    }

    #[test]
    fn treats_apple_metal_gpu_as_unified_memory() {
        // llama.cpp's Metal device reports type Gpu (backend "MTL"), not IntegratedGpu.
        assert!(gpu_shares_host_memory(Gpu, true));
        let memory = available_model_memory_from(
            host(6 * GIB, 8 * GIB),
            &[gpu(6 * GIB, 8 * GIB, true)],
            true,
        );
        assert_eq!(memory.free_bytes, 6 * GIB);
    }

    #[test]
    fn only_integrated_gpus_share_memory_off_apple_silicon() {
        assert!(!gpu_shares_host_memory(Gpu, false));
        assert!(gpu_shares_host_memory(IntegratedGpu, false));
    }

    #[test]
    fn does_not_double_count_mac_memory() {
        // Measured on a 24 GiB M4 Pro Mac mini: 19.18 GiB host available,
        // Metal working set 17.76 GiB. Before the fix this summed to 36.99 GiB.
        let gpus = [gpu(
            17_760 * GIB / 1000,
            17_760 * GIB / 1000,
            gpu_shares_host_memory(Gpu, true),
        )];
        let memory = available_model_memory_from(host(19_180 * GIB / 1000, 24 * GIB), &gpus, true);
        assert_eq!(memory.free_bytes, 19_180 * GIB / 1000);
        assert_eq!(memory.usable_bytes, 18 * GIB);
    }

    #[test]
    fn adds_discrete_gpu_memory_when_enabled() {
        let gpus = [gpu(7 * GIB, 8 * GIB, false)];
        let with_gpu = available_model_memory_from(host(6 * GIB, 8 * GIB), &gpus, true);
        let without_gpu = available_model_memory_from(host(6 * GIB, 8 * GIB), &gpus, false);
        assert_eq!(with_gpu.free_bytes, 13 * GIB);
        assert_eq!(without_gpu.free_bytes, 6 * GIB);
    }
}
