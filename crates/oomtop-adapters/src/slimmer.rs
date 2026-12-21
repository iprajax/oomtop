//! Smart Model Slimmer & Hardware Fit Recommender (`oomtop models --slim` & TUI `0 Tools -> Model Slimmer`).
//!
//! Analyzes a [`ModelIndex`] against the live [`Snapshot`] and [`Headroom`]:
//! 1. **Exact duplicate copies** across HuggingFace, Ollama, LM Studio, llama.cpp, and user folders —
//!    picking one canonical keeper (loaded copy first, then managed Ollama/HF store, then newest) and
//!    marking unloaded extra copies as safe to remove.
//! 2. **Cold models** unused on disk for `>= cold_days` (default 30 days) and not currently loaded.
//! 3. **Hardware-aware fit & quantization recommender**: estimates 4K..32K context footprint against host
//!    RAM & GPU working-set/VRAM budget and recommends an actionable quantization target (`Q4_K_M`,
//!    `Q5_K_M`, `--kv-type q8_0`) when weights exceed the host's accelerator budget.

use crate::model_files::estimate_model_file;
use crate::model_index::{ModelFile, ModelFormat, ModelIndex, ModelSource};
use oomtop_core::can_fit::{can_fit, reclaim_candidates, Fit, Need};
use oomtop_core::headroom::Headroom;
use oomtop_core::model_estimate::{estimate_unknown, KvParams};
use oomtop_core::units::{GIB, MIB};
use oomtop_core::{Bytes, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const DAY_MS: u64 = 86_400_000;
/// Header-parsed fit checks are capped to the top N largest models so a 500-file store scans in < 25 ms.
const HEADER_ESTIMATE_CAP: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SlimReason {
    DuplicateExtra { keeper: String, hash: String },
    ColdUnused { idle_days: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ModelFitVerdict {
    FitsNow {
        need_4k: Bytes,
        max_ctx: u32,
    },
    FitsAfterReclaim {
        need_4k: Bytes,
        reclaim_bytes: Bytes,
    },
    TooLarge {
        need_4k: Bytes,
        shortfall: Bytes,
        recommendation: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlimModelEntry {
    pub name: String,
    pub path: String,
    pub real_path: String,
    pub source: ModelSource,
    pub format: ModelFormat,
    pub size: Bytes,
    pub loaded_by: Vec<String>,
    pub age_days: Option<u32>,
    pub slim_reason: Option<SlimReason>,
    pub safe_to_delete: bool,
    pub fit: ModelFitVerdict,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SlimReport {
    pub cold_days_threshold: u32,
    pub total_models: usize,
    pub total_bytes: Bytes,
    pub duplicate_reclaimable: Bytes,
    pub cold_reclaimable: Bytes,
    pub total_slim_reclaimable: Bytes,
    pub entries: Vec<SlimModelEntry>,
}

fn keeper_rank(f: &ModelFile) -> (bool, u8, u64) {
    let loaded = !f.loaded_by.is_empty();
    let source_prio = match f.source {
        ModelSource::Ollama => 4,
        ModelSource::HuggingFace => 3,
        ModelSource::LmStudio => 2,
        ModelSource::LlamaCpp => 1,
        ModelSource::Folder => 0,
    };
    let mtime = f.modified_ms.unwrap_or(0);
    (loaded, source_prio, mtime)
}

fn recommend_quant(name: &str, format: ModelFormat, size: u64, gpu_budget: Option<u64>) -> String {
    let lower = name.to_ascii_lowercase();
    let budget = gpu_budget.unwrap_or(0);
    if lower.contains("f16")
        || lower.contains("bf16")
        || lower.contains("fp16")
        || (format == ModelFormat::Safetensors && !lower.contains("4bit") && !lower.contains("int4"))
    {
        if budget > 0 && size / 3 <= budget {
            "Quantize to Q4_K_M / 4-bit (~70% smaller) to fit GPU budget".into()
        } else {
            "F16/BF16 weights exceed budget; use Q4_K_M or smaller param count".into()
        }
    } else if lower.contains("q8") || lower.contains("8bit") || lower.contains("fp8") {
        "Switch from 8-bit to Q4_K_M (~45% smaller) or add --kv-type q8_0".into()
    } else if lower.contains("q6") || lower.contains("6bit") {
        "Switch from 6-bit to Q4_K_M (~25% smaller) + --kv-type q8_0".into()
    } else {
        "Exceeds memory budget; use partial CPU offload or smaller model".into()
    }
}

/// Builds a full [`SlimReport`] over an already-scanned [`ModelIndex`] (`mark_loaded` should already have
/// been called on `idx`).
pub fn analyze_models_slim(
    idx: &ModelIndex,
    s: &Snapshot,
    headroom: &Headroom,
    cold_days: u32,
) -> SlimReport {
    let now_ms = if s.taken_at_ms > 0 {
        s.taken_at_ms
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    };
    let cold_days = cold_days.max(1);

    // 1. Choose one canonical keeper per DuplicateSet.
    let mut dup_keepers: Vec<Option<String>> = Vec::with_capacity(idx.duplicates.len());
    for dup in &idx.duplicates {
        let keeper = dup
            .paths
            .iter()
            .filter_map(|p| idx.files.iter().find(|f| &f.path == p))
            .max_by(|a, b| keeper_rank(a).cmp(&keeper_rank(b)))
            .map(|f| f.path.clone());
        dup_keepers.push(keeper);
    }

    let cands = reclaim_candidates(s);
    let gpu_resident = !headroom.gpu.is_empty() || headroom.unified_memory;
    let best_gpu_budget = headroom
        .gpu
        .iter()
        .filter_map(|g| g.budget.value)
        .max()
        .or(headroom.total);

    let kv_4k = KvParams {
        ctx: Some(4096),
        ..Default::default()
    };

    let mut entries = Vec::with_capacity(idx.files.len());
    let mut duplicate_reclaimable: u64 = 0;
    let mut cold_reclaimable: u64 = 0;

    for (i, f) in idx.files.iter().enumerate() {
        let last_touch = match (f.modified_ms, f.accessed_ms) {
            (Some(m), Some(a)) => Some(m.max(a)),
            (a, b) => a.or(b),
        };
        let age_days = last_touch.map(|t| (now_ms.saturating_sub(t) / DAY_MS) as u32);

        let mut slim_reason: Option<SlimReason> = None;
        if let Some(d_idx) = f.duplicate_set {
            if let Some(dup) = idx.duplicates.get(d_idx) {
                let keeper_path = dup_keepers.get(d_idx).and_then(|k| k.as_deref()).unwrap_or("");
                if f.path != keeper_path {
                    let keeper_display = idx
                        .files
                        .iter()
                        .find(|k| k.path == keeper_path)
                        .map(|k| k.name.clone())
                        .unwrap_or_else(|| keeper_path.to_string());
                    slim_reason = Some(SlimReason::DuplicateExtra {
                        keeper: keeper_display,
                        hash: dup.hash.clone(),
                    });
                }
            }
        }
        if slim_reason.is_none() && f.loaded_by.is_empty() {
            if let Some(days) = age_days {
                if days >= cold_days {
                    slim_reason = Some(SlimReason::ColdUnused { idle_days: days });
                }
            }
        }

        let safe_to_delete = f.loaded_by.is_empty()
            && slim_reason.is_some()
            && (f.source != ModelSource::Ollama || f.name.contains(':'));

        if safe_to_delete {
            match &slim_reason {
                Some(SlimReason::DuplicateExtra { .. }) => {
                    duplicate_reclaimable = duplicate_reclaimable.saturating_add(f.size);
                }
                Some(SlimReason::ColdUnused { .. }) => {
                    cold_reclaimable = cold_reclaimable.saturating_add(f.size);
                }
                None => {}
            }
        }

        let mut est_4k = if i < HEADER_ESTIMATE_CAP {
            estimate_model_file(Path::new(&f.real_path), &kv_4k).unwrap_or_else(|_| estimate_unknown(f.size))
        } else {
            estimate_unknown(f.size)
        };
        if est_4k.weights < f.size {
            est_4k = estimate_unknown(f.size);
        }
        let need_4k = Need::from_estimate_for_host(&est_4k, gpu_resident, headroom.unified_memory, &f.name);
        let ans_4k = can_fit(&need_4k, headroom, &cands);

        let fit = match ans_4k.fit {
            Fit::Yes => {
                let mut max_ctx = 4096u32;
                for ctx in [8192u32, 16384, 32768, 65536] {
                    let kv_scaled = est_4k.kv.saturating_mul((ctx / 4096) as u64);
                    let mut est_c = est_4k.clone();
                    est_c.kv = kv_scaled;
                    est_c.need = est_c
                        .weights
                        .saturating_add(est_c.kv)
                        .saturating_add(est_c.overhead);
                    let n_c =
                        Need::from_estimate_for_host(&est_c, gpu_resident, headroom.unified_memory, &f.name);
                    if matches!(can_fit(&n_c, headroom, &[]).fit, Fit::Yes) {
                        max_ctx = ctx;
                    } else {
                        break;
                    }
                }
                ModelFitVerdict::FitsNow {
                    need_4k: est_4k.need,
                    max_ctx,
                }
            }
            Fit::YesAfterReclaim { gain, .. } => ModelFitVerdict::FitsAfterReclaim {
                need_4k: est_4k.need,
                reclaim_bytes: gain,
            },
            Fit::No { shortfall } => ModelFitVerdict::TooLarge {
                need_4k: est_4k.need,
                shortfall: shortfall.max(MIB),
                recommendation: recommend_quant(&f.name, f.format, f.size, best_gpu_budget),
            },
        };

        entries.push(SlimModelEntry {
            name: f.name.clone(),
            path: f.path.clone(),
            real_path: f.real_path.clone(),
            source: f.source,
            format: f.format,
            size: f.size,
            loaded_by: f.loaded_by.clone(),
            age_days,
            slim_reason,
            safe_to_delete,
            fit,
        });
    }

    // Sort: safe-to-delete duplicates & cold models first (largest first), then remaining models by size.
    entries.sort_by(|a, b| {
        b.safe_to_delete
            .cmp(&a.safe_to_delete)
            .then_with(|| {
                let rank = |r: &Option<SlimReason>| match r {
                    Some(SlimReason::DuplicateExtra { .. }) => 2u8,
                    Some(SlimReason::ColdUnused { .. }) => 1,
                    None => 0,
                };
                rank(&b.slim_reason).cmp(&rank(&a.slim_reason))
            })
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.name.cmp(&b.name))
    });

    let _ = GIB; // keep unit import available
    SlimReport {
        cold_days_threshold: cold_days,
        total_models: entries.len(),
        total_bytes: idx.total_bytes,
        duplicate_reclaimable,
        cold_reclaimable,
        total_slim_reclaimable: duplicate_reclaimable.saturating_add(cold_reclaimable),
        entries,
    }
}

/// Safely removes one unloaded duplicate or cold model file after user confirmation.
///
/// - Refuses any model currently loaded or open by a live process in `s`.
/// - Refuses paths outside `allowed_roots`.
/// - Uses `ollama rm <tag>` for Ollama tags so manifests and blobs stay consistent; uses `remove_file` (never
///   `remove_dir_all`) for standalone weight files.
pub fn delete_slim_model(
    entry: &SlimModelEntry,
    allowed_roots: &[PathBuf],
    s: &Snapshot,
) -> Result<u64, String> {
    if !entry.loaded_by.is_empty() {
        return Err(format!(
            "refusing to delete '{}': currently loaded by {}",
            entry.name,
            entry.loaded_by.join(", ")
        ));
    }
    let canon_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();

    let real = PathBuf::from(&entry.real_path);
    let canon_target = std::fs::canonicalize(&real).unwrap_or_else(|_| real.clone());
    if !canon_roots.iter().any(|r| canon_target.starts_with(r)) {
        return Err(format!(
            "refusing to delete '{}' outside configured model folders",
            canon_target.display()
        ));
    }

    // Re-check live snapshot right before deletion.
    let mut live_open = HashSet::new();
    for ms in &s.model_servers {
        for m in &ms.models {
            if let Some(f) = &m.file {
                live_open.insert(std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)));
            }
        }
    }
    for p in &s.processes {
        for f in &p.model_files {
            live_open.insert(std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)));
        }
    }
    if live_open.contains(&canon_target) {
        return Err(format!(
            "refusing to delete '{}': file is currently open by a running process",
            entry.name
        ));
    }

    if entry.source == ModelSource::Ollama {
        if !entry.name.contains(':')
            || entry.name.starts_with('-')
            || entry.name.chars().any(char::is_whitespace)
        {
            return Err(format!(
                "refusing to delete raw Ollama blob '{}' without a valid model:tag manifest",
                entry.name
            ));
        }
        let out = std::process::Command::new("ollama")
            .args(["rm", &entry.name])
            .output()
            .map_err(|e| format!("ollama rm: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        return Ok(entry.size);
    }

    let path = PathBuf::from(&entry.path);
    let path_meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if path_meta.file_type().is_symlink() && path != canon_target {
        let real_meta = std::fs::symlink_metadata(&canon_target)
            .map_err(|e| format!("{}: {e}", canon_target.display()))?;
        if !real_meta.is_file() {
            return Err(format!("'{}' is not a regular file", canon_target.display()));
        }
        let freed = real_meta.len();
        std::fs::remove_file(&path).map_err(|e| format!("remove symlink {}: {e}", path.display()))?;
        std::fs::remove_file(&canon_target).map_err(|e| format!("remove {}: {e}", canon_target.display()))?;
        return Ok(freed);
    }

    if !path_meta.is_file() {
        return Err(format!(
            "refusing to delete non-regular file '{}'",
            path.display()
        ));
    }
    let freed = path_meta.len();
    std::fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_index::DuplicateSet;
    use oomtop_core::Measured;

    #[test]
    fn prefers_managed_or_loaded_keeper_and_flags_cold_and_oversized_models() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let f_ollama = root.join("ollama_qwen.gguf");
        let f_copy = root.join("downloads_qwen_copy.gguf");
        let f_cold = root.join("old_big_f16.safetensors");
        for p in [&f_ollama, &f_copy, &f_cold] {
            std::fs::write(p, vec![0u8; 1024]).unwrap();
        }

        let now_ms = 100 * DAY_MS;
        let idx = ModelIndex {
            folders: vec![root.display().to_string()],
            total_bytes: 58 * GIB,
            duplicate_bytes: 8 * GIB,
            duplicates: vec![DuplicateSet {
                size: 8 * GIB,
                hash: "deadbeef".into(),
                paths: vec![f_ollama.display().to_string(), f_copy.display().to_string()],
                reclaimable: 8 * GIB,
            }],
            files: vec![
                ModelFile {
                    path: f_cold.display().to_string(),
                    real_path: f_cold.display().to_string(),
                    name: "Llama-70B-F16.safetensors".into(),
                    size: 42 * GIB,
                    format: ModelFormat::Safetensors,
                    source: ModelSource::Folder,
                    modified_ms: Some(now_ms - 45 * DAY_MS),
                    accessed_ms: Some(now_ms - 45 * DAY_MS),
                    ..Default::default()
                },
                ModelFile {
                    path: f_ollama.display().to_string(),
                    real_path: f_ollama.display().to_string(),
                    name: "qwen3:8b".into(),
                    size: 8 * GIB,
                    format: ModelFormat::OllamaBlob,
                    source: ModelSource::Ollama,
                    modified_ms: Some(now_ms - 5 * DAY_MS),
                    duplicate_set: Some(0),
                    ..Default::default()
                },
                ModelFile {
                    path: f_copy.display().to_string(),
                    real_path: f_copy.display().to_string(),
                    name: "downloads_qwen_copy.gguf".into(),
                    size: 8 * GIB,
                    format: ModelFormat::Gguf,
                    source: ModelSource::Folder,
                    modified_ms: Some(now_ms - 2 * DAY_MS),
                    duplicate_set: Some(0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let snap = Snapshot {
            taken_at_ms: now_ms,
            ..Default::default()
        };
        let hr = Headroom {
            available_now: Measured::exact(18 * GIB, "test"),
            headroom: Some(16 * GIB as i64),
            total: Some(24 * GIB),
            unified_memory: true,
            ..Default::default()
        };

        let rep = analyze_models_slim(&idx, &snap, &hr, 30);
        assert_eq!(rep.duplicate_reclaimable, 8 * GIB);
        assert_eq!(rep.cold_reclaimable, 42 * GIB);
        // Ollama copy was chosen as keeper; loose folder copy is the safe duplicate extra!
        let copy_entry = rep
            .entries
            .iter()
            .find(|e| e.name == "downloads_qwen_copy.gguf")
            .unwrap();
        assert!(copy_entry.safe_to_delete);
        assert!(matches!(
            copy_entry.slim_reason,
            Some(SlimReason::DuplicateExtra { .. })
        ));

        let cold_entry = rep
            .entries
            .iter()
            .find(|e| e.name == "Llama-70B-F16.safetensors")
            .unwrap();
        assert!(cold_entry.safe_to_delete);
        match &cold_entry.fit {
            ModelFitVerdict::TooLarge { recommendation, .. } => {
                assert!(recommendation.contains("Q4_K_M"), "{recommendation}");
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }

        // Safe delete removes the loose duplicate and refuses outside allowed_roots.
        assert!(delete_slim_model(copy_entry, &[PathBuf::from("/some/other/dir")], &snap).is_err());
        let freed = delete_slim_model(copy_entry, &[root.to_path_buf()], &snap).unwrap();
        assert_eq!(freed, 1024);
        assert!(!f_copy.exists());
        assert!(f_ollama.exists());
    }
}
