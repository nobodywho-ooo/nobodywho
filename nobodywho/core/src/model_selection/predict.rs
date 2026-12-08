//! Memory and decode speed of one candidate on one device (the E2 model; a port of
//! model-hardware-fit's tools/selector.py).
//!
//! Decode time per token = bytes read / (eta * bandwidth) + a fixed cost, one term per memory
//! pool when the model is split between VRAM and RAM.

use super::device::{Accelerator, Device};
use super::table::{self, Candidate, MemoryRow};
use std::fmt;

const GIB: f64 = (1u64 << 30) as f64;

/// How much memory the model may use, per pool.
#[derive(Clone, Debug)]
pub struct Budget {
    /// RAM the model may use. On unified memory (Macs, integrated GPUs, phones) this is the
    /// only pool, already capped by Metal's working-set limit.
    pub ram_gib: f64,
    /// A discrete GPU's VRAM the model may use.
    pub vram_gib: Option<f64>,
    /// How the numbers came about, for the selection's reason.
    pub explanation: String,
}

/// Where the model's weights go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    /// All on the CPU, in RAM.
    Cpu,
    /// All on the GPU: its VRAM, or the shared RAM.
    Gpu,
    /// Everything on the discrete GPU except the experts of this share of the layers.
    ExpertsInRam { share: f64 },
    /// This share of the layers on the discrete GPU, the rest on the CPU.
    LayerSplit { gpu_share: f64 },
}

