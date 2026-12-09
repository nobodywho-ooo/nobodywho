use crate::errors::{MemoryDetectionError, MemoryError};
use crate::host_memory::{self, HostMemory};
use std::ffi::{CStr, CString};
use std::path::Path;
use tracing::warn;

/// Matches the tensors holding the experts of a mixture-of-experts model.
/// This is llama.cpp's `LLM_FFN_EXPS_REGEX`, which its `--cpu-moe` uses.
pub(crate) const EXPERT_TENSORS: &CStr = c"\\.ffn_(up|down|gate|gate_up)_(ch|)exps";
const EXPERT_TENSORS_STR: &str = r"\.ffn_(up|down|gate|gate_up)_(ch|)exps";

/// Tensors that llama.cpp always keeps on the CPU (lazy-read / lookup tables),
/// so they must not be counted against GPU VRAM when planning offload.
/// Example: Qwen4-35B-A3B's 13.1 GiB `per_layer_token_embd.weight` n-gram table.
const CPU_ONLY_TENSOR_PREFIX: &str = "per_layer_token_embd";

/// VRAM headroom reserved for KV cache, recurrent state, and compute buffers when
/// packing partial MoE expert layers into the remaining VRAM of a GPU.
const PARTIAL_EXPERT_VRAM_HEADROOM: u64 = 1024 * 1024 * 1024;

/// Free VRAM needed for a 2048-token ubatch when the experts are in host memory. Measured
/// on Gemma 4 26B-A4B: the compute buffer is 2.7 GiB at 2048 tokens and 0.5 GiB at 512.
const HOST_EXPERTS_BIG_UBATCH_VRAM: u64 = 4 * 1024 * 1024 * 1024;

pub(crate) struct GgufModelInfo {
    pub n_layers: u32,
    pub file_size: u64,
    /// Size of tensors llama.cpp always keeps on CPU (e.g. `per_layer_token_embd`).
    pub cpu_only_bytes: u64,
    /// Per-block routed expert tensor sizes (`blk.<i>.ffn_*_exps`), indexed by block.
    /// Empty or all-zero for dense models.
    pub expert_layer_bytes: Vec<u64>,
}

impl GgufModelInfo {
    /// Bytes that would land in GPU VRAM under full offload (excluding CPU-only tables).
    pub(crate) fn offloadable_bytes(&self) -> u64 {
        self.file_size.saturating_sub(self.cpu_only_bytes)
    }

    pub(crate) fn expert_bytes(&self) -> u64 {
        self.expert_layer_bytes.iter().copied().sum()
    }

    /// Always-hot non-expert weights that stay on GPU under host-experts mode.
    pub(crate) fn non_expert_bytes(&self) -> u64 {
        self.offloadable_bytes().saturating_sub(self.expert_bytes())
    }
}

pub(crate) struct ModelArchitecture {
    pub n_layers: u32,
    pub n_embd: u32,
    pub n_head: u32,
    pub n_head_kv: u32,
}

pub struct LoadingPlan {
    pub gpu_layers: u32,
    /// Number of leading MoE blocks whose routed experts stay in host RAM
    /// (mirrors llama.cpp's `--n-cpu-moe N`). Zero means all experts live on GPU
    /// (or the model is dense).
    pub cpu_moe_layers: u32,
    pub warnings: Vec<String>,
}

impl LoadingPlan {
    /// True when at least one MoE layer keeps its routed experts in host memory.
    pub(crate) fn host_experts(&self) -> bool {
        self.cpu_moe_layers > 0
    }

    /// Buffer-type override regexes for `LlamaModelParams::add_cpu_buft_override`.
    /// Matches `blk.0..cpu_moe_layers-1` explicitly so a bundled MTP block (e.g. `blk.40`)
    /// is never accidentally pushed to the CPU.
    pub(crate) fn cpu_moe_override_patterns(&self) -> Vec<CString> {
        (0..self.cpu_moe_layers)
            .map(|i| {
                CString::new(format!(r"blk\.{i}{EXPERT_TENSORS_STR}"))
                    .expect("static ASCII regex has no interior NUL")
            })
            .collect()
    }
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
    let (cpu_only_bytes, expert_layer_bytes) = (0..ctx.n_tensors())
        .filter_map(|i| Some((ctx.tensor_name(i)?, ctx.tensor_size(i)? as u64)))
        .fold(
            (0u64, vec![0u64; block_count as usize]),
            |(cpu_only, mut experts), (name, size)| {
                if name.starts_with(CPU_ONLY_TENSOR_PREFIX) {
                    (cpu_only.saturating_add(size), experts)
                } else if expert_tensors.is_match(name) {
                    if let Some(idx) = parse_block_index(name) {
                        if let Some(slot) = experts.get_mut(idx) {
                            *slot = slot.saturating_add(size);
                        }
                    }
                    (cpu_only, experts)
                } else {
                    (cpu_only, experts)
                }
            },
        );
    Some(GgufModelInfo {
        n_layers: block_count + 1,
        file_size,
        cpu_only_bytes,
        expert_layer_bytes,
    })
}

