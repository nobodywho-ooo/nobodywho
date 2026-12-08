//! The compiled-in tables: `candidates.toml` (generated) and `devices.toml` (hand-written).

use serde::Deserialize;
use std::sync::OnceLock;

const CANDIDATES: &str = include_str!("candidates.toml");
const DEVICES: &str = include_str!("devices.toml");

/// Memory a candidate needs: `fixed_gib + per_1k_ctx_gib * n_ctx / 1024`.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct MemoryRow {
    pub fixed_gib: f64,
    pub per_1k_ctx_gib: f64,
    /// Of `fixed_gib`, what stays in host RAM on a discrete GPU. Not used yet: the whole
    /// row is checked against VRAM, which is conservative.
    #[serde(default)]
    #[allow(dead_code)]
    pub host_gib: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Candidate {
    pub name: String,
    pub url: String,
    pub quality: f64,
    pub download_gb: f64,
    pub context_max: u32,
    pub layers: u32,
    /// GB of weights read per decoded token.
    pub read_gb: f64,
    /// Decode speed per byte against K-quants.
    pub speed_factor: f64,
    /// MoE only: all expert weights.
    #[serde(default)]
    pub experts_gib: f64,
    /// MoE only: the expert weights one token reads.
    #[serde(default)]
    pub active_experts_gb: f64,
    pub checkpoint_gib: f64,
    pub gpu: MemoryRow,
    pub cpu: MemoryRow,
}

impl Candidate {
    pub fn is_moe(&self) -> bool {
        self.experts_gib > 0.0
    }
}

#[derive(Debug, Deserialize)]
struct CandidateFile {
    candidate: Vec<Candidate>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct Speed {
    pub eta: f64,
    pub fixed_ms: f64,
    pub margin: f64,
    /// CPU only: for MoE experts kept in RAM next to a discrete GPU.
    #[serde(default)]
    pub eta_experts: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Backends {
    pub metal: Speed,
    pub discrete_gpu: Speed,
    pub integrated_gpu: Speed,
    pub cpu: Speed,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Split {
    pub margin: f64,
    pub expert_layer_ms: f64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct BudgetRules {
    pub desktop_reserve_gib: f64,
    pub vram_margin_gib: f64,
    pub tie_points: f64,
    /// `[up to total RAM GiB, baseline GiB]`, ascending.
    pub macos_baseline: Vec<[f64; 2]>,
    pub other_baseline: Vec<[f64; 2]>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Chip {
    #[serde(rename = "match")]
    pub pattern: String,
    pub gbs: f64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Unknown {
    pub apple_gbs: f64,
    pub discrete_gpu_gbs: f64,
    pub ram_gbs: f64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Devices {
    pub backend: Backends,
    pub split: Split,
    pub budget: BudgetRules,
    pub chip: Vec<Chip>,
    pub unknown: Unknown,
}

impl Devices {
    /// Bandwidth of the chip whose pattern is the longest substring of `name`.
    pub fn bandwidth(&self, name: &str) -> Option<f64> {
        self.chip
            .iter()
            .filter(|c| name.contains(c.pattern.as_str()))
            .max_by_key(|c| c.pattern.len())
            .map(|c| c.gbs)
    }
}

/// Scored candidates, smartest first.
pub(crate) fn candidates() -> &'static [Candidate] {
    static TABLE: OnceLock<Vec<Candidate>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: CandidateFile =
            toml::from_str(CANDIDATES).expect("candidates.toml is valid (checked by a test)");
        table.candidate.retain(|c| c.quality.is_finite());
        table
            .candidate
            .sort_by(|a, b| b.quality.total_cmp(&a.quality));
        table.candidate
    })
}

pub(crate) fn devices() -> &'static Devices {
    static TABLE: OnceLock<Devices> = OnceLock::new();
    TABLE
        .get_or_init(|| toml::from_str(DEVICES).expect("devices.toml is valid (checked by a test)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_parse() {
        assert!(candidates().len() >= 10);
        assert!(
            candidates()
                .windows(2)
                .all(|w| w[0].quality >= w[1].quality)
        );
        assert_eq!(devices().bandwidth("Apple M4 Pro"), Some(273.0));
        assert_eq!(devices().bandwidth("Apple M4"), Some(120.0));
        assert_eq!(
            devices().bandwidth("NVIDIA GeForce RTX 5070 Laptop GPU"),
            Some(384.0)
        );
        assert_eq!(
            devices().bandwidth("NVIDIA GeForce RTX 5070 Ti Laptop GPU"),
            Some(448.0)
        );
        assert_eq!(devices().bandwidth("NVIDIA GeForce RTX 5070"), Some(672.0));
        assert_eq!(devices().bandwidth("Some unknown CPU"), None);
    }
}
