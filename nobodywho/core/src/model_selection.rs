//! Automatic model selection: the smartest candidate that meets the app's constraints on
//! this device.
//!
//! For each candidate, smartest first, it predicts memory (from llama.cpp dry runs, compiled
//! in as `candidates.toml`) and decode speed (memory bandwidth and per-backend efficiency,
//! `devices.toml`), and keeps those that fit the memory budget at `min_ctx` and decode at
//! least `min_decode_tok_s` even if the prediction is off by the backend's error margin.
//! Candidates whose quality is within `tie_points` of the smartest passing one count as
//! equally smart, and the fastest of them wins. The remaining memory goes to the context.
//!
//! The budget plans from the device's capacity, not from what happens to be free now, so the
//! pick is the same on every launch.

mod device;
mod predict;
mod table;

pub use device::{Accelerator, Device, Platform};
pub use predict::{Budget, Placement};

use crate::errors::MemoryDetectionError;
use crate::memory;
use tracing::{info, warn};

const GIB: u64 = 1024 * 1024 * 1024;
const GIB_F: f64 = GIB as f64;

/// What the app needs. The memory limits are all optional, and the strictest applies.
#[derive(Clone, Debug)]
pub struct Constraints {
    /// The smallest context the app can work with (system prompt, tools, a short
    /// conversation). Memory left within the limits grows the context beyond it.
    pub min_ctx: u32,
    /// Decode speed the model must reach at `min_ctx`, in tokens per second.
    pub min_decode_tok_s: f64,
    /// The most memory the model may use.
    pub max_bytes: Option<u64>,
    /// The most memory the model may use, as a share of the device's capacity (total memory
    /// minus what the OS always uses).
    pub max_fraction: Option<f64>,
    /// Memory to leave free for other apps. Defaults to a light browser's worth on desktops,
    /// and to nothing on phones, where the OS makes room for the app in front.
    pub reserve_bytes: Option<u64>,
}

impl Default for Constraints {
    fn default() -> Self {
        Constraints {
            min_ctx: 4096,
            min_decode_tok_s: 5.0,
            max_bytes: None,
            max_fraction: None,
            reserve_bytes: None,
        }
    }
}

