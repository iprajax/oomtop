//! Default command: the TUI (SPEC §12.1, UX). Falls back to the plain summary for `--plain`, `TERM=dumb`
//! and non-TTY stdout (handled inside `oomtop_tui::run`).

use super::Ctx;
use crate::actuator::SignalActuator;
use anyhow::Result;
use oomtop_adapters::junk::{clean_junk, scan_junk, JunkCategory, JunkOptions, JunkScanReport};
use oomtop_adapters::model_index::{mark_loaded, IndexOptions, ModelFormat};
use oomtop_adapters::slimmer::{
    analyze_models_slim, delete_slim_model, ModelFitVerdict, SlimModelEntry, SlimReason,
};
use oomtop_adapters::startup::{scan_startup, toggle_startup, StartupScope};
use oomtop_adapters::vm_shrink::{analyze_vm_shrink, execute_vm_shrink};
use oomtop_adapters::HostEnv;
use oomtop_config::keymap::load_keymap;
use oomtop_config::theme::{load_theme_for, none_theme, terminal_theme, Variant};
use oomtop_core::actions::Actuator;
use oomtop_core::clean::CleanScope;
use oomtop_core::headroom::{compute, HeadroomConfig};
use oomtop_core::provider::SnapshotProvider;
use oomtop_core::units::{format_bytes, UnitSystem};
use oomtop_core::Snapshot;
use oomtop_tui::toolkit::{DiskCleanItem, HostToolkit, SlimModelRow, StartupRow, ToolkitData, VmCleanItem};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct CliToolkit {
    env: HostEnv,
    model_folders: Vec<String>,
    allowed_model_roots: Vec<PathBuf>,
    headroom_cfg: HeadroomConfig,
    units: UnitSystem,
    decimals: usize,
    doctor_lines: Vec<String>,
    last_junk: Option<JunkScanReport>,
    last_slim_entries: Vec<SlimModelEntry>,
    cached_disk: Vec<DiskCleanItem>,
    cached_slim: Vec<SlimModelRow>,
    cached_slim_reclaimable: u64,
    cached_startup: Vec<StartupRow>,
    guard_enabled: bool,
    guard_auto_unload: bool,
    guard_last_alert: Option<String>,
    guard_last_notified: Option<Instant>,
}

impl CliToolkit {
    fn new(ctx: &Ctx, rule_warnings: Vec<String>) -> Self {
        let env = HostEnv::from_env();
        let cfg = ctx.config();
        let model_folders = cfg.models.folders.clone();
        let allowed_model_roots = IndexOptions::new(&env, &model_folders).folders;
        let paths = ctx.paths();
        let mut doctor_lines = vec![
            format!("config: {}", paths.config_toml.display()),
            format!("state:  {}", oomtop_state::default_path().display()),
        ];
        for w in rule_warnings {
            doctor_lines.push(format!("rule warning: {w}"));
        }
        CliToolkit {
            env,
            model_folders,
            allowed_model_roots,
            headroom_cfg: cfg.headroom_config(),
            units: ctx.units(),
            decimals: cfg.format.decimals as usize,
            doctor_lines,
            last_junk: None,
            last_slim_entries: Vec::new(),
            cached_disk: Vec::new(),
            cached_slim: Vec::new(),
            cached_slim_reclaimable: 0,
            cached_startup: Vec::new(),
            guard_enabled: false,
            guard_auto_unload: false,
            guard_last_alert: None,
            guard_last_notified: None,
        }
    }

    fn fmt_b(&self, b: u64) -> String {
        format_bytes(b, self.units, self.decimals)
    }
}

