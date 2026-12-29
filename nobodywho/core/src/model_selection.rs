use crate::errors::MemoryDetectionError;
use crate::memory;
use tracing::info;

const GIB: u64 = 1024 * 1024 * 1024;

// Skipped where the model runs from a PC's or an Android phone's RAM, which is too slow for it.
const QWEN3_5_9B: &str = "hf://unsloth/Qwen3.5-9B-GGUF/Qwen3.5-9B-Q4_K_M.gguf";

// Sorted by minimum usable memory. The first entry is the fallback. Each minimum is what the model
// needs for a 4096-token context (llama.cpp's dry run) plus 0.5 GiB, rounded up.
const RECOMMENDATIONS: &[(u64, &str)] = &[
    (
        0,
        "hf://NobodyWho/Qwen_Qwen3-0.6B-GGUF/Qwen_Qwen3-0.6B-Q4_K_M.gguf",
    ),
    (
        2 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-0.8B-GGUF/Qwen_Qwen3.5-0.8B-Q4_K_M-vendor-sampling.gguf",
    ),
    (
        3 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-2B-GGUF/Qwen_Qwen3.5-2B-Q4_K_M-vendor-sampling.gguf",
    ),
    (
        5 * GIB,
        "hf://NobodyWho/Qwen_Qwen3.5-4B-GGUF/Qwen_Qwen3.5-4B-Q4_K_M-vendor-sampling.gguf",
    ),
    (7 * GIB, QWEN3_5_9B),
    // A mixture of experts: it reads less memory per token than the 9B, so it is also faster.
    (
        14 * GIB,
        "hf://unsloth/Qwen3.6-35B-A3B-GGUF/Qwen3.6-35B-A3B-UD-IQ3_XXS.gguf",
    ),
];

fn recommend_llm_for(usable_memory: u64, slow_ram: bool) -> &'static str {
    RECOMMENDATIONS
        .iter()
        .rev()
        .filter(|(_, model_path)| !(slow_ram && *model_path == QWEN3_5_9B))
        .find(|(minimum_memory, _)| usable_memory >= *minimum_memory)
        .map(|(_, model_path)| *model_path)
        .expect("recommendations must include a zero-memory fallback")
}

fn resolve_model_path_for(model_path: &str, usable_memory: u64, slow_ram: bool) -> &str {
    if model_path == "auto" {
        recommend_llm_for(usable_memory, slow_ram)
    } else {
        model_path
    }
}

pub(crate) fn resolve_model_path(
    model_path: &str,
    use_gpu: bool,
) -> Result<&str, MemoryDetectionError> {
    if model_path != "auto" {
        return Ok(model_path);
    }

    let available_memory = memory::detect_memory(use_gpu)?;
    let apple_silicon = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));
    let slow_ram = available_memory.vram.is_none() && !apple_silicon;
    let recommendation = resolve_model_path_for(model_path, available_memory.usable(), slow_ram);

    info!(
        model = recommendation,
        available_memory_gib = available_memory.free() as f64 / GIB as f64,
        usable_memory_gib = available_memory.usable() as f64 / GIB as f64,
        slow_ram,
        "Automatically selected model"
    );

    Ok(recommendation)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(recommend_llm_for(threshold, false), model_path);
        }
    }

    #[test]
    fn keeps_previous_model_below_the_next_threshold() {
        for entries in RECOMMENDATIONS.windows(2) {
            assert_eq!(recommend_llm_for(entries[1].0 - 1, false), entries[0].1);
        }
    }

    #[test]
    fn slow_ram_skips_only_the_9b() {
        assert_eq!(
            recommend_llm_for(14 * GIB - 1, true),
            recommend_llm_for(5 * GIB, false)
        );
        assert_eq!(
            recommend_llm_for(14 * GIB, true),
            recommend_llm_for(14 * GIB, false)
        );
    }

    #[test]
    fn resolves_auto_to_a_model_path() {
        assert_eq!(
            resolve_model_path_for("auto", 0, false),
            RECOMMENDATIONS[0].1
        );
    }

    #[test]
    fn leaves_explicit_model_paths_unchanged() {
        let path = "./model.gguf";
        assert_eq!(resolve_model_path_for(path, 0, false), path);
    }
}