/// The selected model, with what decided it.
#[derive(Clone, Debug)]
pub struct Selection {
    pub name: String,
    /// Pass this to `get_model`; it is downloaded on first use.
    pub model_path: String,
    /// Our quality score (0-100; see candidates.toml).
    pub quality: f64,
    pub download_gb: f64,
    /// The context size to create chats with: all memory left within the budget, up to the
    /// model's trained length.
    pub n_ctx: u32,
    pub placement: Placement,
    pub predicted_decode_tok_s: f64,
    /// The prediction divided by the backend's error margin; it met `min_decode_tok_s`.
    pub conservative_decode_tok_s: f64,
    pub memory_gib_at_min_ctx: f64,
    pub budget: Budget,
    /// Candidates as smart (within the tie threshold) that passed too, but are slower.
    pub tied_with: Vec<String>,
    /// The device's bandwidth is a default because its chip isn't in our table.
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

/// Memory the model may use on `device` under `constraints`.
///
/// On a discrete GPU the limits apply to RAM; VRAM is used up to a small margin. Everywhere
/// else RAM is also the GPU's memory, so they limit everything.
pub fn budget(constraints: &Constraints, device: &Device) -> Result<Budget, SelectionError> {
    let rules = &table::devices().budget;
    let gib = |b: u64| b as f64 / GIB_F;
    let (capacity, mut explanation) = if device.platform.is_mobile() {
        let available = gib(device.ram_available);
        (
            available,
            format!("{available:.1} GiB available to the app"),
        )
    } else {
        let total = gib(device.ram_total);
        let os = gib(device.os_baseline());
        let capacity = total - os;
        (
            capacity,
            format!("{total:.1} GiB RAM - {os:.1} for the OS (guessed) = {capacity:.1}"),
        )
    };
    let reserve = match constraints.reserve_bytes {
        Some(bytes) => gib(bytes),
        None if device.platform.is_mobile() => 0.0,
        None => rules.desktop_reserve_gib,
    };
    let mut ram = capacity - reserve;
    if reserve > 0.0 {
        let whose = if constraints.reserve_bytes.is_some() {
            "reserve"
        } else {
            "default reserve for a browser"
        };
        explanation += &format!(" - {reserve:.1} {whose} = {ram:.1} GiB");
    }
    if let Some(f) = constraints.max_fraction {
        if !(f > 0.0 && f <= 1.0) {
            return Err(SelectionError::InvalidConstraint(format!(
                "max_fraction must be in (0, 1], got {f}"
            )));
        }
        if f * capacity < ram {
            ram = f * capacity;
            explanation += &format!(", max_fraction {f} of capacity: {ram:.1} GiB");
        }
    }
    if let Some(bytes) = constraints.max_bytes {
        if gib(bytes) < ram {
            ram = gib(bytes);
            explanation += &format!(", max_bytes: {ram:.1} GiB");
        }
    }
    if let Some(ws) = device.gpu_working_set {
        if gib(ws) < ram {
            ram = gib(ws);
            explanation += &format!(", Metal working-set limit: {ram:.1} GiB");
        }
    }
    let vram = (device.accelerator == Accelerator::DiscreteGpu).then(|| {
        let v = (gib(device.vram_total) - rules.vram_margin_gib).max(0.0);
        explanation += &format!(
            "; VRAM {:.1} GiB - {:.1} margin = {v:.1} GiB",
            gib(device.vram_total),
            rules.vram_margin_gib
        );
        v
    });
    let label = if device.accelerator == Accelerator::DiscreteGpu {
        "RAM: "
    } else {
        ""
    };
    Ok(Budget {
        ram_gib: ram.max(0.0),
        vram_gib: vram,
        explanation: format!("{label}{explanation}"),
    })
}

/// Pick the smartest candidate that meets `constraints` on `device`.
pub fn select_model(
    constraints: &Constraints,
    device: &Device,
) -> Result<Selection, SelectionError> {
    if constraints.min_ctx == 0 {
        return Err(SelectionError::InvalidConstraint(
            "min_ctx must be positive".into(),
        ));
    }
    let budget = budget(constraints, device)?;
    let rules = &table::devices().budget;
    let min = constraints.min_decode_tok_s;
    let predictions: Vec<_> = table::candidates()
        .iter()
        .map(|c| (c, predict::predict(c, device, &budget, constraints.min_ctx)))
        .collect();
    let passing: Vec<_> = predictions
        .iter()
        .filter(|(_, p)| p.fits && p.conservative_tok_s >= min)
        .collect();

    let Some((best, _)) = passing.first() else {
        let near_miss = predictions
            .iter()
            .filter(|(_, p)| p.fits)
            .max_by(|a, b| a.1.conservative_tok_s.total_cmp(&b.1.conservative_tok_s))
            .map(|(c, p)| {
                format!(
                    "the fastest model that fits, {}, decodes at about {:.1} tok/s \
                     ({:.1} conservative), below the minimum of {min}",
                    c.name, p.tok_s, p.conservative_tok_s
                )
            })
            .unwrap_or_else(|| {
                let smallest = predictions
                    .iter()
                    .min_by(|a, b| a.1.memory_gib.total_cmp(&b.1.memory_gib));
                match smallest {
                    Some((c, p)) => format!(
                        "no model fits the memory budget ({}); the smallest, {}, {}",
                        budget.explanation,
                        c.name,
                        p.why_not.as_deref().unwrap_or("doesn't fit")
                    ),
                    None => "the candidate table is empty".into(),
                }
            });
        return Err(SelectionError::Infeasible(format!(
            "{near_miss}. Device: {}",
            device.summary()
        )));
    };

    // Ties: as smart as the smartest passing candidate within the noise; the fastest wins.
    let mut tied: Vec<_> = passing
        .iter()
        .filter(|(c, _)| c.quality >= best.quality - rules.tie_points)
        .collect();
    tied.sort_by(|a, b| b.1.tok_s.total_cmp(&a.1.tok_s));
    let (pick, p) = (tied[0].0, &tied[0].1);
    let n_ctx = p.max_ctx.max(constraints.min_ctx);

    let mut reason = format!(
        "{}: the smartest model (quality {:.1}) that fits the memory budget at {} tokens and \
         decodes at >= {min} tok/s. Budget: {}. Predicted {:.0} tok/s ({:.0} conservative), {}, \
         {:.1} GiB at {} tokens, context {n_ctx}. Device: {}.",
        pick.name,
        pick.quality,
        constraints.min_ctx,
        budget.explanation,
        p.tok_s,
        p.conservative_tok_s,
        p.placement,
        p.memory_gib,
        constraints.min_ctx,
        device.summary(),
    );
    if tied.len() > 1 {
        let others: Vec<_> = tied[1..]
            .iter()
            .map(|(c, q)| format!("{} ({:.1}, {:.0} tok/s)", c.name, c.quality, q.tok_s))
            .collect();
        reason += &format!(
            " Tied within {} points and slower: {}.",
            rules.tie_points,
            others.join(", ")
        );
    }
    let smarter_rejected: Vec<_> = predictions
        .iter()
        .filter(|(c, _)| c.quality > pick.quality)
        .filter(|(c, _)| !tied.iter().any(|(t, _)| t.name == c.name))
        .take(3)
        .map(|(c, p)| {
            if p.fits {
                format!(
                    "{} (too slow: {:.1} tok/s conservative)",
                    c.name, p.conservative_tok_s
                )
            } else {
                format!(
                    "{} ({})",
                    c.name,
                    p.why_not.as_deref().unwrap_or("doesn't fit")
                )
            }
        })
        .collect();
    if !smarter_rejected.is_empty() {
        reason += &format!(" Smarter but rejected: {}.", smarter_rejected.join(", "));
    }

    Ok(Selection {
        name: pick.name.clone(),
        model_path: pick.url.clone(),
        quality: pick.quality,
        download_gb: pick.download_gb,
        n_ctx,
        placement: p.placement,
        predicted_decode_tok_s: p.tok_s,
        conservative_decode_tok_s: p.conservative_tok_s,
        memory_gib_at_min_ctx: p.memory_gib,
        budget,
        tied_with: tied[1..].iter().map(|(c, _)| c.name.clone()).collect(),
        // Only a guess for the memory the placement actually reads from counts.
        speed_guessed: match p.placement {
            Placement::Cpu => device.ram_bandwidth_guessed,
            Placement::Gpu => device.gpu_bandwidth_guessed,
            _ => device.bandwidth_guessed(),
        },
        reason,
    })
}

/// Detect this device and pick a model for it.
pub fn select_model_here(
    constraints: &Constraints,
    use_gpu: bool,
) -> Result<Selection, SelectionError> {
    let device = Device::detect(use_gpu)?;
    let selection = select_model(constraints, &device)?;
    info!(
        model = %selection.name,
        n_ctx = selection.n_ctx,
        predicted_tok_s = selection.predicted_decode_tok_s,
        reason = %selection.reason,
        "Automatically selected model"
    );
    Ok(selection)
}

// --- The memory-only table: the last fallback for "auto" ---

// Sorted by minimum usable memory. The first entry is the fallback.
const RECOMMENDATIONS: &[(u64, &str)] = &[
    (
        0,
        "hf://NobodyWho/Qwen_Qwen3-0.6B-GGUF/Qwen_Qwen3-0.6B-Q4_K_M.gguf",
    ),
    (
        GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-0.8B-GGUF/Qwen_Qwen3.5-0.8B-Q4_K_M-vendor-sampling.gguf",
    ),
    (
        2 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-2B-GGUF/Qwen_Qwen3.5-2B-Q4_K_M-vendor-sampling.gguf",
    ),
    (
        4 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-4B-GGUF/Qwen_Qwen3.5-4B-Q4_K_M-vendor-sampling.gguf",
    ),
    (
        5 * GIB,
        "hf://NobodyWho/Google_Gemma4-E2B-GGUF/gemma-4-E2B-it-Q4_K_M.gguf",
    ),
    (
        7 * GIB,
        "hf://NobodyWho/Google_Gemma4-E4B-GGUF/gemma-4-E4B-it-Q4_K_M.gguf",
    ),
    (
        10 * GIB,
        "hf://NobodyWho/Google_Gemma4-12B-GGUF/gemma-4-12b-it-Q4_K_M.gguf",
    ),
    (
        24 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.6-27B-GGUF/Qwen_Qwen3.6-27B-Q4_K_M-vendor-sampling.gguf",
    ),
];

fn recommend_llm_for(usable_memory: u64) -> &'static str {
    RECOMMENDATIONS
        .iter()
        .rev()
        .find(|(minimum_memory, _)| usable_memory >= *minimum_memory)
        .map(|(_, model_path)| *model_path)
        .expect("recommendations must include a zero-memory fallback")
}

