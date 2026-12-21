//! `oomtop models` (SPEC §10 "Model files on disk"): the weight files in the well-known model stores
//! (Hugging Face cache, Ollama, LM Studio, llama.cpp cache) plus `models.folders`, with size, last use,
//! duplicates and which running server or process has each one loaded. Reads directory entries and, for
//! same-size duplicate candidates only, the first and last MiB of a file — never whole weights.

use super::{json_pretty, out, Ctx};
use anyhow::Result;
use oomtop_adapters::model_index::{mark_loaded, scan, IndexOptions, ModelFormat, ModelIndex};
use oomtop_adapters::HostEnv;
use oomtop_core::provider::SnapshotProvider;
use oomtop_core::units::format_duration;

/// Builds the index for this machine (default stores + `models.folders`).
pub fn build_index(folders: &[String], hash_duplicates: bool) -> ModelIndex {
    let env = HostEnv::from_env();
    let mut opts = IndexOptions::new(&env, folders);
    opts.hash_duplicates = hash_duplicates;
    scan(&opts, &env)
}

/// The index as the TUI's "On disk" rows.
pub fn disk_models(idx: &ModelIndex) -> Vec<oomtop_tui::DiskModel> {
    idx.files
        .iter()
        .map(|f| oomtop_tui::DiskModel {
            name: f.name.clone(),
            path: f.path.clone(),
            real_path: f.real_path.clone(),
            size: f.size,
            format: format_word(f.format).to_string(),
            last_used_ms: f.accessed_ms.or(f.modified_ms),
            duplicate: f.duplicate_set.is_some(),
        })
        .collect()
}

/// `$HOME/…` → `~/…` in every path of the export (the home directory names the user).
fn tilde_paths(idx: &mut ModelIndex) {
    let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()) else {
        return;
    };
    if home.is_empty() || home == "/" {
        return;
    }
    let t = |p: &mut String| {
        if let Some(rest) = p.strip_prefix(&home) {
            *p = format!("~{rest}");
        }
    };
    idx.folders.iter_mut().for_each(t);
    for f in &mut idx.files {
        t(&mut f.path);
        t(&mut f.real_path);
    }
    for d in &mut idx.duplicates {
        d.paths.iter_mut().for_each(t);
    }
}

fn format_word(f: ModelFormat) -> &'static str {
    match f {
        ModelFormat::Gguf => "gguf",
        ModelFormat::Safetensors => "safetensors",
        ModelFormat::OllamaBlob => "ollama",
        ModelFormat::Pytorch => "pytorch",
        ModelFormat::Onnx => "onnx",
        ModelFormat::Numpy => "numpy",
        ModelFormat::Other => "other",
    }
}

