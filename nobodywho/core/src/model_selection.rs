//! Automatic model selection: the fastest of the smartest candidates that fit the memory budget
//! at `min_ctx` and are predicted to decode at least `min_decode_tok_s`.

mod candidates;
mod device;

pub use device::{Accelerator, Bandwidth, Device};

use crate::errors::MemoryDetectionError;
use crate::memory::OffloadFit;
use candidates::{Budget, Candidate, Prediction, candidates, fallbacks};
use tracing::{info, warn};

const GIB_F: f64 = (1u64 << 30) as f64;

/// Without an OS or driver limit (on a CPU, or a discrete GPU's host RAM), the model may use
/// this share of the RAM by default.
const DEFAULT_RAM_SHARE: f64 = 0.8;

/// The context `Constraints::default` plans up to: the whole cache is allocated when a chat is
/// created, and contexts much longer than this are slow to fill on the devices we pick for.
pub const DEFAULT_MAX_CTX: u32 = 32768;

/// What the app needs.
#[derive(Clone, Debug)]
pub struct Constraints {
    /// The smallest context the app can work with. Memory left in the budget grows it.
    pub min_ctx: u32,
    /// The largest context to plan for; `None` for the model's trained length. At least
    /// `min_ctx`.
    pub max_ctx: Option<u32>,
    /// Decode speed the model must reach, in tokens per second.
    pub min_decode_tok_s: f64,
    /// RAM to leave for the OS and other apps; the device's own limit (e.g. Metal's working set)
    /// still applies. By default that limit alone, or without one a fifth of the RAM.
    pub reserve_bytes: Option<u64>,
    /// VRAM to leave free on the discrete GPUs, in total, on top of the margin loading keeps.
    pub vram_reserve_bytes: u64,
}