/// `"auto"`: the selection with default constraints, else the memory-only table.
pub(crate) fn resolve_model_path(
    model_path: &str,
    use_gpu: bool,
) -> Result<&str, MemoryDetectionError> {
    if model_path != "auto" {
        return Ok(model_path);
    }
    match select_model_here(&Constraints::default(), use_gpu) {
        Ok(selection) => {
            let url = table::candidates()
                .iter()
                .find(|c| c.name == selection.name)
                .map(|c| c.url.as_str())
                .expect("the selection comes from the table");
            return Ok(url);
        }
        Err(e) => warn!("Automatic model selection failed, using the memory-only table: {e}"),
    }
    let available_memory = memory::detect_memory(use_gpu)?;
    let recommendation = recommend_llm_for(available_memory.usable());
    info!(
        model = recommendation,
        available_memory_gib = available_memory.free() as f64 / GIB_F,
        usable_memory_gib = available_memory.usable() as f64 / GIB_F,
        "Automatically selected model from the memory-only table"
    );
    Ok(recommendation)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gib(n: f64) -> u64 {
        (n * GIB_F) as u64
    }

    fn mac(chip: &str, ram: f64) -> Device {
        Device::describe(
            Platform::MacOs,
            Accelerator::Metal,
            Some(chip.into()),
            chip.into(),
            gib(ram),
            0,
        )
    }

    fn pc(accelerator: Accelerator, gpu: Option<&str>, cpu: &str, ram: f64, vram: f64) -> Device {
        Device::describe(
            Platform::Windows,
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

    /// The device classes of model-hardware-fit's tools/selector.py, default constraints.
    #[test]
    fn picks_for_the_device_classes() {
        let d = Constraints::default();
        let cases = [
            // selector.py picked Bonsai 4B and Qwen3.5 4B for these two: it capped Metal at 75% of
            // the budget instead of the working-set limit, and Gemma 12B didn't fit before #877.
            (mac("Apple A18 Pro", 8.0), "MiniCPM5-2B-Q8_0"),
            (mac("Apple M4", 16.0), "Qwen3.5-9B-Q4_K_M"),
            (mac("Apple M4 Pro", 24.0), "Qwen3.6-35B-A3B-UD-IQ3_XXS"),
            (mac("Apple M4 Pro", 32.0), "Qwen3.6-35B-A3B-UD-IQ3_XXS"),
            (
                // selector.py: the 9B. With the error margin Gemma 12B fails the speed check,
                // so the 4B ties with the 9B and wins on speed.
                pc(
                    Accelerator::IntegratedGpu,
                    Some("AMD Radeon 860M"),
                    RYZEN,
                    16.0,
                    0.0,
                ),
                "Qwen_Qwen3.5-4B-Q4_K_M-vendor-sampling",
            ),
            (
                pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 8.0),
                "Qwen3.5-9B-Q4_K_M",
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
        assert!(s.conservative_decode_tok_s >= 30.0);
        assert!(s.quality < pick(&air, &Constraints::default()).quality);
    }

    #[test]
    fn memory_limits_apply_strictest_first() {
        let m = mac("Apple M4 Pro", 24.0);
        let reserve = Constraints {
            reserve_bytes: Some(gib(12.0)),
            ..Constraints::default()
        };
        let both = Constraints {
            max_bytes: Some(gib(4.0)),
            ..reserve.clone()
        };
        let r = pick(&m, &reserve);
        let b = pick(&m, &both);
        assert!(r.budget.ram_gib < 8.0 && r.memory_gib_at_min_ctx <= r.budget.ram_gib);
        assert!((b.budget.ram_gib - 4.0).abs() < 1e-9);
        assert!(b.memory_gib_at_min_ctx <= 4.0);
    }

    #[test]
    fn reserve_limits_only_ram_on_a_discrete_gpu() {
        let laptop = pc(Accelerator::DiscreteGpu, Some(RTX5070), RYZEN, 30.0, 8.0);
        let b = budget(
            &Constraints {
                reserve_bytes: Some(gib(20.0)),
                ..Constraints::default()
            },
            &laptop,
        )
        .unwrap();
        assert_eq!(b.vram_gib, Some(7.5));
        assert!(b.ram_gib < 6.0);
    }

    #[test]
    fn infeasible_names_the_near_miss() {
        let neo = mac("Apple A18 Pro", 8.0);
        let err = select_model(
            &Constraints {
                min_decode_tok_s: 500.0,
                ..Constraints::default()
            },
            &neo,
        )
        .unwrap_err();
        assert!(err.to_string().contains("decodes at about"), "{err}");
    }

    #[test]
    fn same_inputs_same_pick() {
        let m = mac("Apple M4", 16.0);
        let d = Constraints::default();
        assert_eq!(pick(&m, &d).name, pick(&m, &d).name);
    }

    #[test]
    fn unknown_chips_are_flagged() {
        let s = pick(
            &pc(Accelerator::Cpu, None, "Some Future CPU 9000", 16.0, 0.0),
            &Constraints::default(),
        );
        assert!(s.speed_guessed);
    }

    #[test]
    fn an_unknown_cpu_doesnt_matter_when_all_is_in_vram() {
        let dev = pc(
            Accelerator::DiscreteGpu,
            Some("NVIDIA GeForce RTX 4060 Laptop GPU"),
            "Some Future CPU 9000",
            16.0,
            8.0,
        );
        assert!(dev.ram_bandwidth_guessed && !dev.gpu_bandwidth_guessed);
        let s = pick(&dev, &Constraints::default());
        assert!(matches!(s.placement, Placement::Gpu) && !s.speed_guessed);
    }

    #[test]
    fn recommendations_are_sorted_with_a_fallback() {
        assert_eq!(RECOMMENDATIONS.first().map(|entry| entry.0), Some(0));
        assert!(
            RECOMMENDATIONS
                .windows(2)
                .all(|entries| entries[0].0 < entries[1].0)
        );
    }

    #[test]
    fn recommends_each_model_at_its_threshold() {
        for &(threshold, model_path) in RECOMMENDATIONS {
            assert_eq!(recommend_llm_for(threshold), model_path);
        }
    }
}
