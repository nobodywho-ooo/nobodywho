//! The candidate table, and each candidate's memory and decode speed on a device.
//!
//! Decoding reads the weights once per token, so it is limited by memory bandwidth:
//! tok/s = efficiency * bandwidth / GB read per token, with one term per memory pool when a
//! model spills from VRAM to RAM. The KV cache's reads aren't counted: the speed is for a short
//! context, and slows as it fills.

/// The share of the bandwidth decoding reaches: about the lowest quarter of public llama.cpp
/// results on GPUs (Metal, CUDA, Vulkan alike), and below most CPUs not on a power-saving profile.
const GPU_EFFICIENCY: f64 = 0.6;
const CPU_EFFICIENCY: f64 = 0.5;

use super::device::{Accelerator, Device};
use serde::Deserialize;
use std::sync::OnceLock;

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

/// Scored candidates, smartest first.
pub(crate) fn candidates() -> &'static [Candidate] {
    #[derive(Deserialize)]
    struct File {
        candidate: Vec<Candidate>,
    }
    static TABLE: OnceLock<Vec<Candidate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let file: File = toml::from_str(include_str!("candidates.toml"))
            .expect("candidates.toml is valid (checked by a test)");
        let mut table = file.candidate;
        table.sort_by(|a, b| b.quality.total_cmp(&a.quality));
        table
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
}

#[derive(Clone, Debug)]
pub(crate) struct Prediction {
    /// GiB at the minimum context, all pools together.
    pub memory_gib: f64,
    /// Of that, what spills from VRAM to RAM.
    pub spill_gib: f64,
    pub tok_s: f64,
    /// The largest context the budget holds, up to the model's trained length.
    pub max_ctx: u32,
    /// A bandwidth this prediction reads from is a default.
    pub guessed: bool,
}

impl Candidate {
    /// Memory and speed at `min_ctx`, or why the model doesn't fit.
    pub fn predict(
        &self,
        device: &Device,
        budget: &Budget,
        min_ctx: u32,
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
            return Ok(Prediction {
                memory_gib: need,
                spill_gib: 0.0,
                tok_s: efficiency * bw.gbs / self.decode_gb,
                max_ctx: row.max_ctx(budget.ram_gib.min(budget.ram_free_gib), self.context_max),
                guessed: bw.guessed,
            });
        }
        let spill = (need - budget.vram_gib).max(0.0);
        if spill > budget.ram_gib {
            return Err(format!("needs {need:.1} GiB"));
        }
        let ram_gb = self.ram_decode_gb(spill, need);
        let (gpu, ram) = (device.gpu_bandwidth, device.ram_bandwidth);
        let seconds = (self.decode_gb - ram_gb) / (GPU_EFFICIENCY * gpu.gbs)
            + ram_gb / (CPU_EFFICIENCY * ram.gbs);
        Ok(Prediction {
            memory_gib: need,
            spill_gib: spill,
            tok_s: 1.0 / seconds,
            // The offload is fitted for the minimum context; a larger one isn't modelled.
            max_ctx: if spill > 0.0 {
                min_ctx
            } else {
                row.max_ctx(budget.vram_gib, self.context_max)
            },
            guessed: gpu.guessed || (spill > 0.0 && ram.guessed),
        })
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
    }
}