impl Default for Constraints {
    fn default() -> Self {
        Constraints {
            min_ctx: crate::memory::FIT_N_CTX,
            max_ctx: Some(DEFAULT_MAX_CTX),
            min_decode_tok_s: 20.0,
            reserve_bytes: None,
            vram_reserve_bytes: 0,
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
    /// The context to create chats with: what the budget holds, up to `max_ctx` and the trained
    /// length.
    pub n_ctx: u32,
    /// With the offload fitted for `n_ctx`.
    pub predicted_decode_tok_s: f64,
    /// Memory at `min_ctx`, in GiB.
    pub memory_gib: f64,
    /// Where the model runs, e.g. "on the GPU, 5.6 GiB of it in RAM".
    pub placement: String,
    /// The prediction uses a default bandwidth, because a chip isn't in our table.
    pub speed_guessed: bool,
    pub reason: String,
    /// The constraint's VRAM reserve, on a discrete GPU.
    pub vram_reserve_bytes: u64,
}

impl Selection {
    /// What to fit the GPU offload for: pass it to `llm::get_model_fitted`.
    pub fn fit(&self) -> OffloadFit {
        OffloadFit {
            n_ctx: self.n_ctx,
            vram_reserve_bytes: self.vram_reserve_bytes,
        }
    }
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

/// The memory the model may use, and how it came about. RAM counts from the total, not what's
/// free, so the pick doesn't change with what else is open; VRAM is what's free now.
fn budget(constraints: &Constraints, device: &Device) -> Result<(Budget, String), SelectionError> {
    let c = constraints;
    if c.min_ctx == 0 {
        return Err(SelectionError::InvalidConstraint(
            "min_ctx must be positive".into(),
        ));
    }
    if let Some(max_ctx) = c.max_ctx.filter(|&m| m < c.min_ctx) {
        return Err(SelectionError::InvalidConstraint(format!(
            "max_ctx ({max_ctx}) must be at least min_ctx ({})",
            c.min_ctx
        )));
    }
    if !(0.0..).contains(&c.min_decode_tok_s) {
        return Err(SelectionError::InvalidConstraint(format!(
            "min_decode_tok_s must be at least 0, got {}",
            c.min_decode_tok_s
        )));
    }
    let gib = |b: u64| b as f64 / GIB_F;
    let total = gib(device.ram_total);
    let reserve = c
        .reserve_bytes
        .map(|r| {
            (
                total - gib(r),
                format!("{total:.1} GiB - {:.1} reserved", gib(r)),
            )
        })
        .or_else(|| {
            device.ram_cap.is_none().then(|| {
                let share = DEFAULT_RAM_SHARE;
                (share * total, format!("{share} of {total:.1} GiB"))
            })
        });
    // Loading leaves a margin on each GPU (`memory::fit_gpu_offload`), a shared one included.
    let margin = |gpus: u64| gpus.saturating_mul(crate::memory::FIT_MARGIN_BYTES as u64);
    let shared_gpu = matches!(
        device.accelerator,
        Accelerator::Metal | Accelerator::IntegratedGpu
    );
    let cap = device.ram_cap.map(|b| {
        let usable = b.saturating_sub(margin(u64::from(shared_gpu)));
        (gib(usable), "the device's limit".to_string())
    });
    let (ram, why) = [reserve, cap]
        .into_iter()
        .flatten()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .expect("a reserve applies when the device has no limit");
    let ram = ram.max(0.0);
    let mut explanation = format!("{ram:.1} GiB RAM ({why})");
    let vram_kept = margin(device.discrete_gpus).saturating_add(c.vram_reserve_bytes);
    let vram = gib(device.vram_free.saturating_sub(vram_kept));
    if device.accelerator == Accelerator::DiscreteGpu {
        explanation = format!("{vram:.1} GiB free VRAM + {explanation}");
    }
    Ok((
        Budget {
            ram_gib: ram,
            vram_gib: vram,
            ram_free_gib: gib(device.ram_free),
            max_ctx: c.max_ctx.unwrap_or(u32::MAX),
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
        let why = match c.predict(device, &budget, constraints.min_ctx, min) {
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
    let capped = if constraints.max_ctx == Some(n_ctx) {
        " (max_ctx)"
    } else {
        ""
    };
    let mut reason = format!(
        "{}: the fastest model within {QUALITY_TIE} quality points of the smartest that fits the \
         budget ({budget_why}) at {} tokens and decodes at >= {min} tok/s. Predicted {:.0} tok/s \
         and {:.1} GiB at that context, {placement}. Context: {n_ctx}{capped}",
        c.name, constraints.min_ctx, p.tok_s, p.memory_gib,
    );
    if p.max_ctx_tok_s < p.tok_s {
        reason += &format!(
            ", predicted {:.0} tok/s with the offload fitted for it.",
            p.max_ctx_tok_s
        );
    } else {
        reason += ".";
    }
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
        predicted_decode_tok_s: p.max_ctx_tok_s,
        memory_gib: p.memory_gib,
        placement,
        speed_guessed: p.guessed,
        reason,
        // Only a discrete GPU's VRAM is apart from the RAM budget.
        vram_reserve_bytes: if device.accelerator == Accelerator::DiscreteGpu {
            constraints.vram_reserve_bytes
        } else {
            0
        },
    })
}

/// Detect this device and pick a model for it.
pub fn select_model_here(
    constraints: &Constraints,
    use_gpu: bool,
) -> Result<Selection, SelectionError> {
    select_and_log(constraints, &Device::detect(use_gpu)?)
}

fn select_and_log(constraints: &Constraints, device: &Device) -> Result<Selection, SelectionError> {
    let selection = select_model(constraints, device)?;
    info!(
        model = %selection.name,
        n_ctx = selection.n_ctx,
        predicted_tok_s = selection.predicted_decode_tok_s,
        reason = %selection.reason,
        "Automatically selected model"
    );
    Ok(selection)
}

/// When no candidate meets `constraints`: the largest model that fits the memory budget at
/// `min_ctx`, at any speed, or if none does, the smallest fallback. Says which.
fn fallback(constraints: &Constraints, device: &Device) -> (&'static Candidate, &'static str) {
    let smallest = || {
        let smallest = fallbacks()
            .iter()
            .min_by(|a, b| {
                a.memory_gib(device, constraints.min_ctx)
                    .total_cmp(&b.memory_gib(device, constraints.min_ctx))
            })
            .expect("the fallback table isn't empty");
        (smallest, "the smallest model, though it may not fit")
    };
    let Ok((budget, _)) = budget(constraints, device) else {
        return smallest();
    };
    candidates()
        .iter()
        .chain(fallbacks())
        .filter_map(|c| {
            c.predict(device, &budget, constraints.min_ctx, 0.0)
                .ok()
                .map(|p| (c, p.memory_gib))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map_or_else(smallest, |(c, _)| (c, "the largest model that fits"))
}

/// `"auto"`: the selection for `fit`'s context and VRAM reserve, or if no candidate meets them,
/// the `fallback`.
pub(crate) fn resolve_model_path(
    model_path: &str,
    use_gpu: bool,
    fit: OffloadFit,
) -> Result<&str, MemoryDetectionError> {
    if model_path != "auto" {
        return Ok(model_path);
    }
    // The context is already fixed by `fit`; only the model is chosen here.
    let constraints = Constraints {
        min_ctx: fit.n_ctx,
        max_ctx: None,
        vram_reserve_bytes: fit.vram_reserve_bytes,
        ..Constraints::default()
    };
    let device = Device::detect(use_gpu)?;
    match select_and_log(&constraints, &device) {
        Ok(selection) => Ok(selection.model_path),
        Err(SelectionError::MemoryDetection(e)) => Err(e),
        Err(e) => {
            let (c, which) = fallback(&constraints, &device);
            warn!("{e}; using {which}, {}", c.name);
            Ok(&c.url)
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
        select_model(constraints, device).unwrap()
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
    fn a_reserve_shrinks_the_budget_but_not_past_the_device_limit() {
        let mut m = mac("Apple M4 Pro", 24.0);
        let default = Constraints::default();
        assert!(pick(&m, &default).reason.contains("0.8 of 24.0 GiB"));
        m.ram_cap = Some(gib(17.76)); // Metal's limit on the 24 GB Mac mini
        let s = pick(&m, &default);
        assert!(
            s.reason.contains("17.3 GiB RAM (the device's limit)"),
            "{}",
            s.reason
        );
        let reserve = |gb| Constraints {
            reserve_bytes: Some(gib(gb)),
            ..default.clone()
        };
        assert!(pick(&m, &reserve(16.0)).memory_gib <= 8.0);
        assert!(
            pick(&m, &reserve(0.0))
                .reason
                .contains("the device's limit")
        );
    }

    #[test]
    fn the_ram_and_vram_reserves_apply_to_their_own_memory() {
        let laptop = pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 7.5);
        let no_ram = Constraints {
            reserve_bytes: Some(gib(30.0)),
            ..Constraints::default()
        };
        let s = pick(&laptop, &no_ram);
        assert!(s.reason.contains("7.0 GiB free VRAM"), "{}", s.reason);
        assert_eq!(s.placement, "on the GPU");
        let s = pick(
            &laptop,
            &Constraints {
                vram_reserve_bytes: gib(3.0),
                ..no_ram
            },
        );
        assert!(s.reason.contains("4.0 GiB free VRAM"), "{}", s.reason);
        assert_eq!(s.vram_reserve_bytes, gib(3.0));
        let shared = Constraints {
            vram_reserve_bytes: gib(3.0),
            ..Constraints::default()
        };
        assert_eq!(pick(&mac("Apple M4", 16.0), &shared).vram_reserve_bytes, 0);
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
            reserve_bytes: Some(gib(16.0)),
            ..Constraints::default()
        };
        assert!(pick(&in_vram, &Constraints::default()).speed_guessed);
        assert!(!pick(&in_vram, &no_spill).speed_guessed);
    }

    #[test]
    fn the_context_of_a_split_model_grows_within_the_slowdown() {
        let mut laptop = pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 7.5);
        laptop.ram_free = gib(20.0);
        let d = Constraints {
            max_ctx: None,
            ..Constraints::default()
        };
        let s = pick(&laptop, &d);
        assert!(s.placement.contains("in RAM"), "{}", s.placement);
        assert!(s.n_ctx > 32768, "{}", s.reason);
        // At most 10% slower than at min_ctx, the speed it was picked for.
        let (budget, _) = budget(&d, &laptop).unwrap();
        let c = candidates().iter().find(|c| c.name == s.name).unwrap();
        let at_min = c.predict(&laptop, &budget, d.min_ctx, 0.0).unwrap().tok_s;
        assert!(s.predicted_decode_tok_s < at_min);
        assert!(s.predicted_decode_tok_s >= 0.9 * at_min - 1e-9);
        // Its spill is in RAM now, so less free RAM, less context.
        laptop.ram_free = gib(7.0);
        let busy = pick(&laptop, &d);
        assert_eq!(busy.name, s.name);
        assert!(busy.n_ctx < s.n_ctx, "{} vs {}", busy.n_ctx, s.n_ctx);
    }

    #[test]
    fn the_fallback_is_the_largest_model_that_fits() {
        let unreachable = Constraints {
            min_decode_tok_s: 500.0,
            ..Constraints::default()
        };
        let m = mac("Apple M4 Pro", 24.0);
        let (c, _) = fallback(&unreachable, &m);
        assert!(c.memory_gib(&m, 4096) > pick(&m, &Constraints::default()).memory_gib);

        let mut phone = mac("Apple A18 Pro", 8.0);
        phone.ram_cap = Some(gib(1.9)); // 1.4 GiB after the margin
        assert_eq!(
            fallback(&unreachable, &phone).0.name,
            "Qwen_Qwen3.5-0.8B-Q4_K_M-vendor-sampling"
        );
        phone.ram_cap = Some(gib(0.6));
        let (c, which) = fallback(&Constraints::default(), &phone);
        assert_eq!(c.name, "Qwen_Qwen3-0.6B-Q4_K_M");
        assert!(which.contains("may not fit"));
    }

    #[test]
    fn the_context_stays_within_the_trained_length_and_free_ram() {
        let mut m = mac("Apple M4 Pro", 24.0);
        let long = Constraints {
            min_ctx: 65536,
            max_ctx: None,
            ..Constraints::default()
        };
        assert!(pick(&m, &long).n_ctx >= 65536);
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

        let uncapped = Constraints {
            max_ctx: None,
            ..Constraints::default()
        };
        let idle = pick(&m, &uncapped);
        m.ram_free = gib(12.0);
        let busy = pick(&m, &uncapped);
        assert_eq!(busy.name, idle.name, "the model doesn't depend on free RAM");
        assert!(busy.n_ctx < idle.n_ctx);
    }

    #[test]
    fn the_context_stops_at_max_ctx() {
        let mut laptop = pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 7.5);
        laptop.ram_free = gib(20.0);
        let m = mac("Apple M4 Pro", 24.0);
        for device in [&laptop, &m] {
            let capped = pick(device, &Constraints::default());
            assert_eq!(capped.n_ctx, DEFAULT_MAX_CTX, "{}", capped.reason);
            let uncapped = Constraints {
                max_ctx: None,
                ..Constraints::default()
            };
            let s = pick(device, &uncapped);
            assert_eq!(s.name, capped.name, "max_ctx doesn't change the model");
            assert!(s.n_ctx > DEFAULT_MAX_CTX, "{}", s.reason);
            // A split model's speed is for the context it was fitted for: shorter, faster.
            assert!(capped.predicted_decode_tok_s >= s.predicted_decode_tok_s);
        }
        let below_min = Constraints {
            min_ctx: 8192,
            max_ctx: Some(4096),
            ..Constraints::default()
        };
        assert!(matches!(
            select_model(&below_min, &m),
            Err(SelectionError::InvalidConstraint(_))
        ));
    }
}