pub fn run(ctx: &Ctx, json: bool, no_hash: bool, slim: bool, cold_days: u32) -> Result<i32> {
    let mut idx = build_index(&ctx.config().models.folders, !no_hash || slim);
    let snap = if !ctx.replaying() {
        let mut e = ctx.engine(false)?;
        let s = e.snapshot();
        mark_loaded(&mut idx, &s);
        Some((s, e.headroom_config()))
    } else {
        None
    };
    if slim {
        let (s, h_cfg) = snap.unwrap_or_default();
        let hr = oomtop_core::headroom::compute(&s, &h_cfg);
        let mut rep = oomtop_adapters::slimmer::analyze_models_slim(&idx, &s, &hr, cold_days);
        if json {
            if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()) {
                if !home.is_empty() && home != "/" {
                    for entry in &mut rep.entries {
                        if let Some(r) = entry.path.strip_prefix(&home) {
                            entry.path = format!("~{r}");
                        }
                        if let Some(r) = entry.real_path.strip_prefix(&home) {
                            entry.real_path = format!("~{r}");
                        }
                    }
                }
            }
            out(&json_pretty(&rep)?);
            return Ok(0);
        }
        out(&format!(
            "Model Slimmer: {} models ({} total) · slim reclaimable ≈{} (duplicates {}, cold >{}d {})\n",
            rep.total_models,
            ctx.fmt(rep.total_bytes),
            ctx.fmt(rep.total_slim_reclaimable),
            ctx.fmt(rep.duplicate_reclaimable),
            rep.cold_days_threshold,
            ctx.fmt(rep.cold_reclaimable),
        ));
        for entry in &rep.entries {
            let tag = match &entry.slim_reason {
                Some(oomtop_adapters::slimmer::SlimReason::DuplicateExtra { keeper, .. }) => {
                    format!("[DUPLICATE of {keeper}]")
                }
                Some(oomtop_adapters::slimmer::SlimReason::ColdUnused { idle_days }) => {
                    format!("[COLD {idle_days}d]")
                }
                None if !entry.loaded_by.is_empty() => {
                    format!("[LOADED by {}]", entry.loaded_by.join(","))
                }
                None => "[ACTIVE]".into(),
            };
            let fit_txt = match &entry.fit {
                oomtop_adapters::slimmer::ModelFitVerdict::FitsNow { max_ctx, .. } => {
                    format!("fits now (up to {}k ctx)", max_ctx / 1024)
                }
                oomtop_adapters::slimmer::ModelFitVerdict::FitsAfterReclaim { reclaim_bytes, .. } => {
                    format!("fits after reclaiming ≈{}", ctx.fmt(*reclaim_bytes))
                }
                oomtop_adapters::slimmer::ModelFitVerdict::TooLarge {
                    shortfall,
                    recommendation,
                    ..
                } => format!("short {} · {}", ctx.fmt(*shortfall), recommendation),
            };
            out(&format!(
                "  {:>10}  {:<11}  {}  {} · {}\n",
                ctx.fmt(entry.size),
                format_word(entry.format),
                entry.name,
                tag,
                fit_txt
            ));
        }
        return Ok(0);
    }
    if json {
        tilde_paths(&mut idx);
        out(&json_pretty(&idx)?);
        return Ok(0);
    }
    if idx.files.is_empty() {
        out(&format!(
            "No model files found in {}.\n(add folders with `oomtop config set models.folders '[\"~/models\"]'`)\n",
            if idx.folders.is_empty() {
                "the default stores".to_string()
            } else {
                idx.folders.join(", ")
            }
        ));
        return Ok(0);
    }
    let now_ms = oomtop_collect::now_ms();
    out(&format!(
        "{} model files, {} on disk{}\n",
        idx.files.len(),
        ctx.fmt(idx.total_bytes),
        if idx.duplicate_bytes > 0 {
            format!(" · duplicates waste {}", ctx.fmt(idx.duplicate_bytes))
        } else {
            String::new()
        }
    ));
    for f in &idx.files {
        let state = if !f.loaded_by.is_empty() {
            format!("loaded by {}", f.loaded_by.join(", "))
        } else {
            match f.accessed_ms.or(f.modified_ms) {
                Some(t) if t <= now_ms => {
                    format!("used {} ago", format_duration((now_ms - t) / 1000))
                }
                _ => String::new(),
            }
        };
        let dup = f
            .duplicate_set
            .map(|i| format!(" · duplicate #{}", i + 1))
            .unwrap_or_default();
        out(&format!(
            "  {:>10}  {:<11}  {}  {}{}\n",
            ctx.fmt(f.size),
            format_word(f.format),
            f.name,
            state,
            dup
        ));
    }
    for (i, d) in idx.duplicates.iter().enumerate() {
        out(&format!(
            "duplicate #{}: {} copies of {} — keeping one frees {}\n",
            i + 1,
            d.paths.len(),
            ctx.fmt(d.size),
            ctx.fmt(d.reclaimable)
        ));
    }
    if idx.truncated {
        out("note: scan stopped early (entry or time budget); results are partial\n");
    }
    for e in &idx.errors {
        out(&format!("note: {e}\n"));
    }
    Ok(0)
}
