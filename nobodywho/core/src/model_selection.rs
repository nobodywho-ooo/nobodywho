//! Automatic model selection: among the candidates that fit this device's memory at `min_ctx`
//! and are predicted to decode at least `min_decode_tok_s`, the fastest of the smartest
//! (quality within noise of the best).
//!
//! Memory comes from llama.cpp dry runs and speed from the device's memory bandwidth (see
//! `candidates`). The memory budget is a share of the device's total RAM, not what happens
//! to be free, so on a desktop the pick doesn't change with what else is open. On a discrete
//! GPU it adds the VRAM that is free now. The context grows into what's left of the pool the
//! model is in (RAM up to what's free now, or VRAM); a model that spills keeps `min_ctx`.

mod candidates;
mod device;

pub use device::{Accelerator, Bandwidth, Device};

use crate::errors::MemoryDetectionError;
use candidates::{Budget, Candidate, Prediction, candidates};
use tracing::{info, warn};

const GIB_F: f64 = (1u64 << 30) as f64;

/// What the app needs. All memory limits apply to RAM; the strictest wins.
#[derive(Clone, Debug)]
pub struct Constraints {
    /// The smallest context the app can work with. Memory left in the budget grows it.
    pub min_ctx: u32,
    /// Decode speed the model must reach, in tokens per second.
    pub min_decode_tok_s: f64,
    /// The most RAM the model may use, as a share of the total.
    pub max_fraction: f64,
    /// The most RAM the model may use.
    pub max_bytes: Option<u64>,
    /// RAM to leave for the OS and other apps.
    pub reserve_bytes: Option<u64>,
}

impl Default for Constraints {
    fn default() -> Self {
        Constraints {
            min_ctx: crate::memory::FIT_N_CTX,
            min_decode_tok_s: 20.0,
            // Metal's own limit on the 24 GB Mac mini is 17.8 GiB, about the same.
            max_fraction: 0.75,
            max_bytes: None,
            reserve_bytes: None,
        }
    }
}