impl HostToolkit for CliToolkit {
    fn refresh(&mut self, s: &Snapshot, full_scan: bool, aggressive: bool) -> ToolkitData {
        if full_scan || self.last_junk.is_none() {
            let scope = if aggressive {
                CleanScope::Aggressive
            } else {
                CleanScope::Safe
            };
            let rep = scan_junk(
                &self.env,
                &JunkOptions {
                    scope,
                    budget: Duration::from_millis(800),
                    ..JunkOptions::default()
                },
            );
            self.cached_disk = rep
                .buckets
                .iter()
                .map(|b| DiskCleanItem {
                    id: b.id.clone(),
                    label: b.label.clone(),
                    category: match b.category {
                        JunkCategory::IncompleteModels => "partial".into(),
                        JunkCategory::PackageCaches => "pkg-cache".into(),
                        JunkCategory::StaleTemp => "temp".into(),
                        JunkCategory::CrashAndLogs => "crash".into(),
                        JunkCategory::BuildCaches => "build".into(),
                    },
                    path: b.display_path.clone(),
                    bytes: b.bytes,
                    files: b.file_count,
                    safe_default: b.category != JunkCategory::BuildCaches,
                    reason: format!("{} ({})", b.safety_note, b.display_path),
                })
                .collect();
            self.last_junk = Some(rep);

            let startup = scan_startup(s, &self.env);
            self.cached_startup = startup
                .into_iter()
                .map(|st| StartupRow {
                    id: st.id,
                    label: st.label,
                    kind_title: st.kind.title().to_string(),
                    user_scope: st.scope == StartupScope::User,
                    enabled: st.enabled,
                    keep_alive: st.keep_alive,
                    broken_target: st.broken_target,
                    user_toggleable: st.user_toggleable,
                    live_bytes: st.live_bytes,
                    duty_pct: st.duty_pct,
                })
                .collect();

            let mut idx = super::models::build_index(&self.model_folders, true);
            mark_loaded(&mut idx, s);
            let hr = compute(s, &self.headroom_cfg);
            let slim = analyze_models_slim(&idx, s, &hr, 30);
            self.cached_slim_reclaimable = slim.total_slim_reclaimable;
            self.cached_slim = slim
                .entries
                .iter()
                .map(|e| {
                    let tag = match &e.slim_reason {
                        Some(SlimReason::DuplicateExtra { .. }) => "[DUP]".into(),
                        Some(SlimReason::ColdUnused { idle_days }) => format!("[COLD {idle_days}d]"),
                        None if !e.loaded_by.is_empty() => "[LOADED]".into(),
                        None => "[KEEP]".into(),
                    };
                    let fit_summary = match &e.fit {
                        ModelFitVerdict::FitsNow { max_ctx, .. } => {
                            format!("fits now (up to {}k ctx)", max_ctx / 1024)
                        }
                        ModelFitVerdict::FitsAfterReclaim { reclaim_bytes, .. } => {
                            format!("fits after reclaiming {}", self.fmt_b(*reclaim_bytes))
                        }
                        ModelFitVerdict::TooLarge {
                            shortfall,
                            recommendation,
                            ..
                        } => format!("short {} · {}", self.fmt_b(*shortfall), recommendation),
                    };
                    let format_s = match e.format {
                        ModelFormat::Gguf => "gguf",
                        ModelFormat::Safetensors => "safetensors",
                        ModelFormat::OllamaBlob => "ollama",
                        ModelFormat::Pytorch => "pytorch",
                        ModelFormat::Onnx => "onnx",
                        ModelFormat::Numpy => "numpy",
                        ModelFormat::Other => "other",
                    };
                    SlimModelRow {
                        id: e.path.clone(),
                        name: e.name.clone(),
                        path: e.path.clone(),
                        format: format_s.into(),
                        size: e.size,
                        loaded: !e.loaded_by.is_empty(),
                        tag,
                        fit_summary,
                        safe_to_delete: e.safe_to_delete,
                    }
                })
                .collect();
            self.last_slim_entries = slim.entries;
        }

        let vm_items: Vec<VmCleanItem> = analyze_vm_shrink(s)
            .into_iter()
            .map(|v| VmCleanItem {
                action_id: v.action_id,
                label: v.label,
                host_footprint: v.host_footprint,
                slack_bytes: v.slack_bytes,
                running_containers: v.running_containers,
                idle: v.idle,
                command_preview: v.command_preview,
                reason: v.reason,
            })
            .collect();

        let now_ms = if s.taken_at_ms > 0 {
            s.taken_at_ms
        } else {
            oomtop_collect::now_ms()
        };
        let (reservations, flight) = match oomtop_state::StateDb::open_default() {
            Ok(db) => (
                db.active_reservations(now_ms).unwrap_or_default(),
                db.analyze_flight(s).unwrap_or_default(),
            ),
            Err(_) => (Vec::new(), Default::default()),
        };

        ToolkitData {
            populated: true,
            disk_items: self.cached_disk.clone(),
            vm_items,
            startup_items: self.cached_startup.clone(),
            slim_models: self.cached_slim.clone(),
            slim_reclaimable: self.cached_slim_reclaimable,
            reservations,
            flight,
            doctor_lines: self.doctor_lines.clone(),
            guard_enabled: self.guard_enabled,
            guard_auto_unload: self.guard_auto_unload,
            guard_last_alert: self.guard_last_alert.clone(),
        }
    }

