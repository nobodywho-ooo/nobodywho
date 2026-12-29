use crate::errors::{MemoryDetectionError, MemoryError};
use crate::host_memory;
use crate::llm::LLAMA_BACKEND;
use llama_cpp_2::context::params::{LlamaContextParams, LlamaContextType};
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::{FitExtraModel, LlamaModelParams};
use std::path::Path;
use std::pin::Pin;
use tracing::{debug, info, warn};

pub(crate) struct GgufModelInfo {
    /// Offloadable layers: `block_count + 1`, as llama.cpp counts the output layer.
    pub n_layers: u32,
    pub file_size: u64,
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
    /// The VRAM of all discrete GPUs, which llama.cpp splits the layers across by free memory.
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

    /// The largest context that fits, with what `n_ctx` needs in the tightest pool and its
    /// free bytes. Each layer's KV cache sits with its layer, and `output_layer_bytes`
    /// (`fixed + per_token * n_ctx`) with the output layer.
    fn fit_context(
        self,
        gpu_layers: u32,
        n_layer: u32,
        n_ctx: u32,
        kv_per_token: u64,
        output_layer_bytes: (f64, f64),
    ) -> (f64, f64, u64) {
        // llama.cpp offloads the output layer first, then the last layers.
        let (gpu_layers, vram_free) = self.vram.map_or((0, 0), |vram| (gpu_layers, vram.free));
        let gpu_share = gpu_layers.saturating_sub(1).min(n_layer) as f64 / n_layer.max(1) as f64;
        // Per pool: (share of the KV cache, runs the output layer, free bytes).
        let pools = [
            (1.0 - gpu_share, gpu_layers == 0, self.ram.free),
            (gpu_share, gpu_layers > 0, vram_free),
        ];
        pools
            .into_iter()
            .map(|(kv_share, has_output_layer, free)| {
                let (fixed, output_per_token) = if has_output_layer {
                    output_layer_bytes
                } else {
                    (0.0, 0.0)
                };
                let per_token = kv_share * kv_per_token as f64 + output_per_token;
                // A pool holding none of the context limits nothing.
                let max_n_ctx = if per_token > 0.0 || fixed > 0.0 {
                    (free as f64 - fixed) / per_token
                } else {
                    f64::INFINITY
                };
                (max_n_ctx, fixed + per_token * n_ctx as f64, free)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("at least one pool")
    }
}

fn device_free(d: &llama_cpp_2::LlamaBackendDevice) -> u64 {
    let memory_free = d.memory_free as u64;
    let memory_total = d.memory_total as u64;

    if memory_free > memory_total {
        warn!(
            ?memory_free,
            ?memory_total,
            "Detected more free memory on the device than the total memory of the device. This should not happen."
        );
    }

    memory_free.min(memory_total)
}

fn backend_devices() -> Vec<llama_cpp_2::LlamaBackendDevice> {
    llama_cpp_2::list_llama_ggml_backend_devices(&LLAMA_BACKEND)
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

/// The GPUs with their own VRAM, which llama.cpp splits the layers across.
pub(crate) fn discrete_gpus() -> impl Iterator<Item = llama_cpp_2::LlamaBackendDevice> {
    // Integrated GPUs share RAM, and so do Apple silicon's and phones' GPUs, which report `Gpu`.
    let shared_ram = cfg!(any(
        all(target_vendor = "apple", target_arch = "aarch64"),
        target_os = "ios",
        target_os = "android"
    ));
    usable_gpus(backend_devices()).filter(move |d| {
        !shared_ram && matches!(d.device_type, llama_cpp_2::LlamaBackendDeviceType::Gpu)
    })
}

/// The VRAM of all discrete GPUs, or `None` if device memory is host memory.
fn detect_vram(use_gpu: bool) -> Option<Memory> {
    if !use_gpu {
        return None;
    }
    discrete_gpus()
        .map(|gpu| Memory {
            free: device_free(&gpu),
            total: gpu.memory_total as u64,
        })
        .reduce(|a, b| Memory {
            free: a.free + b.free,
            total: a.total + b.total,
        })
}

/// Whether each discrete GPU has `bytes` free, since a snapshot splits across them. Without one,
/// device memory is host memory.
pub(crate) fn gpu_has_room(bytes: u64) -> bool {
    discrete_gpus().all(|gpu| device_free(&gpu) >= bytes)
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

/// Context size the GPU offload is fitted for. A `Model` is loaded before any context
/// exists, so we size for the default chat context (`ChatConfig::n_ctx`).
pub(crate) const FIT_N_CTX: u32 = 4096;

/// Microbatch size of a chat context; projection models need bigger ones for images.
fn n_ubatch(has_projection_model: bool) -> u32 {
    if has_projection_model { 2048 } else { 512 }
}

/// Memory left free on each GPU after the fit, for the compositor, other apps and
/// driver allocations the dry run can't see.
const FIT_MARGIN_BYTES: usize = 512 * 1024 * 1024;

/// VRAM a context has to leave free, for what `plan_context` doesn't count: the state of recurrent
/// layers (90 MiB for Qwen3.8-27B) and small allocations while generating. Has to be below
/// `FIT_MARGIN_BYTES`, or a chat of the size we fitted for could be refused.
const CONTEXT_MARGIN_BYTES: u64 = 192 * 1024 * 1024;

/// VRAM a projection model needs besides its weights (230 MiB for Qwen3.8-27B's).
const MMPROJ_COMPUTE_BYTES: usize = 256 * 1024 * 1024;

/// GPU memory that MTP allocates once a chat starts, which llama.cpp's fit doesn't know about.
/// Without room for it, a model that just fits loads fine and then fails on the first message.
// FIXME(jonathan): remove this once llama.cpp's fit counts this memory itself.
fn uncounted_mtp_bytes(draft_path: &Path, bundled: bool, n_ubatch: u32) -> Option<usize> {
    // Skips the weights, so this takes 0.1-0.2 s even for big models. Reading only the file's header
    // would be faster still, but needs llama-cpp-rs to expose array lengths (`gguf_get_arr_n`).
    let params = LlamaModelParams::default().with_vocab_only(true);
    let draft = LlamaModel::load_from_file(&LLAMA_BACKEND, draft_path, &params)
        .inspect_err(|e| warn!(error = %e, "Could not read the MTP draft's vocabulary size"))
        .ok()?;
    let f32_bytes = size_of::<f32>();
    // The draft model scores every word in its vocabulary for each token in a batch. llama.cpp
    // picks draft tokens on the GPU from a copy of those scores, which has one extra row.
    let logits = draft.n_vocab() as usize * (n_ubatch as usize + 1) * f32_bytes;
    Some(if bundled {
        // The fit measures the draft layers in the model file, but not the copy above, nor the
        // main model's internal output (`n_embd` numbers per token) that the draft layers read.
        let arch = draft.meta_val_str("general.architecture").ok()?;
        let n_embd = draft
            .meta_val_str(&format!("{arch}.embedding_length"))
            .ok()?;
        let n_embd = n_embd.parse::<usize>().ok()?;
        logits + n_embd * (FIT_N_CTX as usize + 1) * f32_bytes
    } else {
        // The fit can't measure a draft model in its own file (Gemma 4), so count all of it:
        // the file itself, the scores and their copy.
        let weights = std::fs::metadata(draft_path).ok()?.len() as usize;
        weights + 2 * logits
    })
}

/// Fit GPU offload with llama.cpp's dry run, which counts the context and moves MoE experts to RAM
/// before whole layers. Returns the fitted params and GPU layers, or `None` if fitting failed.
pub(crate) fn fit_gpu_offload(
    params: LlamaModelParams,
    model_path: &Path,
    mmproj_path: Option<&Path>,
    draft_path: Option<&Path>,
    mtp_bundled: bool,
) -> Option<(Pin<Box<LlamaModelParams>>, u32)> {
    let Some(path) = model_path
        .to_str()
        .and_then(|p| std::ffi::CString::new(p).ok())
    else {
        warn!(
            ?model_path,
            "Model path can't be passed to llama.cpp's fit; estimating layers instead"
        );
        return None;
    };
    let file_size = |kind: &str, path: &Path| match std::fs::metadata(path) {
        Ok(meta) => meta.len() as usize,
        Err(e) => {
            warn!(kind, ?path, error = %e, "Could not read file size; fitting without it");
            0
        }
    };
    let n_ubatch = n_ubatch(mmproj_path.is_some());
    // The projection and draft models load after this one: the mmproj onto the first GPU,
    // a separate draft model split across all of them.
    let draft_bytes = draft_path.map_or(0, |path| {
        uncounted_mtp_bytes(path, mtp_bundled, n_ubatch).unwrap_or_else(|| {
            if mtp_bundled {
                0
            } else {
                file_size("MTP draft", path)
            }
        })
    });
    let mut margins = vec![FIT_MARGIN_BYTES + draft_bytes; llama_cpp_2::max_devices()];
    margins[0] += mmproj_path.map_or(0, |path| file_size("mmproj", path) + MMPROJ_COMPUTE_BYTES);
    // Mirror the context a default Chat creates (see `InferenceEngine::new`). Chats keep only
    // the sliding window of SWA layers; llama.cpp ignores this for models without them.
    let mut cparams = LlamaContextParams::default()
        .with_swa_full(false)
        .with_n_ctx(std::num::NonZero::new(FIT_N_CTX))
        .with_n_batch(FIT_N_CTX)
        .with_n_ubatch(n_ubatch)
        .with_n_rs_seq(draft_path.map_or(0, |_| crate::chat::MtpConfig::default().k_max));
    // Bundled MTP layers draft in a context of their own (see `InferenceEngine::new`).
    let mut draft_params = LlamaModelParams::default().with_load_mtp(true);
    let mut draft_cparams = LlamaContextParams::default()
        .with_n_ctx(std::num::NonZero::new(FIT_N_CTX))
        .with_n_batch(FIT_N_CTX)
        .with_n_ubatch(n_ubatch)
        .with_context_type(LlamaContextType::Mtp)
        .with_n_rs_seq(0);
    let extra = mtp_bundled.then(|| FitExtraModel {
        model_path: &path,
        params: &mut draft_params,
        context_params: &mut draft_cparams,
        shares_model: true,
    });
    let mut params = Box::pin(params);
    {
        // The fit swaps llama.cpp's global logger and fills static tables, so run one at a time.
        static FIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _fit_guard = FIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // `ggml_log_level` is u32 on most targets but i32 on MSVC, so let the literal infer it.
        let fitted = params.as_mut().fit_params(
            &path,
            &mut cparams,
            &mut margins,
            FIT_N_CTX,
            extra,
            4, // GGML_LOG_LEVEL_ERROR
        );
        if let Err(e) = fitted {
            warn!(error = %e, "Could not fit GPU offload with llama.cpp's dry run; estimating layers instead");
            return None;
        }
    }

    // A model that fits as is keeps the default of -1, meaning all layers.
    let n_layers = read_gguf_model_info(model_path).map(|info| info.n_layers);
    let gpu_layers = u32::try_from(params.n_gpu_layers()).unwrap_or(u32::MAX);
    let gpu_layers = n_layers.map_or(gpu_layers, |n_layers| gpu_layers.min(n_layers));
    let cpu_overrides = params.tensor_buft_override_patterns();
    info!(
        gpu_layers,
        n_layers,
        cpu_overrides = cpu_overrides.len(),
        n_ctx = FIT_N_CTX,
        "Fitted GPU offload with llama.cpp's dry run"
    );
    debug!(?cpu_overrides, "Tensors the fit keeps in RAM");
    if let Some(n_layers) = n_layers {
        if gpu_layers < (n_layers as f64 * 0.1).ceil() as u32 {
            warn!(
                gpu_layers,
                n_layers,
                "Too few layers fit in GPU VRAM. This can be slower than running on CPU only."
            );
        } else if gpu_layers < n_layers || !cpu_overrides.is_empty() {
            warn!(
                gpu_layers,
                n_layers,
                cpu_overrides = cpu_overrides.len(),
                "Model does not fully fit in GPU VRAM. Offloading some of it to GPU; \
                 the rest will run on CPU."
            );
        }
    }
    Some((params, gpu_layers))
}

/// Compute how many GPU layers to offload based on available VRAM.
/// This function never fails: on any estimation error it falls back to current behavior.
pub(crate) fn plan_model_loading(
    model_path: &Path,
    mmproj_path: Option<&Path>,
    use_gpu: bool,
) -> u32 {
    if !use_gpu {
        return 0;
    }

    let Some(info) = read_gguf_model_info(model_path) else {
        warn!(
            ?model_path,
            "Could not parse GGUF metadata. Falling back to full GPU offload."
        );
        return u32::MAX;
    };

    let Some(gpu) = select_best_gpu() else {
        return 0;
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
                warn!(?mmproj, error = %e, "Could not read mmproj file size");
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

    if gpu_layers_estimate < min_useful_layers {
        warn!(
            gpu_layers_estimate,
            n_layers = info.n_layers,
            gpu_free_gb = (gpu_free as f64 / 1e8).round() / 10.0,
            model_gb = (info.file_size as f64 / 1e8).round() / 10.0,
            "Too few layers would fit in GPU VRAM. Skipping GPU offload and running on CPU only."
        );
        return 0;
    }

    if gpu_layers_estimate < info.n_layers {
        warn!(
            gpu_layers_estimate,
            n_layers = info.n_layers,
            gpu_free_gb = (gpu_free as f64 / 1e8).round() / 10.0,
            "Model does not fully fit in GPU VRAM. Offloading some layers to GPU; \
             remaining layers will run on CPU."
        );
    }

    gpu_layers_estimate
}

// --- Context planning ---

/// Check a context of `n_ctx` tokens, plus its MTP draft context if `mtp`, fits where the
/// model's layers are, and return `n_ubatch`.
pub(crate) fn plan_context(
    n_ctx: u32,
    model: &crate::llm::Model,
    mtp: bool,
) -> Result<u32, MemoryError> {
    let has_projection_model = model.projection_model.is_some();
    let n_ubatch = n_ctx.min(n_ubatch(has_projection_model));

    if has_projection_model && n_ctx < 2048 {
        warn!(
            n_ctx,
            "Context size is less than 2048, which is the default minimum for ingesting images. \
             This can cause issues."
        );
    }

    // Recurrent models (Mamba, RWKV) have no KV cache. Some hybrids (Qwen3.5) make layer `i`
    // attention when `(i + 1) % full_attention_interval == 0`; for others we count every layer.
    let lm = &model.language_model;
    let n_layer = lm.n_layer();
    let arch_u32 = |key: &str| -> Option<u32> {
        let arch = lm.meta_val_str("general.architecture").ok()?;
        lm.meta_val_str(&format!("{arch}.{key}")).ok()?.parse().ok()
    };
    let kv_layers = if lm.is_recurrent() {
        0
    } else {
        arch_u32("full_attention_interval")
            .and_then(|interval| n_layer.checked_div(interval))
            .unwrap_or(n_layer)
    };
    // Many models (Qwen3, Qwen3.5) set a head size other than `n_embd / n_head`.
    let default_head_dim = (lm.n_embd() as u32).checked_div(lm.n_head()).unwrap_or(64);
    let k_dim = arch_u32("attention.key_length").unwrap_or(default_head_dim);
    let v_dim = arch_u32("attention.value_length").unwrap_or(default_head_dim);
    let f16_bytes = 2; // we don't quantize the KV cache (yet)
    let kv_per_layer = lm.n_head_kv() as u64 * (k_dim + v_dim) as u64 * f16_bytes;
    let kv_per_token = kv_layers as u64 * kv_per_layer;

    // An MTP draft context has a compute buffer of its own. Bundled MTP layers (Qwen3.5) also
    // keep a KV cache of their own, while a separate draft (Gemma 4) shares the target's.
    // Bundled layers also read the main model's internal output: `n_embd` f32s per context token.
    let (draft_vocab, draft_kv_layers, draft_input_per_token) =
        match model.draft_model.as_ref().filter(|_| mtp) {
            None => (0, 0, 0),
            Some(crate::llm::DraftModel::Bundled) => (
                lm.n_vocab(),
                arch_u32("nextn_predict_layers").unwrap_or(1),
                lm.n_embd() as u64 * 4,
            ),
            Some(crate::llm::DraftModel::Separate(draft)) => (draft.n_vocab(), 0, 0),
        };
    let n_contexts = if draft_vocab > 0 { 2.0 } else { 1.0 };

    // The KV estimate above does not model sliding-window layers or MLA (read with "kv_lora_rank").
    // FIXME(jonathan): use llama.cpp's dry run (`common_fit_measure`) instead of these estimates
    // for the KV cache and `output_layer_bytes`.
    if lm.n_swa() == 0
        && arch_u32("attention.kv_lora_rank").is_none()
        && let Ok(memory) =
            detect_memory(true).inspect_err(|e| warn!("Could not read available memory: {e}"))
    {
        // Each context's compute buffer is mostly f32 logits and an f16 attention mask; the
        // rest stays under a quarter more. A draft holds its logits twice, as picking its tokens
        // copies them, and its one-layer graph adds 5% (measured on Qwen3.8-27B). The MTP layers
        // come last, next to the output layer.
        let margin = memory.vram.as_ref().map_or(0, |_| CONTEXT_MARGIN_BYTES);
        let output_layer_bytes = (
            margin as f64
                + (lm.n_vocab() as f64 * 1.25 + draft_vocab as f64 * 2.05) * n_ubatch as f64 * 4.0,
            n_contexts * n_ubatch as f64 * 2.0 * 1.25
                + (draft_kv_layers as u64 * kv_per_layer + draft_input_per_token) as f64,
        );
        let (max_n_ctx, needed, free) = memory.fit_context(
            model.gpu_layers,
            n_layer,
            n_ctx,
            kv_per_token,
            output_layer_bytes,
        );
        debug!(
            kv_per_token,
            mtp,
            draft_kv_layers,
            ?output_layer_bytes,
            ?memory,
            gpu_layers = model.gpu_layers,
            max_n_ctx,
            "KV cache check"
        );
        if max_n_ctx < n_ctx as f64 {
            let max_n_ctx = max_n_ctx.max(0.0) as u32 / 256 * 256;
            return Err(MemoryError::InsufficientMemory {
                required_gb: needed / 1e9,
                available_gb: free as f64 / 1e9,
                suggestion: if max_n_ctx >= 512 {
                    format!("reduce n_ctx to {max_n_ctx}")
                } else {
                    "use a smaller model or free up memory".to_string()
                },
            });
        }
    } else {
        debug!("Skipping the KV cache check");
    }

    Ok(n_ubatch)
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
    fn context_fits_where_its_layers_are() {
        let dedicated = SystemMemory {
            ram: Memory {
                free: 32 * GIB,
                total: 64 * GIB,
            },
            vram: Some(Memory {
                free: 8 * GIB,
                total: 12 * GIB,
            }),
        };
        let shared = SystemMemory {
            ram: Memory {
                free: 30 * GIB,
                total: 64 * GIB,
            },
            vram: None,
        };
        let gib = GIB as f64;
        // 1 MiB of KV cache per token; 1 GiB of compute buffer plus 1 KiB per token.
        let fit = |memory: SystemMemory, gpu_layers| {
            memory.fit_context(gpu_layers, 32, 4096, 1 << 20, (gib, 1024.0))
        };
        let per_token = (1 << 20) as f64 + 1024.0;
        // All 32 layers and the output layer on the GPU (or the default of "all"): VRAM.
        let on_gpu = (
            (8.0 - 1.0) * gib / per_token,
            gib + 4096.0 * per_token,
            8 * GIB,
        );
        assert_eq!(fit(dedicated, 33), on_gpu);
        assert_eq!(fit(dedicated, u32::MAX), on_gpu);
        // The output layer and the last 16 layers: half the cache and the buffer in VRAM.
        let half = (1 << 19) as f64 + 1024.0;
        assert_eq!(fit(dedicated, 17).0, 7.0 * gib / half);
        // On the CPU: RAM.
        assert_eq!(fit(dedicated, 0).0, 31.0 * gib / per_token);
        // A GPU with no free memory and no layers holds none of the context.
        let full_vram = SystemMemory {
            vram: Some(Memory {
                free: 0,
                total: 12 * GIB,
            }),
            ..dedicated
        };
        assert_eq!(fit(full_vram, 0).0, 31.0 * gib / per_token);
        assert_eq!(fit(shared, 33).0, 29.0 * gib / per_token);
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
