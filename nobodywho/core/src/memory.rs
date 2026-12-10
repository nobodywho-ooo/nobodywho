use crate::errors::{MemoryDetectionError, MemoryError};
use crate::host_memory;
use llama_cpp_2::model::params::LlamaModelParams;
use std::collections::HashMap;
use std::path::Path;
use std::pin::Pin;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Minimum usable discrete VRAM before splitting across iGPU + dGPU is worthwhile;
/// below this (e.g. another process holds most of the dGPU's VRAM), offload solely to the iGPU.
const MIN_DUAL_GPU_DGPU_BYTES: u64 = 1024 * 1024 * 1024;

/// Headroom reserved on the discrete GPU when computing a dGPU-favoring `tensor_split`
/// across `[iGPU, dGPU]` (covers KV cache, recurrent state, and compute buffers).
const DUAL_GPU_DGPU_HEADROOM: u64 = 1024 * 1024 * 1024;

/// Prefix of CPU-only lazy-read tables (e.g. Qwen4's 13.1 GiB `per_layer_token_embd.weight`)
/// excluded when estimating offloadable model size for `tensor_split`.
const CPU_ONLY_TENSOR_PREFIX: &str = "per_layer_token_embd";

pub(crate) struct GgufModelInfo {
    pub n_layers: u32,
    pub file_size: u64,
    /// Size of tensors llama.cpp always keeps on CPU (e.g. `per_layer_token_embd`).
    pub cpu_only_bytes: u64,
}