    fn clean_disk(&mut self, ids: &[String], aggressive: bool) -> Result<(u64, usize, String), String> {
        let scope = if aggressive {
            CleanScope::Aggressive
        } else {
            CleanScope::Safe
        };
        let scan = match self.last_junk.take() {
            Some(r) => r,
            None => scan_junk(
                &self.env,
                &JunkOptions {
                    scope,
                    ..JunkOptions::default()
                },
            ),
        };
        let selected_buckets = scan.buckets.into_iter().filter(|b| ids.contains(&b.id)).collect();
        let sub = JunkScanReport {
            buckets: selected_buckets,
            ..Default::default()
        };
        let out = clean_junk(&sub);
        let mut db_freed = 0u64;
        if let Ok(mut db) = oomtop_state::StateDb::open_default() {
            db_freed = db.compact(oomtop_collect::now_ms()).unwrap_or(0);
        }
        let total = out.freed_bytes.saturating_add(db_freed);
        Ok((
            total,
            out.deleted_files,
            format!(
                "freed {} across {} cache files",
                self.fmt_b(total),
                out.deleted_files
            ),
        ))
    }

    fn shrink_vms(&mut self, action_ids: &[String]) -> Result<String, String> {
        let mut ok = Vec::new();
        let mut errs = Vec::new();
        for id in action_ids {
            match execute_vm_shrink(id) {
                Ok(m) => ok.push(m),
                Err(e) => errs.push(e),
            }
        }
        if ok.is_empty() && !errs.is_empty() {
            Err(errs.join("; "))
        } else if errs.is_empty() {
            Ok(ok.join(", "))
        } else {
            Ok(format!("{} (errors: {})", ok.join(", "), errs.join("; ")))
        }
    }

    fn toggle_startup(&mut self, id: &str, enable: bool, s: &Snapshot) -> Result<String, String> {
        let entries = scan_startup(s, &self.env);
        let res = toggle_startup(&entries, id, enable, &self.env)?;
        let updated = scan_startup(s, &self.env);
        self.cached_startup = updated
            .into_iter()
            .map(|st| StartupRow {
                id: st.id,
                label: st.label,
                kind_title: st.kind.title().to_string(),
                user_scope: st.scope == StartupScope::User,
                enabled: st.enabled,
                keep_alive: st.keep_alive,
                broken_target: st.broken_target,
                user_toggleable: st.user_toggleable,
                live_bytes: st.live_bytes,
                duty_pct: st.duty_pct,
            })
            .collect();
        Ok(res)
    }

    fn delete_model(&mut self, id: &str, s: &Snapshot) -> Result<String, String> {
        let entry = self
            .last_slim_entries
            .iter()
            .find(|e| e.path == id)
            .cloned()
            .ok_or_else(|| format!("model '{id}' not found in slim index"))?;
        let freed = delete_slim_model(&entry, &self.allowed_model_roots, s)?;
        Ok(format!("deleted '{}' (freed {})", entry.name, self.fmt_b(freed)))
    }

    fn reserve_memory(
        &mut self,
        owner: &str,
        bytes: u64,
        gpu_bytes: u64,
        ttl_s: u64,
        note: &str,
    ) -> Result<String, String> {
        let mut db = oomtop_state::StateDb::open_default().map_err(|e| e.to_string())?;
        let r = db
            .reserve_memory(owner, bytes, gpu_bytes, ttl_s, note, oomtop_collect::now_ms())
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "reserved {} ({}, {}s TTL)",
            self.fmt_b(r.bytes.max(r.gpu_bytes)),
            r.id,
            ttl_s
        ))
    }

    fn release_reservation(&mut self, id_or_all: &str) -> Result<String, String> {
        let mut db = oomtop_state::StateDb::open_default().map_err(|e| e.to_string())?;
        let n = db.release_reservation(id_or_all).map_err(|e| e.to_string())?;
        Ok(format!("released {n} reservation(s)"))
    }

    fn set_guard(&mut self, enabled: bool, auto_unload: bool) {
        self.guard_enabled = enabled;
        self.guard_auto_unload = auto_unload;
    }

    fn tick_guard(&mut self, s: &Snapshot) -> Option<String> {
        if !self.guard_enabled {
            return None;
        }
        let chk = super::guard::evaluate_guard(
            s,
            &self.headroom_cfg,
            self.units,
            180,
            self.guard_auto_unload,
            true,
        );
        if !chk.triggered {
            return None;
        }
        self.guard_last_alert = Some(chk.message.clone());
        let cooldown_ok = self
            .guard_last_notified
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
        if cooldown_ok {
            let _ = super::guard::send_desktop_notification(&chk.title, &chk.message);
            self.guard_last_notified = Some(Instant::now());
            return Some(format!("Guard alert: {}", chk.message));
        }
        None
    }
}