impl fmt::Display for Placement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Placement::Cpu => write!(f, "on the CPU"),
            Placement::Gpu => write!(f, "all on the GPU"),
            Placement::ExpertsInRam { share } => write!(
                f,
                "on the GPU, with the experts of {:.0}% of the layers in RAM",
                share * 100.0
            ),
            Placement::LayerSplit { gpu_share } => {
                write!(f, "{:.0}% of the layers on the GPU", gpu_share * 100.0)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Prediction {
    /// Fits the budget at the minimum context. If not, `why_not` says why.
    pub fits: bool,
    pub why_not: Option<String>,
    /// GiB at the minimum context, all pools together.
    pub memory_gib: f64,
    pub tok_s: f64,
    /// `tok_s` divided by the backend's error margin: what the speed check uses.
    pub conservative_tok_s: f64,
    pub placement: Placement,
    /// The largest context the budget holds, up to the model's trained length.
    pub max_ctx: u32,
}

impl Prediction {
    fn no_fit(memory_gib: f64, why: String) -> Self {
        Prediction {
            fits: false,
            why_not: Some(why),
            memory_gib,
            tok_s: 0.0,
            conservative_tok_s: 0.0,
            placement: Placement::Cpu,
            max_ctx: 0,
        }
    }
}

fn need(c: &Candidate, row: &MemoryRow, n_ctx: u32) -> f64 {
    row.fixed_gib + row.per_1k_ctx_gib * n_ctx as f64 / 1024.0 + c.checkpoint_gib
}

/// The largest context that fits `budget_gib`, rounded down to 256 tokens.
fn max_ctx(c: &Candidate, row: &MemoryRow, budget_gib: f64) -> u32 {
    let spare = budget_gib - row.fixed_gib - c.checkpoint_gib;
    let ctx = if row.per_1k_ctx_gib > 0.0 {
        (spare / row.per_1k_ctx_gib * 1024.0).max(0.0)
    } else {
        f64::INFINITY
    };
    (ctx.min(c.context_max as f64) as u32) / 256 * 256
}

pub(crate) fn predict(c: &Candidate, dev: &Device, budget: &Budget, min_ctx: u32) -> Prediction {
    let t = table::devices();
    // Effective GB read per token: slower formats count as more bytes.
    let read = c.read_gb / c.speed_factor;
    let seconds = |gb: f64, eta: f64, gbs: f64| gb / (eta * gbs);
    match dev.accelerator {
        Accelerator::Cpu => {
            let m = need(c, &c.cpu, min_ctx);
            if c.is_moe() {
                return Prediction::no_fit(
                    m,
                    "MoE models aren't considered on CPU-only machines".into(),
                );
            }
            if m > budget.ram_gib {
                return Prediction::no_fit(
                    m,
                    format!("needs {m:.1} GiB, budget {:.1}", budget.ram_gib),
                );
            }
            let s = t.backend.cpu;
            let tok_s = 1.0 / (seconds(read, s.eta, dev.ram_gbs) + s.fixed_ms / 1e3);
            Prediction {
                fits: true,
                why_not: None,
                memory_gib: m,
                tok_s,
                conservative_tok_s: tok_s / s.margin,
                placement: Placement::Cpu,
                max_ctx: max_ctx(c, &c.cpu, budget.ram_gib),
            }
        }
        Accelerator::Metal | Accelerator::IntegratedGpu => {
            let s = if dev.accelerator == Accelerator::Metal {
                t.backend.metal
            } else {
                t.backend.integrated_gpu
            };
            let m = need(c, &c.gpu, min_ctx);
            if m > budget.ram_gib {
                return Prediction::no_fit(
                    m,
                    format!("needs {m:.1} GiB, budget {:.1}", budget.ram_gib),
                );
            }
            let tok_s = 1.0 / (seconds(read, s.eta, dev.gpu_gbs) + s.fixed_ms / 1e3);
            Prediction {
                fits: true,
                why_not: None,
                memory_gib: m,
                tok_s,
                conservative_tok_s: tok_s / s.margin,
                placement: Placement::Gpu,
                max_ctx: max_ctx(c, &c.gpu, budget.ram_gib),
            }
        }
        Accelerator::DiscreteGpu => {
            let s = t.backend.discrete_gpu;
            let cpu = t.backend.cpu;
            let vram = budget.vram_gib.unwrap_or(0.0);
            let m = need(c, &c.gpu, min_ctx);
            if m <= vram {
                let tok_s = 1.0 / (seconds(read, s.eta, dev.gpu_gbs) + s.fixed_ms / 1e3);
                return Prediction {
                    fits: true,
                    why_not: None,
                    memory_gib: m,
                    tok_s,
                    conservative_tok_s: tok_s / s.margin,
                    placement: Placement::Gpu,
                    max_ctx: max_ctx(c, &c.gpu, vram),
                };
            }
            // What doesn't fit in VRAM goes to RAM.
            let overflow = m - vram;
            if overflow > budget.ram_gib {
                return Prediction::no_fit(
                    m,
                    format!(
                        "needs {m:.1} GiB, budget {vram:.1} GiB VRAM + {:.1} GiB RAM",
                        budget.ram_gib
                    ),
                );
            }
            let eta_ram = if c.is_moe() {
                cpu.eta_experts.unwrap_or(cpu.eta)
            } else {
                cpu.eta
            };
            let (secs, placement) = if c.is_moe() && overflow <= c.experts_gib {
                // Expert offload: only the active experts of the layers in RAM are read there.
                let share = overflow / c.experts_gib;
                let ram_gb = c.active_experts_gb * share;
                let secs = seconds(read - ram_gb, s.eta, dev.gpu_gbs)
                    + seconds(ram_gb, eta_ram, dev.ram_gbs)
                    + s.fixed_ms / 1e3
                    + t.split.expert_layer_ms / 1e3 * (share * c.layers as f64).ceil();
                (secs, Placement::ExpertsInRam { share })
            } else {
                let weights_gib = c.download_gb * 1e9 / GIB;
                let f = (1.0 - overflow / weights_gib).max(0.0);
                let secs = f * seconds(read, s.eta, dev.gpu_gbs)
                    + (1.0 - f) * seconds(read, eta_ram, dev.ram_gbs)
                    + s.fixed_ms / 1e3;
                (secs, Placement::LayerSplit { gpu_share: f })
            };
            let tok_s = 1.0 / secs;
            Prediction {
                fits: true,
                why_not: None,
                memory_gib: m,
                tok_s,
                conservative_tok_s: tok_s / s.margin.max(t.split.margin),
                placement,
                // A larger context on a split model isn't modelled yet.
                max_ctx: min_ctx,
            }
        }
    }
}