fn parse_block_index(tensor_name: &str) -> Option<usize> {
    tensor_name
        .strip_prefix("blk.")?
        .split('.')
        .next()?
        .parse()
        .ok()
}

/// How many leading MoE blocks must keep their experts in host RAM so the always-hot
/// weights plus as many upper expert layers as safely fit live in `vram_bytes`.
/// Returns `None` if the model is not MoE or even the non-expert weights don't fit.
fn plan_cpu_moe_layers(info: &GgufModelInfo, vram_bytes: u64) -> Option<u32> {
    if info.expert_bytes() == 0 || info.non_expert_bytes() > vram_bytes {
        return None;
    }
    let expert_budget = vram_bytes
        .saturating_sub(info.non_expert_bytes())
        .saturating_sub(PARTIAL_EXPERT_VRAM_HEADROOM);
    // Pack upper layers (near output.weight) into spare VRAM first, matching llama.cpp's
    // `--n-cpu-moe N` which keeps blocks 0..N on CPU.
    let gpu_expert_layers = info
        .expert_layer_bytes
        .iter()
        .rev()
        .scan(0u64, |used, &layer_bytes| {
            let next = used.saturating_add(layer_bytes);
            (next <= expert_budget).then(|| {
                *used = next;
            })
        })
        .count();
    Some(
        info.expert_layer_bytes
            .len()
            .saturating_sub(gpu_expert_layers) as u32,
    )
}

fn estimate_per_layer_bytes(info: &GgufModelInfo) -> u64 {
    let offloadable = info.offloadable_bytes();
    if info.n_layers == 0 {
        return offloadable;
    }
    offloadable / info.n_layers as u64
}

fn estimate_kv_cache_bytes(arch: &ModelArchitecture, n_ctx: u32) -> u64 {
    // KV cache: 2 (K+V) * n_layers * n_ctx * n_head_kv * head_dim * 2 bytes (f16)
    let head_dim = arch.n_embd.checked_div(arch.n_head).unwrap_or(64) as u64;
    2 * arch.n_layers as u64 * n_ctx as u64 * arch.n_head_kv as u64 * head_dim * 2
}

fn file_size_or_warn(path: &Path, label: &str) -> u64 {
    match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(e) => {
            warn!(
                "Could not read {label} file size for {}: {}",
                path.display(),
                e
            );
            0
        }
    }
}

fn plan_loading_for_vram(info: &GgufModelInfo, gpu_free: u64, available: u64) -> LoadingPlan {
    let per_layer = estimate_per_layer_bytes(info);
    if per_layer == 0 {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            cpu_moe_layers: 0,
            warnings: vec![],
        };
    }

    let gpu_layers_estimate = (available / per_layer).min(info.n_layers as u64) as u32;
    let min_useful_layers = (info.n_layers as f64 * 0.1).ceil() as u32;

    // A mixture-of-experts model that doesn't fit: keep always-hot weights and as many
    // upper expert layers as fit on GPU, and leave the rest of the experts in host RAM.
    if gpu_layers_estimate < info.n_layers {
        if let Some(cpu_moe_layers) = plan_cpu_moe_layers(info, available) {
            let total_blocks = info.expert_layer_bytes.len();
            let gpu_expert_layers = total_blocks.saturating_sub(cpu_moe_layers as usize);
            return LoadingPlan {
                gpu_layers: u32::MAX,
                cpu_moe_layers,
                warnings: vec![format!(
                    "Model does not fully fit in GPU VRAM ({:.1} GB free, offloadable weights {:.1} GB). \
                     Keeping {cpu_moe_layers}/{total_blocks} MoE expert layers in host memory, \
                     always-hot weights and {gpu_expert_layers}/{total_blocks} expert layers on GPU.",
                    gpu_free as f64 / 1e9,
                    info.offloadable_bytes() as f64 / 1e9,
                )],
            };
        }
    }

    let mut warnings = vec![];

    if gpu_layers_estimate < min_useful_layers {
        let available_gb = gpu_free as f64 / 1e9;
        let model_gb = info.offloadable_bytes() as f64 / 1e9;
        warnings.push(format!(
            "Only {gpu_layers_estimate}/{} layers would fit in GPU VRAM \
             ({available_gb:.1} GB free, model is {model_gb:.1} GB). \
             Skipping GPU offload and running on CPU only.",
            info.n_layers
        ));
        return LoadingPlan {
            gpu_layers: 0,
            cpu_moe_layers: 0,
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
        cpu_moe_layers: 0,
        warnings,
    }
}