impl GgufModelInfo {
    fn offloadable_bytes(&self) -> u64 {
        self.file_size.saturating_sub(self.cpu_only_bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GpuCandidate {
    index: usize,
    /// Raw free memory reported by the backend (e.g. Vulkan GTT limit for an iGPU).
    raw_free: u64,
    /// Usable free memory (capped by host RAM for integrated GPUs).
    usable_free: u64,
    is_discrete: bool,
    backend: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UmaFallback {
    Dual {
        igpu: GpuCandidate,
        dgpu: GpuCandidate,
    },
    IgpuOnly {
        igpu: GpuCandidate,
    },
}

pub(crate) struct ModelArchitecture {
    pub n_layers: u32,
    pub n_embd: u32,
    pub n_head: u32,
    pub n_head_kv: u32,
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

struct GgufContextGuard(*mut llama_cpp_sys_2::gguf_context);
impl Drop for GgufContextGuard {
    fn drop(&mut self) {
        unsafe { llama_cpp_sys_2::gguf_free(self.0) };
    }
}

/// Sum bytes of tensors llama.cpp always keeps on CPU (e.g. `per_layer_token_embd`).
fn read_cpu_only_bytes(path: &Path) -> u64 {
    let Some(c_path) = path.to_str().and_then(|p| std::ffi::CString::new(p).ok()) else {
        return 0;
    };
    let raw = unsafe {
        llama_cpp_sys_2::gguf_init_from_file(
            c_path.as_ptr(),
            llama_cpp_sys_2::gguf_init_params {
                no_alloc: true,
                ctx: ptr::null_mut(),
            },
        )
    };
    if raw.is_null() {
        return 0;
    }
    let _guard = GgufContextGuard(raw);
    let n_tensors = unsafe { llama_cpp_sys_2::gguf_get_n_tensors(raw) };
    (0..n_tensors)
        .filter_map(|i| {
            let name_ptr = unsafe { llama_cpp_sys_2::gguf_get_tensor_name(raw, i) };
            if name_ptr.is_null() {
                return None;
            }
            let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) }
                .to_str()
                .ok()?;
            name.starts_with(CPU_ONLY_TENSOR_PREFIX)
                .then(|| unsafe { llama_cpp_sys_2::gguf_get_tensor_size(raw, i) as u64 })
        })
        .sum()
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
    let cpu_only_bytes = read_cpu_only_bytes(path);
    Some(GgufModelInfo {
        n_layers: block_count + 1,
        file_size,
        cpu_only_bytes,
    })
}

fn estimate_kv_cache_bytes(arch: &ModelArchitecture, n_ctx: u32) -> u64 {
    // KV cache: 2 (K+V) * n_layers * n_ctx * n_head_kv * head_dim * 2 bytes (f16)
    let head_dim = arch.n_embd.checked_div(arch.n_head).unwrap_or(64) as u64;
    2 * arch.n_layers as u64 * n_ctx as u64 * arch.n_head_kv as u64 * head_dim * 2
}

/// Context size the GPU offload is fitted for. A `Model` is loaded before any context
/// exists, so we size for the default chat context (`ChatConfig::n_ctx`).
pub(crate) const FIT_N_CTX: u32 = 4096;

/// Microbatch size of a chat context; projection models need bigger ones for images.
fn n_ubatch(has_projection_model: bool) -> u32 {
    if has_projection_model {
        2048
    } else {
        512
    }
}

/// Memory left free on each GPU after the fit, for the compositor, other apps and
/// driver allocations the dry run can't see.
const FIT_MARGIN_BYTES: usize = 512 * 1024 * 1024;

// --- Tiny ggml micro-benchmark to distinguish capable APUs from display-only iGPUs ---

struct GgmlBackendGuard(llama_cpp_sys_2::ggml_backend_t);
impl Drop for GgmlBackendGuard {
    fn drop(&mut self) {
        unsafe { llama_cpp_sys_2::ggml_backend_free(self.0) };
    }
}

struct GgmlContextGuard(*mut llama_cpp_sys_2::ggml_context);
impl Drop for GgmlContextGuard {
    fn drop(&mut self) {
        unsafe { llama_cpp_sys_2::ggml_free(self.0) };
    }
}

struct GgmlBufferGuard(llama_cpp_sys_2::ggml_backend_buffer_t);
impl Drop for GgmlBufferGuard {
    fn drop(&mut self) {
        unsafe { llama_cpp_sys_2::ggml_backend_buffer_free(self.0) };
    }
}

/// Times 3 passes of a tiny Q4_0 matmul (`[2048, 2048] x [2048, 64]`, ~536 MFLOPs)
/// on a single ggml device after 1 warmup pass. Returns `None` if initialization or
/// execution fails.
fn bench_device_matmul(
    dev: llama_cpp_sys_2::ggml_backend_dev_t,
    cpu_threads: Option<i32>,
) -> Option<Duration> {
    if dev.is_null() {
        return None;
    }
    const K: i64 = 2048;
    const N: i64 = 2048;
    const M: i64 = 64;
    const TIMED_RUNS: usize = 3;

    // Declare guards in drop-safe reverse order: backend outlives ctx_tensors & buf,
    // which outlive ctx_graph.
    let backend = unsafe { llama_cpp_sys_2::ggml_backend_dev_init(dev, ptr::null()) };
    if backend.is_null() {
        return None;
    }
    let _backend_guard = GgmlBackendGuard(backend);
    if let Some(threads) = cpu_threads {
        unsafe { llama_cpp_sys_2::ggml_backend_cpu_set_n_threads(backend, threads) };
    }

    let tensor_mem = unsafe { llama_cpp_sys_2::ggml_tensor_overhead() } * 8;
    let ctx_tensors = unsafe {
        llama_cpp_sys_2::ggml_init(llama_cpp_sys_2::ggml_init_params {
            mem_size: tensor_mem,
            mem_buffer: ptr::null_mut(),
            no_alloc: true,
        })
    };
    if ctx_tensors.is_null() {
        return None;
    }
    let _ctx_tensors_guard = GgmlContextGuard(ctx_tensors);

    let a = unsafe {
        llama_cpp_sys_2::ggml_new_tensor_2d(ctx_tensors, llama_cpp_sys_2::GGML_TYPE_Q4_0, K, N)
    };
    let b = unsafe {
        llama_cpp_sys_2::ggml_new_tensor_2d(ctx_tensors, llama_cpp_sys_2::GGML_TYPE_F32, K, M)
    };
    let c = unsafe { llama_cpp_sys_2::ggml_mul_mat(ctx_tensors, a, b) };
    if a.is_null() || b.is_null() || c.is_null() {
        return None;
    }

    let buf = unsafe { llama_cpp_sys_2::ggml_backend_alloc_ctx_tensors(ctx_tensors, backend) };
    if buf.is_null() {
        return None;
    }
    let _buf_guard = GgmlBufferGuard(buf);

    // Zero-filled Q4_0 and F32 buffers are valid finite 0.0 tensors.
    let a_bytes = unsafe { llama_cpp_sys_2::ggml_nbytes(a) };
    let b_bytes = unsafe { llama_cpp_sys_2::ggml_nbytes(b) };
    let zeros = vec![0u8; a_bytes.max(b_bytes)];
    unsafe {
        llama_cpp_sys_2::ggml_backend_tensor_set(a, zeros.as_ptr().cast(), 0, a_bytes);
        llama_cpp_sys_2::ggml_backend_tensor_set(b, zeros.as_ptr().cast(), 0, b_bytes);
    }

    let graph_mem = unsafe { llama_cpp_sys_2::ggml_graph_overhead() };
    let ctx_graph = unsafe {
        llama_cpp_sys_2::ggml_init(llama_cpp_sys_2::ggml_init_params {
            mem_size: graph_mem,
            mem_buffer: ptr::null_mut(),
            no_alloc: true,
        })
    };
    if ctx_graph.is_null() {
        return None;
    }
    let _ctx_graph_guard = GgmlContextGuard(ctx_graph);

    let gf = unsafe { llama_cpp_sys_2::ggml_new_graph(ctx_graph) };
    if gf.is_null() {
        return None;
    }
    unsafe { llama_cpp_sys_2::ggml_build_forward_expand(gf, c) };

    // Warmup compiles/caches shaders and brings clocks up.
    if unsafe { llama_cpp_sys_2::ggml_backend_graph_compute(backend, gf) }
        != llama_cpp_sys_2::GGML_STATUS_SUCCESS
    {
        return None;
    }

    let start = Instant::now();
    for _ in 0..TIMED_RUNS {
        if unsafe { llama_cpp_sys_2::ggml_backend_graph_compute(backend, gf) }
            != llama_cpp_sys_2::GGML_STATUS_SUCCESS
        {
            return None;
        }
    }
    Some(start.elapsed())
}

/// Returns true if the integrated GPU at `igpu_index` is meaningfully faster (>= 1.25x)
/// than the host CPU on a small Q4_0 matmul. Cached per device index for the process lifetime.
fn igpu_beats_cpu(igpu_index: usize) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<usize, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&cached) = cache.lock().unwrap().get(&igpu_index) {
        return cached;
    }

    let igpu_dev = unsafe { llama_cpp_sys_2::ggml_backend_dev_get(igpu_index) };
    let cpu_dev = unsafe {
        llama_cpp_sys_2::ggml_backend_dev_by_type(llama_cpp_sys_2::GGML_BACKEND_DEVICE_TYPE_CPU)
    };
    let n_threads = crate::cpu::inference_thread_count(None) as i32;

    let result = match (
        bench_device_matmul(igpu_dev, None),
        bench_device_matmul(cpu_dev, Some(n_threads)),
    ) {
        (Some(igpu_time), Some(cpu_time)) => {
            // Require >= 1.25x win over CPU to avoid offloading onto marginal display iGPUs.
            let faster = igpu_time.saturating_mul(5) <= cpu_time.saturating_mul(4);
            info!(
                igpu_index,
                igpu_ms = igpu_time.as_secs_f64() * 1e3,
                cpu_ms = cpu_time.as_secs_f64() * 1e3,
                use_igpu = faster,
                "Benchmarked integrated GPU vs CPU for overflow offload"
            );
            faster
        }
        (igpu_res, cpu_res) => {
            warn!(
                igpu_index,
                igpu_ok = igpu_res.is_some(),
                cpu_ok = cpu_res.is_some(),
                "iGPU vs CPU micro-benchmark failed; skipping integrated GPU offload"
            );
            false
        }
    };

    cache.lock().unwrap().insert(igpu_index, result);
    result
}

fn select_uma_candidates(
    devices: Vec<llama_cpp_2::LlamaBackendDevice>,
    host_usable: Option<u64>,
) -> (Option<GpuCandidate>, Option<GpuCandidate>) {
    let candidates: Vec<GpuCandidate> = usable_gpus(devices)
        .map(|d| {
            let is_discrete = matches!(d.device_type, llama_cpp_2::LlamaBackendDeviceType::Gpu);
            let raw_free = device_free(&d);
            // Cap iGPU memory by usable host RAM so static GTT/Shared GPU Memory limits
            // don't cause swap thrashing on RAM-constrained laptops.
            let usable_free = match (is_discrete, host_usable) {
                (false, Some(cap)) => raw_free.min(cap),
                _ => raw_free,
            };
            GpuCandidate {
                index: d.index,
                raw_free,
                usable_free,
                is_discrete,
                backend: d.backend,
            }
        })
        .collect();
    let best_discrete = candidates
        .iter()
        .filter(|c| c.is_discrete)
        .max_by_key(|c| c.usable_free)
        .cloned();
    let best_integrated = candidates
        .iter()
        .filter(|c| !c.is_discrete)
        .max_by_key(|c| c.usable_free)
        .cloned();
    (best_discrete, best_integrated)
}

/// Choose whether to retry an overflowing discrete-GPU fit using an integrated UMA GPU.
fn choose_uma_fallback(
    dgpu: Option<&GpuCandidate>,
    igpu: Option<&GpuCandidate>,
    draft_bytes: u64,
) -> Option<UmaFallback> {
    let (dgpu, igpu) = (dgpu?, igpu?);
    let dgpu_usable = dgpu
        .usable_free
        .saturating_sub(draft_bytes)
        .saturating_sub(FIT_MARGIN_BYTES as u64);

    if igpu.backend == dgpu.backend && dgpu_usable >= MIN_DUAL_GPU_DGPU_BYTES {
        return Some(UmaFallback::Dual {
            igpu: igpu.clone(),
            dgpu: dgpu.clone(),
        });
    }
    if igpu.usable_free > dgpu.usable_free {
        return Some(UmaFallback::IgpuOnly { igpu: igpu.clone() });
    }
    None
}

/// Margin to give `fit_params` for an iGPU so it respects actual free host RAM
/// even when the driver reports a larger static GTT / Shared GPU Memory heap.
fn igpu_fit_margin(igpu: &GpuCandidate) -> usize {
    let cap_margin = igpu.raw_free.saturating_sub(igpu.usable_free) as usize;
    cap_margin.max(FIT_MARGIN_BYTES)
}

/// Prefer filling the faster discrete GPU first when `[iGPU, dGPU]` fits the full model,
/// rather than llama.cpp's default free-memory ratio (which underuses an 8 GB dGPU next to a 32 GB iGPU).
fn dual_gpu_tensor_split(
    offloadable_bytes: u64,
    dgpu_free: u64,
    draft_bytes: u64,
) -> Option<[f32; 2]> {
    if offloadable_bytes == 0 {
        return None;
    }
    let dgpu_budget = dgpu_free
        .saturating_sub(draft_bytes)
        .saturating_sub(DUAL_GPU_DGPU_HEADROOM);
    if dgpu_budget < MIN_DUAL_GPU_DGPU_BYTES {
        return None;
    }
    let dgpu_share = (dgpu_budget as f32 / offloadable_bytes as f32).clamp(0.1, 0.9);
    Some([1.0 - dgpu_share, dgpu_share])
}

struct FitOutcome {
    params: Pin<Box<LlamaModelParams>>,
    gpu_layers: u32,
    cpu_overrides: Vec<String>,
}

fn run_fit(
    params: LlamaModelParams,
    path: &std::ffi::CStr,
    mut margins: Vec<usize>,
    has_projection_model: bool,
    n_layers: Option<u32>,
) -> Option<FitOutcome> {
    // Mirror the context a default Chat creates (see `InferenceEngine::new`). Chats keep only
    // the sliding window of SWA layers; llama.cpp ignores this for models without them.
    let mut cparams = llama_cpp_2::context::params::LlamaContextParams::default()
        .with_swa_full(false)
        .with_n_ctx(std::num::NonZero::new(FIT_N_CTX))
        .with_n_batch(FIT_N_CTX)
        .with_n_ubatch(n_ubatch(has_projection_model));
    let mut params = Box::pin(params);
    {
        // The fit swaps llama.cpp's global logger and fills static tables, so run one at a time.
        static FIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _fit_guard = FIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // FIXME(jonathan): pass the draft model and MTP context as the fit's extra model once llama-cpp-rs can.
        // `ggml_log_level` is u32 on most targets but i32 on MSVC, so let the literal infer it.
        if let Err(e) = params.as_mut().fit_params(
            path,
            &mut cparams,
            &mut margins,
            FIT_N_CTX,
            4, // GGML_LOG_LEVEL_ERROR
        ) {
            warn!(error = %e, "Could not fit GPU offload with llama.cpp's dry run");
            return None;
        }
    }
    // A model that fits as is keeps the default of -1, meaning all layers.
    let gpu_layers = u32::try_from(params.n_gpu_layers()).unwrap_or(u32::MAX);
    let gpu_layers = n_layers.map_or(gpu_layers, |n_layers| gpu_layers.min(n_layers));
    let cpu_overrides = params.tensor_buft_override_patterns();
    Some(FitOutcome {
        params,
        gpu_layers,
        cpu_overrides,
    })
}

fn is_better_fit(candidate: &FitOutcome, baseline: &FitOutcome) -> bool {
    (candidate.gpu_layers > baseline.gpu_layers)
        || (candidate.gpu_layers == baseline.gpu_layers
            && candidate.cpu_overrides.len() < baseline.cpu_overrides.len())
}

/// Fit GPU offload with llama.cpp's dry run, which counts the context and moves MoE experts to RAM
/// before whole layers. When a discrete GPU overflows and a capable integrated UMA GPU is present,
/// retries across `[iGPU, dGPU]` (or `iGPU` alone if the dGPU is busy).
///
/// Returns `(params, gpu_layers, draft_device)` or `None` if fitting failed.
pub(crate) fn fit_gpu_offload(
    mtp_bundled: bool,
    model_path: &Path,
    mmproj_path: Option<&Path>,
    draft_path: Option<&Path>,
) -> Option<(Pin<Box<LlamaModelParams>>, u32, Option<usize>)> {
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
    let mmproj_bytes = mmproj_path.map_or(0, |path| file_size("mmproj", path));
    let draft_bytes = draft_path.map_or(0, |path| file_size("MTP draft", path));
    let model_info = read_gguf_model_info(model_path);
    let n_layers = model_info.as_ref().map(|info| info.n_layers);

    // The projection and draft models load after this one: the mmproj onto the first GPU,
    // a separate draft model split across all of them.
    let max_devices = llama_cpp_2::max_devices();
    let mut default_margins = vec![FIT_MARGIN_BYTES + draft_bytes; max_devices];
    default_margins[0] += mmproj_bytes;

    let mut chosen = run_fit(
        LlamaModelParams::default().with_load_mtp(mtp_bundled),
        &path,
        default_margins,
        mmproj_path.is_some(),
        n_layers,
    )?;
    let mut draft_device: Option<usize> = None;

    let overflowed =
        n_layers.is_some_and(|n| chosen.gpu_layers < n) || !chosen.cpu_overrides.is_empty();
    if overflowed {
        let host_usable = host_memory::available().ok().map(|h| {
            SystemMemory {
                ram: Memory {
                    free: h.available_bytes,
                    total: h.total_bytes,
                },
                vram: None,
            }
            .usable()
        });
        let (dgpu, igpu) = select_uma_candidates(backend_devices(), host_usable);
        if let Some(fallback) =
            choose_uma_fallback(dgpu.as_ref(), igpu.as_ref(), draft_bytes as u64)
        {
            let igpu_idx = match &fallback {
                UmaFallback::Dual { igpu, .. } | UmaFallback::IgpuOnly { igpu } => igpu.index,
            };
            if igpu_beats_cpu(igpu_idx) {
                let (devices, main_gpu, mut uma_margins, candidate_draft_dev) = match &fallback {
                    UmaFallback::Dual { igpu, dgpu } => {
                        let mut m = vec![FIT_MARGIN_BYTES; max_devices];
                        m[0] = igpu_fit_margin(igpu) + mmproj_bytes;
                        if max_devices > 1 {
                            m[1] = FIT_MARGIN_BYTES + draft_bytes;
                        }
                        (vec![igpu.index, dgpu.index], 1, m, dgpu.index)
                    }
                    UmaFallback::IgpuOnly { igpu } => {
                        let mut m = vec![FIT_MARGIN_BYTES; max_devices];
                        m[0] = igpu_fit_margin(igpu) + mmproj_bytes + draft_bytes;
                        (vec![igpu.index], 0, m, igpu.index)
                    }
                };
                if let Ok(uma_params) = LlamaModelParams::default()
                    .with_load_mtp(mtp_bundled)
                    .with_devices(&devices)
                {
                    let uma_params = uma_params.with_main_gpu(main_gpu);
                    if let Some(mut uma_fit) = run_fit(
                        uma_params,
                        &path,
                        std::mem::take(&mut uma_margins),
                        mmproj_path.is_some(),
                        n_layers,
                    ) {
                        if is_better_fit(&uma_fit, &chosen) {
                            // If Dual-GPU fits the whole model without CPU overrides, pack the
                            // faster dGPU first (upper layers + output head) instead of llama.cpp's
                            // free-memory ratio.
                            let fits_fully = uma_fit.cpu_overrides.is_empty()
                                && n_layers.is_none_or(|n| uma_fit.gpu_layers >= n);
                            if let (true, UmaFallback::Dual { igpu, dgpu }, Some(info)) =
                                (fits_fully, &fallback, &model_info)
                            {
                                if let Some(split) = dual_gpu_tensor_split(
                                    info.offloadable_bytes(),
                                    dgpu.usable_free,
                                    draft_bytes as u64,
                                ) {
                                    if let Ok(rebalanced) = LlamaModelParams::default()
                                        .with_load_mtp(mtp_bundled)
                                        .with_n_gpu_layers(u32::MAX)
                                        .with_devices(&[igpu.index, dgpu.index])
                                        .and_then(|p| p.with_tensor_split(&split))
                                    {
                                        info!(
                                            igpu_share = (split[0] * 100.0).round() as u32,
                                            dgpu_share = (split[1] * 100.0).round() as u32,
                                            "Splitting full model across integrated UMA GPU and discrete GPU"
                                        );
                                        uma_fit.params =
                                            Box::pin(rebalanced.with_main_gpu(main_gpu));
                                    }
                                }
                            }
                            chosen = uma_fit;
                            draft_device = Some(candidate_draft_dev);
                        }
                    }
                }
            }
        }
    }

    info!(
        gpu_layers = chosen.gpu_layers,
        n_layers,
        cpu_overrides = chosen.cpu_overrides.len(),
        n_ctx = FIT_N_CTX,
        ?draft_device,
        "Fitted GPU offload with llama.cpp's dry run"
    );
    debug!(cpu_overrides = ?chosen.cpu_overrides, "Tensors the fit keeps in RAM");
    if let Some(n_layers) = n_layers {
        if chosen.gpu_layers < (n_layers as f64 * 0.1).ceil() as u32 {
            warn!(
                gpu_layers = chosen.gpu_layers,
                n_layers,
                "Too few layers fit in GPU VRAM. This can be slower than running on CPU only."
            );
        } else if chosen.gpu_layers < n_layers || !chosen.cpu_overrides.is_empty() {
            warn!(
                gpu_layers = chosen.gpu_layers,
                n_layers,
                cpu_overrides = chosen.cpu_overrides.len(),
                "Model does not fully fit in GPU VRAM. Offloading some of it to GPU; \
                 the rest will run on CPU."
            );
        }
    }
    Some((chosen.params, chosen.gpu_layers, draft_device))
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

/// Check the KV cache of `n_ctx` tokens fits in memory, and return `n_ubatch`.
pub(crate) fn plan_context(
    n_ctx: u32,
    has_projection_model: bool,
    arch: ModelArchitecture,
) -> Result<u32, MemoryError> {
    let n_ubatch = n_ctx.min(n_ubatch(has_projection_model));

    if has_projection_model && n_ctx < 2048 {
        warn!(
            n_ctx,
            "Context size is less than 2048, which is the default minimum for ingesting images. \
             This can cause issues."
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

    fn cand(
        index: usize,
        raw_free: u64,
        usable_free: u64,
        is_discrete: bool,
        backend: &str,
    ) -> GpuCandidate {
        GpuCandidate {
            index,
            raw_free,
            usable_free,
            is_discrete,
            backend: backend.to_string(),
        }
    }

    #[test]
    fn chooses_dual_gpu_when_same_backend_and_dgpu_has_room() {
        let igpu = cand(0, 32 * GIB, 32 * GIB, false, "Vulkan");
        let dgpu = cand(1, 8 * GIB, 8 * GIB, true, "Vulkan");
        assert_eq!(
            choose_uma_fallback(Some(&dgpu), Some(&igpu), 0),
            Some(UmaFallback::Dual { igpu, dgpu })
        );
    }

    #[test]
    fn falls_back_to_igpu_only_when_dgpu_is_busy() {
        let igpu = cand(0, 30 * GIB, 30 * GIB, false, "Vulkan");
        let busy_dgpu = cand(1, 1400 * 1024 * 1024, 1400 * 1024 * 1024, true, "Vulkan");
        assert_eq!(
            choose_uma_fallback(Some(&busy_dgpu), Some(&igpu), 0),
            Some(UmaFallback::IgpuOnly { igpu })
        );
    }

    #[test]
    fn does_not_dual_split_across_different_backends() {
        let intel_vk = cand(0, 16 * GIB, 16 * GIB, false, "Vulkan");
        let nvidia_cuda = cand(1, 8 * GIB, 8 * GIB, true, "CUDA");
        assert_eq!(
            choose_uma_fallback(Some(&nvidia_cuda), Some(&intel_vk), 0),
            Some(UmaFallback::IgpuOnly { igpu: intel_vk })
        );
    }

    #[test]
    fn caps_igpu_memory_by_actual_free_host_ram_and_computes_margin() {
        let devices = vec![llama_cpp_2::LlamaBackendDevice {
            index: 0,
            name: "Vulkan0".to_string(),
            description: "Radeon 780M".to_string(),
            backend: "Vulkan".to_string(),
            memory_total: (8 * GIB) as usize,
            memory_free: (8 * GIB) as usize,
            device_type: llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu,
        }];
        let (_, igpu) = select_uma_candidates(devices, Some(4 * GIB));
        let igpu = igpu.unwrap();
        assert_eq!(igpu.usable_free, 4 * GIB);
        assert_eq!(igpu_fit_margin(&igpu), (4 * GIB) as usize);
    }

    #[test]
    fn dual_gpu_tensor_split_packs_dgpu_first_and_leaves_room_for_draft() {
        let mib = 1024 * 1024;
        // Qwen4-35B-A3B offloadable (~20.4 GiB) on 8 GiB RX 7700S:
        let split = dual_gpu_tensor_split(20_902 * mib, 8_149 * mib, 0).unwrap();
        assert!((split[1] - 0.34).abs() < 0.03);
        assert!((split[0] + split[1] - 1.0).abs() < 1e-5);

        let split_mtp = dual_gpu_tensor_split(20_902 * mib, 8_149 * mib, GIB).unwrap();
        assert!((split_mtp[1] - 0.29).abs() < 0.03);
    }

    #[test]
    #[ignore = "runs live ggml matmul micro-benchmark on host hardware"]
    fn live_igpu_vs_cpu_microbench() {
        let _ = &*crate::llm::LLAMA_BACKEND;
        let igpu = usable_gpus(backend_devices())
            .find(|d| {
                matches!(
                    d.device_type,
                    llama_cpp_2::LlamaBackendDeviceType::IntegratedGpu
                )
            })
            .expect("host has an integrated GPU");
        assert!(igpu_beats_cpu(igpu.index));
    }
}
