//! Each candidate's memory and decode speed on a device. Decoding is bandwidth-bound: tok/s =
//! efficiency * bandwidth / GB read per token, per memory pool, at a short context.

use super::device::{Accelerator, Device};
use serde::Deserialize;
use std::sync::OnceLock;

/// The share of the bandwidth decoding reaches: about the lowest quarter of public llama.cpp
/// results on GPUs (Metal, CUDA, Vulkan alike).
const GPU_EFFICIENCY: f64 = 0.6;
/// On the CPU alone: 0.65-0.86 measured on a Ryzen AI 7 350 (AVX2 build, against its
/// SMBIOS-read 44.8 GB/s, balanced power profile), median ~0.7. One CPU, so less sure than the GPU's.
const CPU_EFFICIENCY: f64 = 0.7;
/// The RAM part of a model split between a discrete GPU and RAM: the CPU computes the experts
/// there while the GPU waits. 0.5 matches the split rows measured (Qwen3.6 35B-A3B: 39 predicted,
/// 34-42 measured).
const SPLIT_RAM_EFFICIENCY: f64 = 0.5;

/// On a discrete GPU, for a model that spills to RAM already: the share of the speed at the
/// minimum context a larger one may cost. The offload is fitted for the context, whose KV cache
/// takes VRAM, so more weights go to RAM.
const MAX_CTX_SLOWDOWN: f64 = 0.1;

/// Memory in GiB at `n_ctx` tokens: `fixed_gib + per_1k_ctx_gib * n_ctx / 1024`.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct Memory {
    fixed_gib: f64,
    per_1k_ctx_gib: f64,
}

impl Memory {
    fn at(self, n_ctx: u32) -> f64 {
        self.fixed_gib + self.per_1k_ctx_gib * n_ctx as f64 / 1024.0
    }

    /// The largest context that fits `gib`, rounded down to 256 tokens.
    fn max_ctx(self, gib: f64, context_max: u32) -> u32 {
        let ctx = (gib - self.fixed_gib) / self.per_1k_ctx_gib * 1024.0;
        (ctx.clamp(0.0, context_max as f64) as u32) / 256 * 256
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Candidate {
    pub name: String,
    pub url: String,
    /// 0 for the unscored fallbacks.
    #[serde(default)]
    pub quality: f64,
    context_max: u32,
    /// GB read per decoded token.
    decode_gb: f64,
    /// MoE only: all the experts, which go to RAM first when VRAM is short.
    #[serde(default)]
    experts_gib: f64,
    /// MoE only: the experts' part of `decode_gb`.
    #[serde(default)]
    expert_decode_gb: f64,
    gpu: Memory,
    cpu: Memory,
}

#[derive(Deserialize)]
struct File {
    candidate: Vec<Candidate>,
}

/// Scored candidates, smartest first.
pub(crate) fn candidates() -> &'static [Candidate] {
    static TABLE: OnceLock<Vec<Candidate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let file: File = toml::from_str(include_str!("candidates.toml"))
            .expect("candidates.toml is valid (checked by a test)");
        let mut table = file.candidate;
        table.sort_by(|a, b| b.quality.total_cmp(&a.quality));
        table
    })
}

/// Models smaller than any candidate, unscored, for `"auto"` when no candidate meets the
/// constraints; the smallest is Qwen3-0.6B.
pub(crate) fn fallbacks() -> &'static [Candidate] {
    static TABLE: OnceLock<Vec<Candidate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let file: File = toml::from_str(include_str!("fallbacks.toml"))
            .expect("fallbacks.toml is valid (checked by a test)");
        file.candidate
    })
}

/// The memory a model may use, per pool.
#[derive(Clone, Debug)]
pub(crate) struct Budget {
    pub ram_gib: f64,
    /// Discrete GPU only.
    pub vram_gib: f64,
    /// RAM free now, which also limits the context: it is allocated now.
    pub ram_free_gib: f64,
    /// The largest context to plan for (the app's `max_ctx`); the trained length caps it too.
    pub max_ctx: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Prediction {
    /// GiB at the minimum context, all pools together.
    pub memory_gib: f64,
    /// Of that, what spills from VRAM to RAM.
    pub spill_gib: f64,
    pub tok_s: f64,
    /// The largest context the budget holds, up to the model's trained length. On a discrete GPU,
    /// what VRAM holds, or for a model that spills, within `MAX_CTX_SLOWDOWN` of `tok_s`.
    pub max_ctx: u32,
    /// Speed with the offload fitted for `max_ctx`.
    pub max_ctx_tok_s: f64,
    /// A bandwidth this prediction reads from is a default.
    pub guessed: bool,
}

impl Candidate {
    /// GiB at `n_ctx` on `device`, all pools together.
    pub fn memory_gib(&self, device: &Device, n_ctx: u32) -> f64 {
        if device.accelerator == Accelerator::Cpu {
            self.cpu.at(n_ctx)
        } else {
            self.gpu.at(n_ctx)
        }
    }