pub fn run(ctx: &Ctx) -> Result<i32> {
    let cfg = ctx.config();
    let paths = ctx.paths();
    // Light/dark only matters for truecolor themes; `terminal` inherits the terminal's own palette.
    let name = cfg.appearance.theme.as_str();
    // One terminal probe (OSC 11 background) shared by the first theme load and later reloads/previews. It
    // runs on a helper thread while the first sample is taken: a terminal that never answers costs its 200 ms
    // cap once, in parallel, not before sampling (first frame < 300 ms, SPEC §14).
    let probe_thread = if ctx.global.plain {
        None
    } else {
        std::thread::Builder::new()
            .name("oomtop-termprobe".into())
            .spawn(crate::termprobe::probe)
            .ok()
    };
    let mut engine = ctx.engine(false)?;
    // First sample fills the protect context; CPU % arrives with the second sample (SPEC §6.2).
    let first = engine.snapshot();
    let probe = probe_thread.and_then(|h| h.join().ok()).flatten();
    let background = probe.as_ref().and_then(|p| p.background);
    // The probe asked `CSI ? u` with a 200 ms cap; its answer (or the lack of one) replaces crossterm's own
    // query, which waits up to 2 s for DA1 on terminals that never answer.
    let kitty_keyboard = probe.as_ref().map(|p| p.kitty_keyboard.is_some());
    // No DA1 within the cap: the answers may still come (slow SSH) — the TUI drops them instead of reading
    // them as keys.
    let late_replies = probe.as_ref().is_some_and(|p| !p.da1);
    let variant = if name == "terminal" || name == "none" || ctx.global.plain {
        Variant::Dark
    } else {
        super::theme::resolve_variant_with(ctx, None, background)
    };
    let theme = load_theme_for(name, Some(&paths.themes), variant).unwrap_or_else(|e| {
        eprintln!("oomtop: theme: {e}; using terminal");
        terminal_theme()
    });
    let theme = if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        none_theme()
    } else {
        theme
    };
    let keymap_file = paths.keymap.is_file().then_some(paths.keymap.as_path());
    let (keymap, kerrs) = load_keymap(&cfg.keys.preset, keymap_file);
    for e in kerrs {
        eprintln!("oomtop: keymap: {e}");
    }
    let protect = engine.protect.clone();
    let rule_warnings = engine.rule_warnings(&cfg.privacy.marker_allowlist);
    let toolkit: Option<Box<dyn HostToolkit>> = if engine.is_live() && !ctx.global.plain {
        Some(Box::new(CliToolkit::new(ctx, rule_warnings)))
    } else {
        None
    };
    let actuator: Option<Box<dyn Actuator>> = if engine.is_live() {
        let mut a = SignalActuator::new();
        a.register_gentle(&first);
        Some(Box::new(a))
    } else {
        None // replay: nothing on this machine to act on
    };
    let state = if ctx.no_learn { None } else { ctx.state() };
    // Model files on disk (Models view): indexed on a helper thread so the first frame never waits for it.
    let disk_models = if ctx.replaying() {
        None
    } else {
        let folders = cfg.models.folders.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("oomtop-model-index".into())
            .spawn(move || {
                let idx = super::models::build_index(&folders, true);
                let _ = tx.send(super::models::disk_models(&idx));
            });
        spawned.ok().map(|_| rx)
    };
    let extras = oomtop_tui::TuiExtras {
        loaded: Some(ctx.loaded.clone()),
        load_options: Some(ctx.opts.clone()),
        paths: Some(paths.clone()),
        watch: true,
        background,
        disk_models,
        kitty_keyboard,
        late_replies,
        toolkit,
    };
    oomtop_tui::run_with(
        oomtop_tui::TuiOptions {
            provider: Box::new(engine),
            actuator,
            config: cfg.clone(),
            theme,
            keymap,
            state,
            protect,
            plain: ctx.global.plain,
            ascii: ctx.global.ascii,
            no_learn: ctx.no_learn,
        },
        extras,
    )?;
    Ok(0)
}