/// Compute how many GPU layers to offload based on available VRAM.
/// This function never fails: on any estimation error it falls back to current behavior.
pub(crate) fn plan_model_loading(
    model_path: &Path,
    mmproj_path: Option<&Path>,
    draft_path: Option<&Path>,
    use_gpu: bool,
) -> LoadingPlan {
    if !use_gpu {
        return LoadingPlan {
            gpu_layers: 0,
            cpu_moe_layers: 0,
            warnings: vec![],
        };
    }

    let Some(info) = read_gguf_model_info(model_path) else {
        return LoadingPlan {
            gpu_layers: u32::MAX,
            cpu_moe_layers: 0,
            warnings: vec![format!(
                "Could not parse GGUF metadata from {}. Falling back to full GPU offload.",
                model_path.display()
            )],
        };
    };

    let Some(gpu) = select_best_gpu() else {
        return LoadingPlan {
            gpu_layers: 0,
            cpu_moe_layers: 0,
            warnings: vec![],
        };
    };

    let gpu_free = device_free(&gpu);
    let reserved_mmproj = mmproj_path.map_or(0, |p| file_size_or_warn(p, "mmproj"));
    let reserved_draft = draft_path.map_or(0, |p| file_size_or_warn(p, "draft"));
    let available = gpu_free
        .saturating_sub(reserved_mmproj)
        .saturating_sub(reserved_draft);

    plan_loading_for_vram(&info, gpu_free, available)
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
        let info = |per_layer_expert| GgufModelInfo {
            n_layers: 31,
            file_size: 14 * GIB,
            cpu_only_bytes: 0,
            expert_layer_bytes: vec![per_layer_expert; 30],
        };
        assert_eq!(
            plan_cpu_moe_layers(&info(400 * 1024 * 1024), 2 * GIB + 300 * 1024 * 1024),
            Some(30)
        );
        assert_eq!(plan_cpu_moe_layers(&info(400 * 1024 * 1024), GIB), None);
        assert_eq!(plan_cpu_moe_layers(&info(0), 16 * GIB), None);
    }

    #[test]
    fn excludes_cpu_only_ple_table_and_packs_partial_experts_on_qwen4() {
        // Mirrors Qwen4-35B-A3B-Q4_K_M on an 8 GiB RX 7700S:
        // 33.525 GiB total = 13.113 GiB PLE (CPU-only) + 18.164 GiB routed experts (40 x 465 MiB) + 2.247 GiB hot.
        let mib = 1024 * 1024;
        let info = GgufModelInfo {
            n_layers: 41,
            file_size: 34_330 * mib,
            cpu_only_bytes: 13_428 * mib,
            expert_layer_bytes: vec![465 * mib; 40],
        };
        let vram = 8_149 * mib;
        let plan = plan_loading_for_vram(&info, vram, vram);
        assert_eq!(plan.gpu_layers, u32::MAX);
        assert!(plan.host_experts());
        // 8149 - 2302 (hot) - 1024 (headroom) = 4823 MiB -> 10 expert layers fit on GPU, 30 on CPU.
        assert_eq!(plan.cpu_moe_layers, 30);
        let patterns = plan.cpu_moe_override_patterns();
        assert_eq!(patterns.len(), 30);
        assert_eq!(
            patterns[0].to_str().unwrap(),
            r"blk\.0\.ffn_(up|down|gate|gate_up)_(ch|)exps"
        );
        assert_eq!(
            patterns[29].to_str().unwrap(),
            r"blk\.29\.ffn_(up|down|gate|gate_up)_(ch|)exps"
        );
    }

    #[test]
    fn full_offload_when_non_ple_model_fits_in_vram() {
        let mib = 1024 * 1024;
        let info = GgufModelInfo {
            n_layers: 41,
            file_size: 34_330 * mib,
            cpu_only_bytes: 13_428 * mib,
            expert_layer_bytes: vec![465 * mib; 40],
        };
        let vram = 24 * GIB;
        let plan = plan_loading_for_vram(&info, vram, vram);
        assert_eq!(plan.gpu_layers, 41);
        assert_eq!(plan.cpu_moe_layers, 0);
        assert!(!plan.host_experts());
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