    /// Memory and speed at `min_ctx`, or why the model doesn't fit. On a discrete GPU, the
    /// context of a model that spills grows while the speed stays at least `min_tok_s`.
    pub fn predict(
        &self,
        device: &Device,
        budget: &Budget,
        min_ctx: u32,
        min_tok_s: f64,
    ) -> Result<Prediction, String> {
        let row = if device.accelerator == Accelerator::Cpu {
            self.cpu
        } else {
            self.gpu
        };
        if min_ctx > self.context_max {
            return Err(format!("trained for {} tokens", self.context_max));
        }
        let need = row.at(min_ctx);
        let ceiling = self.context_max.min(budget.max_ctx);
        if device.accelerator != Accelerator::DiscreteGpu {
            if need > budget.ram_gib {
                return Err(format!("needs {need:.1} GiB"));
            }
            let bw = device.gpu_bandwidth;
            let efficiency = if device.accelerator == Accelerator::Cpu {
                CPU_EFFICIENCY
            } else {
                GPU_EFFICIENCY
            };
            let tok_s = efficiency * bw.gbs / self.decode_gb;
            return Ok(Prediction {
                memory_gib: need,
                spill_gib: 0.0,
                tok_s,
                max_ctx: row.max_ctx(budget.ram_gib.min(budget.ram_free_gib), ceiling),
                max_ctx_tok_s: tok_s,
                guessed: bw.guessed,
            });
        }
        let (spill, tok_s) = self.split(device, budget, min_ctx);
        if spill > budget.ram_gib {
            return Err(format!("needs {need:.1} GiB"));
        }
        let max_ctx = if spill == 0.0 {
            // Spilling for more context would move whole layers off a GPU that is now ~10x
            // faster than the RAM: keep what VRAM holds.
            self.gpu.max_ctx(budget.vram_gib, ceiling)
        } else {
            // The spill is in RAM now, so it is limited by what's free, like a shared GPU's
            // context.
            let ram = budget.ram_gib.min(budget.ram_free_gib);
            let slowest = (tok_s * (1.0 - MAX_CTX_SLOWDOWN)).max(min_tok_s);
            self.largest_ctx(min_ctx, ceiling, |ctx| {
                let (spill, tok_s) = self.split(device, budget, ctx);
                spill <= ram && tok_s >= slowest
            })
        };
        Ok(Prediction {
            memory_gib: need,
            spill_gib: spill,
            tok_s,
            max_ctx,
            max_ctx_tok_s: self.split(device, budget, max_ctx).1,
            guessed: device.gpu_bandwidth.guessed || (spill > 0.0 && device.ram_bandwidth.guessed),
        })
    }

    /// On a discrete GPU, with the offload fitted for `n_ctx`: GiB spilled to RAM, and tok/s.
    fn split(&self, device: &Device, budget: &Budget, n_ctx: u32) -> (f64, f64) {
        let need = self.gpu.at(n_ctx);
        let spill = (need - budget.vram_gib).max(0.0);
        let ram_gb = self.ram_decode_gb(spill, need);
        let (gpu, ram) = (device.gpu_bandwidth, device.ram_bandwidth);
        let seconds = (self.decode_gb - ram_gb) / (GPU_EFFICIENCY * gpu.gbs)
            + ram_gb / (SPLIT_RAM_EFFICIENCY * ram.gbs);
        (spill, 1.0 / seconds)
    }

    /// The largest context from `min_ctx` up to `ceiling`, in 256-token steps, that is `ok`;
    /// `min_ctx` if none is. `ok` must hold up to some context and not past it.
    fn largest_ctx(&self, min_ctx: u32, ceiling: u32, ok: impl Fn(u32) -> bool) -> u32 {
        let ctx = |step: u32| min_ctx + step * 256;
        let (mut lo, mut hi) = (0, ceiling.saturating_sub(min_ctx) / 256);
        if !ok(ctx(lo)) {
            return min_ctx;
        }
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if ok(ctx(mid)) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        ctx(lo)
    }

    /// GB read per token from the `spill` GiB in RAM: experts first, then whole layers.
    fn ram_decode_gb(&self, spill: f64, need: f64) -> f64 {
        let experts = spill.min(self.experts_gib);
        let from_experts = if experts > 0.0 {
            self.expert_decode_gb * experts / self.experts_gib
        } else {
            0.0
        };
        let dense_gb = self.decode_gb - self.expert_decode_gb;
        from_experts + dense_gb * (spill - experts) / (need - self.experts_gib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_parses() {
        let table = candidates();
        assert!(table.len() >= 10);
        // ram_decode_gb divides by what isn't experts.
        assert!(table.iter().all(|c| c.gpu.fixed_gib > c.experts_gib));
        assert!(
            table
                .iter()
                .all(|c| (c.experts_gib > 0.0) == (c.expert_decode_gb > 0.0))
        );
        assert!(table.iter().all(|c| c.quality > 0.0));
    }

    #[test]
    fn fallbacks_are_smaller_than_any_candidate() {
        let smallest = |t: &[Candidate]| {
            t.iter()
                .map(|c| c.gpu.at(4096).min(c.cpu.at(4096)))
                .fold(f64::INFINITY, f64::min)
        };
        let largest_fallback = fallbacks()
            .iter()
            .map(|c| c.gpu.at(4096).max(c.cpu.at(4096)))
            .fold(0.0, f64::max);
        assert!(largest_fallback < smallest(candidates()));
        assert!(
            fallbacks()
                .iter()
                .any(|c| c.name == "Qwen_Qwen3-0.6B-Q4_K_M")
        );
        assert!(fallbacks().iter().all(|c| c.quality == 0.0));
    }
}