/// The selected model, with what decided it.
#[derive(Clone, Debug)]
pub struct Selection {
    pub name: &'static str,
    /// Pass this to `get_model`; it is downloaded on first use.
    pub model_path: &'static str,
    /// Our quality score, 0-100 (see candidates.toml).
    pub quality: f64,
    /// The context to create chats with: what the budget holds, up to the trained length.
    pub n_ctx: u32,
    pub predicted_decode_tok_s: f64,
    /// Memory at `min_ctx`, in GiB.
    pub memory_gib: f64,
    /// Where the model runs, e.g. "on the GPU, 5.6 GiB of it in RAM".
    pub placement: String,
    /// The prediction uses a default bandwidth, because a chip isn't in our table.
    pub speed_guessed: bool,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SelectionError {
    #[error(transparent)]
    MemoryDetection(#[from] MemoryDetectionError),
    #[error("invalid constraint: {0}")]
    InvalidConstraint(String),
    #[error("no model meets the constraints: {0}")]
    Infeasible(String),
}

/// The memory the model may use, and how it came about.
fn budget(constraints: &Constraints, device: &Device) -> Result<(Budget, String), SelectionError> {
    let c = constraints;
    if c.min_ctx == 0 {
        return Err(SelectionError::InvalidConstraint(
            "min_ctx must be positive".into(),
        ));
    }
    if !(0.0..).contains(&c.min_decode_tok_s) {
        return Err(SelectionError::InvalidConstraint(format!(
            "min_decode_tok_s must be at least 0, got {}",
            c.min_decode_tok_s
        )));
    }
    if !(c.max_fraction > 0.0 && c.max_fraction <= 1.0) {
        return Err(SelectionError::InvalidConstraint(format!(
            "max_fraction must be in (0, 1], got {}",
            c.max_fraction
        )));
    }
    let gib = |b: u64| b as f64 / GIB_F;
    let total = gib(device.ram_total);
    let limits = [
        Some((
            c.max_fraction * total,
            format!("{} of {total:.1} GiB", c.max_fraction),
        )),
        c.reserve_bytes.map(|r| {
            (
                total - gib(r),
                format!("{total:.1} GiB - {:.1} reserved", gib(r)),
            )
        }),
        c.max_bytes.map(|b| (gib(b), "max_bytes".to_string())),
        device
            .ram_cap
            .map(|b| (gib(b), "the device's limit".to_string())),
    ];
    let (ram, why) = limits
        .into_iter()
        .flatten()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .expect("max_fraction always applies");
    let ram = ram.max(0.0);
    let mut explanation = format!("{ram:.1} GiB RAM ({why})");
    let vram = gib(device.vram_free);
    if device.accelerator == Accelerator::DiscreteGpu {
        explanation = format!("{vram:.1} GiB free VRAM + {explanation}");
    }
    Ok((
        Budget {
            ram_gib: ram,
            vram_gib: vram,
            ram_free_gib: gib(device.ram_free),
        },
        explanation,
    ))
}

/// Quality differences below this are noise: about the standard error of our scores.
const QUALITY_TIE: f64 = 2.0;

/// Among the candidates that meet `constraints` on `device`, pick the fastest of those within
/// `QUALITY_TIE` of the smartest.
pub fn select_model(
    constraints: &Constraints,
    device: &Device,
) -> Result<Selection, SelectionError> {
    let (budget, budget_why) = budget(constraints, device)?;
    let min = constraints.min_decode_tok_s;
    let mut rejected = vec![];
    let mut ties: Vec<(&Candidate, Prediction)> = vec![];
    for c in candidates() {
        if ties
            .first()
            .is_some_and(|(best, _)| c.quality < best.quality - QUALITY_TIE)
        {
            break;
        }
        let why = match c.predict(device, &budget, constraints.min_ctx) {
            Ok(p) if p.tok_s >= min => {
                ties.push((c, p));
                continue;
            }
            Ok(p) => format!("{:.1} tok/s", p.tok_s),
            Err(why) => why,
        };
        if ties.is_empty() {
            rejected.push(format!("{} ({why})", c.name));
        }
    }
    // On equal speeds, the smartest.
    let Some((c, p)) = ties
        .iter()
        .rev()
        .max_by(|a, b| a.1.tok_s.total_cmp(&b.1.tok_s))
    else {
        return Err(SelectionError::Infeasible(format!(
            "budget {budget_why}, at least {min} tok/s: {}. Device: {}",
            rejected.join(", "),
            device.summary()
        )));
    };
    let placement = if device.accelerator == Accelerator::Cpu {
        "on the CPU".to_string()
    } else if p.spill_gib > 0.0 {
        format!("on the GPU, {:.1} GiB of it in RAM", p.spill_gib)
    } else {
        "on the GPU".to_string()
    };
    let n_ctx = p.max_ctx.max(constraints.min_ctx);
    let mut reason = format!(
        "{}: the fastest model within {QUALITY_TIE} quality points of the smartest that fits the \
         budget ({budget_why}) at {} tokens and decodes at >= {min} tok/s. Predicted {:.0} tok/s \
         and {:.1} GiB at that context, {placement}. Context: {n_ctx}.",
        c.name, constraints.min_ctx, p.tok_s, p.memory_gib,
    );
    let slower: Vec<_> = ties
        .iter()
        .filter(|(other, _)| other.name != c.name)
        .map(|(other, q)| format!("{} ({:.0} tok/s)", other.name, q.tok_s))
        .collect();
    if !slower.is_empty() {
        reason += &format!(" As smart but slower: {}.", slower.join(", "));
    }
    if !rejected.is_empty() {
        reason += &format!(" Smarter but rejected: {}.", rejected.join(", "));
    }
    reason += &format!(" Device: {}.", device.summary());
    Ok(Selection {
        name: &c.name,
        model_path: &c.url,
        quality: c.quality,
        n_ctx,
        predicted_decode_tok_s: p.tok_s,
        memory_gib: p.memory_gib,
        placement,
        speed_guessed: p.guessed,
        reason,
    })
}

/// Detect this device and pick a model for it.
pub fn select_model_here(
    constraints: &Constraints,
    use_gpu: bool,
) -> Result<Selection, SelectionError> {
    let selection = select_model(constraints, &Device::detect(use_gpu)?)?;
    info!(
        model = %selection.name,
        n_ctx = selection.n_ctx,
        predicted_tok_s = selection.predicted_decode_tok_s,
        reason = %selection.reason,
        "Automatically selected model"
    );
    Ok(selection)
}

/// `"auto"`: the selection with default constraints. If no candidate meets them, the least
/// smart one, which is among the smallest and fastest.
pub(crate) fn resolve_model_path(
    model_path: &str,
    use_gpu: bool,
) -> Result<&str, MemoryDetectionError> {
    if model_path != "auto" {
        return Ok(model_path);
    }
    match select_model_here(&Constraints::default(), use_gpu) {
        Ok(selection) => Ok(selection.model_path),
        Err(SelectionError::MemoryDetection(e)) => Err(e),
        Err(e) => {
            let last = candidates()
                .last()
                .expect("the candidate table isn't empty");
            warn!("{e}; using {}", last.name);
            Ok(&last.url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gib(n: f64) -> u64 {
        (n * GIB_F) as u64
    }

    fn mac(chip: &str, ram: f64) -> Device {
        Device::describe(
            Accelerator::Metal,
            Some(chip.into()),
            chip.into(),
            gib(ram),
            0,
        )
    }

    fn pc(accelerator: Accelerator, gpu: Option<&str>, cpu: &str, ram: f64, vram: f64) -> Device {
        Device::describe(
            accelerator,
            gpu.map(Into::into),
            cpu.into(),
            gib(ram),
            gib(vram),
        )
    }

    const RYZEN: &str = "AMD Ryzen AI 7 350 w/ Radeon 860M";
    const RTX5070: &str = "NVIDIA GeForce RTX 5070 Laptop GPU";

    fn pick(device: &Device, constraints: &Constraints) -> Selection {
        let s = select_model(constraints, device).unwrap();
        eprintln!("{}\n", s.reason);
        s
    }

    #[test]
    fn picks_for_some_devices() {
        let d = Constraints::default();
        let cases = [
            (mac("Apple A18 Pro", 8.0), "Bonsai-4B-Q1_0"),
            (
                mac("Apple M4", 16.0),
                "Qwen_Qwen3.5-4B-Q4_K_M-vendor-sampling",
            ),
            (mac("Apple M4 Pro", 24.0), "Qwen3.6-35B-A3B-UD-IQ3_XXS"),
            // The 27B reaches the floor too, but the as-smart 35B-A3B is five times faster.
            (mac("Apple M3 Ultra", 96.0), "Qwen3.6-35B-A3B-UD-IQ3_XXS"),
            (
                pc(
                    Accelerator::IntegratedGpu,
                    Some("AMD Radeon 860M"),
                    RYZEN,
                    16.0,
                    0.0,
                ),
                "Qwen_Qwen3.5-2B-Q4_K_M-vendor-sampling",
            ),
            (
                pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 7.5),
                "Qwen3.6-35B-A3B-UD-IQ3_XXS",
            ),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .map(|(device, expected)| (device.summary(), pick(device, &d).name, *expected))
            .filter(|(_, got, expected)| got != expected)
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_higher_speed_floor_picks_a_faster_model() {
        let air = mac("Apple M4", 16.0);
        let fast = Constraints {
            min_decode_tok_s: 30.0,
            ..Constraints::default()
        };
        let s = pick(&air, &fast);
        assert!(s.predicted_decode_tok_s >= 30.0);
        assert!(s.quality < pick(&air, &Constraints::default()).quality);
    }

    #[test]
    fn the_strictest_memory_limit_wins() {
        let m = mac("Apple M4 Pro", 24.0);
        let reserve = Constraints {
            reserve_bytes: Some(gib(16.0)),
            ..Constraints::default()
        };
        let both = Constraints {
            max_bytes: Some(gib(4.0)),
            ..reserve.clone()
        };
        assert!(pick(&m, &reserve).memory_gib <= 8.0);
        assert!(pick(&m, &both).memory_gib <= 4.0);
    }

    #[test]
    fn ram_limits_leave_vram_alone() {
        let laptop = pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 7.5);
        let tight = Constraints {
            max_bytes: Some(gib(0.5)),
            ..Constraints::default()
        };
        let s = pick(&laptop, &tight);
        assert!(s.memory_gib > 0.5 && s.memory_gib <= 7.5);
    }

    #[test]
    fn infeasible_lists_the_rejections() {
        let err = select_model(
            &Constraints {
                min_decode_tok_s: 500.0,
                ..Constraints::default()
            },
            &mac("Apple A18 Pro", 8.0),
        )
        .unwrap_err();
        assert!(err.to_string().contains("tok/s)"), "{err}");
    }

    #[test]
    fn unknown_chips_are_flagged_only_when_read() {
        let unknown_cpu = "Some Future CPU 9000";
        let cpu_only = pc(Accelerator::Cpu, None, unknown_cpu, 16.0, 0.0);
        assert!(pick(&cpu_only, &Constraints::default()).speed_guessed);
        let in_vram = pc(
            Accelerator::DiscreteGpu,
            Some("NVIDIA GeForce RTX 4060 Laptop GPU"),
            unknown_cpu,
            16.0,
            8.0,
        );
        let no_spill = Constraints {
            max_bytes: Some(0),
            ..Constraints::default()
        };
        assert!(pick(&in_vram, &Constraints::default()).speed_guessed);
        assert!(!pick(&in_vram, &no_spill).speed_guessed);
    }

    #[test]
    fn the_context_stays_within_the_trained_length_and_free_ram() {
        let mut m = mac("Apple M4 Pro", 24.0);
        let long = Constraints {
            min_ctx: 65536,
            ..Constraints::default()
        };
        assert!(pick(&m, &long).n_ctx <= 262144);
        assert!(
            select_model(
                &Constraints {
                    min_ctx: 1 << 20,
                    ..long
                },
                &m
            )
            .is_err()
        );

        let idle = pick(&m, &Constraints::default());
        m.ram_free = gib(12.0);
        let busy = pick(&m, &Constraints::default());
        assert_eq!(busy.name, idle.name, "the model doesn't depend on free RAM");
        assert!(busy.n_ctx < idle.n_ctx);
    }
}
