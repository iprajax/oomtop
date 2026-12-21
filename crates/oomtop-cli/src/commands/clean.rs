//! `oomtop clean` — CCleaner-style "Smart Clean" (Analyze → Confirm → Clean) for RAM, orphan processes,
//! abandoned local servers, idle model weights, build daemons, and unwanted developer / AI disk caches.
//!
//! Safety rules:
//! 1. **Analyze first**: `--dry-run` (or `--analyze`) leaves zero trace. Without `--yes`, the full
//!    categorized RAM + Disk plan is printed and requires an interactive `[y/N]` confirmation.
//! 2. **Honest RAM reduction**: never uses fake RAM-allocation thrashing. Frees real memory by unloading
//!    model weights via server APIs (`keep_alive: 0`, `lms unload`) and stopping orphan processes,
//!    abandoned 0-client servers, deleted-cwd processes, suspended jobs, and idle build daemons — all
//!    guarded by `ProtectContext` and `(pid, start_time)` re-verification.
//! 3. **Safe disk cleaning**: delegates to [`oomtop_adapters::junk`], which uses `symlink_metadata` (never
//!    follows or deletes symlinks, never calls `remove_dir_all`) and re-verifies freshness cutoffs right
//!    before unlinking each regular cache file.
//! 4. **Replay-safe**: `--replay` analyzes the recorded snapshot's RAM sweep and skips live host disk scans
//!    and signals.

use super::{confirm, err_out, json_pretty, out, Ctx};
use crate::actuator::SignalActuator;
use crate::engine::Engine;
use crate::CleanArgs;
use anyhow::{bail, Result};
use oomtop_adapters::junk::{clean_junk, scan_junk, JunkCleanOutcome, JunkOptions, JunkScanReport};
use oomtop_adapters::HostEnv;
use oomtop_core::actions::{plan_group, ActionKind, ActionOutcome, ActionPlan, Actuator};
use oomtop_core::clean::{analyze_ram, CleanScope, RamCleanAnalysis, RamCleanItem};
use oomtop_core::provider::SnapshotProvider;
use serde::Serialize;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
struct PlannedRamRow {
    #[serde(flatten)]
    item: RamCleanItem,
    /// "graceful" | "sigterm"
    action: &'static str,
    detail: String,
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn say(json: bool, text: &str) {
    if json {
        err_out(text);
    } else {
        out(text);
    }
}

fn wait_for_exit(plan: &ActionPlan, wait: Duration) -> Vec<usize> {
    let start = Instant::now();
    let deadline = start
        .checked_add(wait)
        .unwrap_or_else(|| start + Duration::from_secs(86_400));
    loop {
        let alive: Vec<usize> = plan
            .targets
            .iter()
            .enumerate()
            .filter(|(_, t)| t.kind == ActionKind::Terminate && oomtop_collect::signal::is_alive(t.root))
            .map(|(i, _)| i)
            .collect();
        if alive.is_empty() || Instant::now() >= deadline {
            return alive;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn prune_exited_containers(engines: &[String]) -> Vec<String> {
    let mut notes = Vec::new();
    for cli in ["docker", "podman"] {
        if !engines.iter().any(|e| e.contains(cli) || cli == "docker") {
            continue;
        }
        let Ok(mut child) = Command::new(cli)
            .args(["container", "prune", "-f"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let done = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st.success()),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        if done == Some(true) {
            notes.push(format!("{cli}: pruned exited containers"));
        }
    }
    notes
}

#[allow(clippy::too_many_arguments)]
fn format_analyze_report(
    ctx: &Ctx,
    scope: CleanScope,
    do_ram: bool,
    do_disk: bool,
    ram: &RamCleanAnalysis,
    ram_rows: &[PlannedRamRow],
    disk: &JunkScanReport,
    stale_containers: usize,
    prune_containers: bool,
) -> String {
    let mut o = String::new();
    let scope_tag = match scope {
        CleanScope::Safe => "safe sweep",
        CleanScope::Aggressive => "aggressive sweep",
    };

    if ram_rows.is_empty() && disk.buckets.is_empty() && !(prune_containers && stale_containers > 0) {
        o.push_str(&format!(
            "Smart Clean ({scope_tag}): already clean — no orphan processes, abandoned servers, idle daemons or stale caches found.\n"
        ));
        if stale_containers > 0 {
            o.push_str(&format!(
                "  Tip: {stale_containers} exited container(s) found (pass `--containers` to prune them).\n"
            ));
        }
        return o;
    }

    // Headline summary banner
    let mut parts = Vec::new();
    if do_ram && !ram_rows.is_empty() {
        parts.push(format!(
            "≈{} RAM ({} process group{})",
            ctx.fmt(ram.total_ram_gain),
            ram_rows.len(),
            if ram_rows.len() == 1 { "" } else { "s" }
        ));
    }
    if do_disk && disk.total_bytes > 0 {
        parts.push(format!(
            "{} Disk ({} cache file{})",
            ctx.fmt(disk.total_bytes),
            disk.total_files,
            if disk.total_files == 1 { "" } else { "s" }
        ));
    }
    if prune_containers && stale_containers > 0 {
        parts.push(format!(
            "{stale_containers} exited container{}",
            if stale_containers == 1 { "" } else { "s" }
        ));
    }
    o.push_str(&format!(
        "Smart Clean ({scope_tag}) — recoverable: {}\n",
        parts.join(" + ")
    ));

    if do_ram {
        o.push('\n');
        if ram_rows.is_empty() {
            o.push_str("RAM & Processes: clean (nothing idle, orphaned or abandoned)\n");
        } else {
            o.push_str(&format!(
                "RAM & Unwanted Processes — ≈{} across {} category(s)\n",
                ctx.fmt(ram.total_ram_gain),
                ram.categories.len()
            ));
            for cat in &ram.categories {
                o.push_str(&format!(
                    "  [{}] {} ({} · ≈{})\n",
                    cat.category.as_str(),
                    cat.title,
                    cat.count,
                    ctx.fmt(cat.gain)
                ));
                for r in ram_rows.iter().filter(|r| r.item.category == cat.category) {
                    let swap = r
                        .item
                        .swap_gain
                        .filter(|&b| b > 0)
                        .map(|b| format!(" (+{} swap)", ctx.fmt(b)))
                        .unwrap_or_default();
                    o.push_str(&format!(
                        "    • {:<26} ≈{:>9}{swap}  {} · {}\n",
                        truncate(&r.item.label, 26),
                        ctx.fmt(r.item.gain),
                        r.detail,
                        truncate(&r.item.reason, 48)
                    ));
                }
            }
        }
    }

    if do_disk {
        o.push('\n');
        if ctx.replaying() {
            o.push_str("Unwanted Caches & Disk Junk: skipped in --replay mode\n");
        } else if disk.buckets.is_empty() {
            o.push_str("Unwanted Caches & Disk Junk: clean (no stale caches or partial downloads)\n");
        } else {
            o.push_str(&format!(
                "Unwanted Caches & Disk Junk — {} across {} location(s)\n",
                ctx.fmt(disk.total_bytes),
                disk.buckets.len()
            ));
            for b in &disk.buckets {
                o.push_str(&format!(
                    "  • {:<32} {:>9} ({:>4} file{})  {}\n      {}\n",
                    truncate(&b.label, 32),
                    ctx.fmt(b.bytes),
                    b.file_count,
                    if b.file_count == 1 { " " } else { "s" },
                    b.display_path,
                    b.safety_note
                ));
            }
            if disk.truncated {
                o.push_str(
                    "  (large cache bucket capped for speed; run again after cleaning for any remaining tail files)\n",
                );
            }
        }
    }

    if stale_containers > 0 {
        if prune_containers {
            o.push_str(&format!(
                "\nContainers: will prune {stale_containers} exited container(s).\n"
            ));
        } else {
            o.push_str(&format!(
                "\nTip: {stale_containers} exited container(s) found — add `--containers` to prune them too.\n"
            ));
        }
    }
    if scope == CleanScope::Safe {
        o.push_str(
            "Tip: pass `--aggressive` to also include stale >12h agent sessions, duplicate project instances and >14d build caches.\n",
        );
    }

    o
}

pub fn run(ctx: &Ctx, a: CleanArgs) -> Result<i32> {
    let (do_ram, do_disk) = match (a.ram, a.disk) {
        (true, false) => (true, false),
        (false, true) => (false, true),
        _ => (true, true),
    };
    let scope = if a.aggressive {
        CleanScope::Aggressive
    } else {
        CleanScope::Safe
    };

    let mut e = if a.dry_run {
        ctx.engine_read_only(true)?
    } else {
        ctx.engine(true)?
    };
    let s = e.snapshot();
    let mut actuator = SignalActuator::new();
    actuator.register_gentle(&s);

    let mut protect = e.protect.clone();
    if protect.caller_group.is_none() {
        protect.caller_group = Engine::self_group(&s);
    }

    let ram = if do_ram {
        analyze_ram(&s, &protect, scope)
    } else {
        RamCleanAnalysis {
            scope,
            ..Default::default()
        }
    };

    let mut plan = ActionPlan::default();
    let mut ram_rows = Vec::new();
    for item in &ram.items {
        let Some(g) = s.group(&item.group_id) else {
            continue;
        };
        let gentle = actuator.gentle_for(&g.id);
        let kind = if gentle.is_empty() {
            ActionKind::Terminate
        } else {
            ActionKind::Graceful
        };
        let Ok(mut target) = plan_group(g, kind, &protect) else {
            continue;
        };
        target.expected_gain = Some(item.gain);
        let detail = if kind == ActionKind::Graceful {
            let desc: Vec<String> = gentle.iter().map(|ga| ga.describe()).collect();
            let joined = desc.join("; ");
            target.graceful = Some(joined.clone());
            joined
        } else {
            format!("SIGTERM pid {}", target.root.pid)
        };
        ram_rows.push(PlannedRamRow {
            item: item.clone(),
            action: if kind == ActionKind::Graceful {
                "graceful"
            } else {
                "sigterm"
            },
            detail,
        });
        plan.targets.push(target);
    }

    let disk = if do_disk && !ctx.replaying() {
        scan_junk(
            &HostEnv::from_env(),
            &JunkOptions {
                scope,
                ..Default::default()
            },
        )
    } else {
        JunkScanReport::default()
    };

    let stale_containers = s.isolation.stale_containers.len();
    let container_engines: Vec<String> = s
        .isolation
        .stale_containers
        .iter()
        .map(|c| c.engine.clone())
        .collect();
    let has_container_work = a.containers && stale_containers > 0 && !ctx.replaying();
    let nothing_to_do = plan.targets.is_empty() && disk.buckets.is_empty() && !has_container_work;

    let make_doc = |status: &str, extra: serde_json::Value| -> serde_json::Value {
        let mut v = serde_json::json!({
            "schema_version": oomtop_core::SCHEMA_VERSION,
            "as_of_ms": s.taken_at_ms,
            "dry_run": a.dry_run,
            "scope": scope,
            "status": status,
            "estimated_ram_bytes": ram.total_ram_gain,
            "estimated_swap_bytes": ram.total_swap_gain,
            "estimated_gpu_bytes": ram.total_gpu_gain,
            "estimated_disk_bytes": disk.total_bytes,
            "ram_categories": ram.categories,
            "ram_targets": ram_rows,
            "disk_categories": disk.categories,
            "disk_buckets": disk.buckets,
            "stale_containers": stale_containers,
        });
        if let (Some(obj), serde_json::Value::Object(m)) = (v.as_object_mut(), extra) {
            obj.extend(m);
        }
        v
    };

    let report_txt = format_analyze_report(
        ctx,
        scope,
        do_ram,
        do_disk,
        &ram,
        &ram_rows,
        &disk,
        stale_containers,
        a.containers,
    );

    if a.dry_run || nothing_to_do {
        let st = if a.dry_run { "dry_run" } else { "nothing_to_do" };
        if a.json {
            out(&json_pretty(&make_doc(st, serde_json::Value::Null))?);
        } else {
            out(&report_txt);
        }
        return Ok(0);
    }

    say(a.json, &report_txt);
    if !a.yes {
        let mut ask_parts = Vec::new();
        if !plan.targets.is_empty() {
            ask_parts.push(format!(
                "stop/unload {} RAM group(s) (≈{})",
                plan.targets.len(),
                ctx.fmt(ram.total_ram_gain)
            ));
        }
        if disk.total_bytes > 0 {
            ask_parts.push(format!(
                "delete {} cache file(s) ({})",
                disk.total_files,
                ctx.fmt(disk.total_bytes)
            ));
        }
        if has_container_work {
            ask_parts.push(format!("prune {stale_containers} exited container(s)"));
        }
        let question = format!("\nProceed with Smart Clean: {}?", ask_parts.join(" + "));
        match confirm(&question)? {
            Some(true) => {}
            Some(false) => {
                say(a.json, "Cancelled; nothing was stopped or deleted.\n");
                if a.json {
                    out(&json_pretty(&make_doc("cancelled", serde_json::Value::Null))?);
                }
                return Ok(0);
            }
            None => {
                let msg = "refusing to run Smart Clean without confirmation: stdin is not a terminal (preview with `oomtop clean --dry-run`, then pass `--yes`)";
                if a.json {
                    out(&json_pretty(&make_doc(
                        "needs_confirmation",
                        serde_json::json!({ "message": msg }),
                    ))?);
                }
                bail!(msg);
            }
        }
    }

    if !e.is_live() {
        say(
            a.json,
            "Replay mode: plan confirmed, nothing executed on this host.\n",
        );
        if a.json {
            out(&json_pretty(&make_doc("replay", serde_json::Value::Null))?);
        }
        return Ok(0);
    }

    let started = Instant::now();
    let avail_before = s.memory.available.value;

    // 1. Execute RAM plan
    let mut ram_outcomes: Vec<ActionOutcome> = Vec::new();
    let mut still_running: Vec<String> = Vec::new();
    if !plan.targets.is_empty() {
        plan.confirmed = true;
        ram_outcomes = actuator.execute(&plan);
        for o in &ram_outcomes {
            say(
                a.json,
                &format!(
                    "  [ram] {}: {}{}\n",
                    o.target.label,
                    if o.ok { "" } else { "failed: " },
                    o.message
                ),
            );
        }
        let mut sent = plan.clone();
        sent.targets = ram_outcomes
            .iter()
            .filter(|o| o.ok)
            .map(|o| o.target.clone())
            .collect();
        let survivors = wait_for_exit(&sent, a.wait);
        for idx in survivors {
            still_running.push(sent.targets[idx].group_id.clone());
        }
    }

    // 2. Execute Disk & Cache clean + State DB compaction
    let mut disk_outcome = JunkCleanOutcome::default();
    let mut state_compacted_bytes = 0u64;
    if do_disk {
        if !disk.buckets.is_empty() {
            disk_outcome = clean_junk(&disk);
            say(
                a.json,
                &format!(
                    "  [disk] removed {} cache file(s), freed {}\n",
                    disk_outcome.deleted_files,
                    ctx.fmt(disk_outcome.freed_bytes)
                ),
            );
            for err in &disk_outcome.errors {
                say(a.json, &format!("  [disk] note: {err}\n"));
            }
        }
        if let Some(mut db) = ctx.state() {
            if let Ok(saved) = db.compact(s.taken_at_ms) {
                state_compacted_bytes = saved;
                if saved >= 64 * 1024 {
                    say(
                        a.json,
                        &format!("  [disk] compacted oomtop state.db, freed {}\n", ctx.fmt(saved)),
                    );
                }
            }
        }
    }

    // 3. Optional exited container prune
    let container_notes = if has_container_work {
        let notes = prune_exited_containers(&container_engines);
        for n in &notes {
            say(a.json, &format!("  [containers] {n}\n"));
        }
        notes
    } else {
        Vec::new()
    };

    // 4. Re-measure live RAM to report actual Before → After delta
    let avail_after = if !plan.targets.is_empty() {
        std::thread::sleep(Duration::from_millis(400));
        e.snapshot().memory.available.value
    } else {
        avail_before
    };
    let measured_ram_freed = match (avail_before, avail_after) {
        (Some(b), Some(af)) if af > b => Some(af - b),
        _ => None,
    };
    let total_disk_freed = disk_outcome.freed_bytes.saturating_add(state_compacted_bytes);
    let elapsed_s = started.elapsed().as_secs_f64();

    let mut summary_parts = Vec::new();
    if !plan.targets.is_empty() {
        match (measured_ram_freed, avail_before, avail_after) {
            (Some(freed), Some(b), Some(af)) => summary_parts.push(format!(
                "freed {} RAM (available {} → {})",
                ctx.fmt(freed),
                ctx.fmt(b),
                ctx.fmt(af)
            )),
            _ => summary_parts.push(format!("signalled/unloaded {} RAM group(s)", plan.targets.len())),
        }
    }
    if do_disk && (total_disk_freed > 0 || disk_outcome.deleted_files > 0) {
        summary_parts.push(format!("freed {} Disk", ctx.fmt(total_disk_freed)));
    }
    if !container_notes.is_empty() {
        summary_parts.push(container_notes.join(", "));
    }
    say(
        a.json,
        &format!(
            "\nSmart Clean finished in {elapsed_s:.1}s: {}.\n",
            if summary_parts.is_empty() {
                "completed".to_string()
            } else {
                summary_parts.join(" · ")
            }
        ),
    );
    if !still_running.is_empty() {
        say(
            a.json,
            &format!(
                "  Note: {} group(s) still exiting ({}); run `oomtop reclaim` if force-stop is needed.\n",
                still_running.len(),
                still_running.join(", ")
            ),
        );
    }

    let any_ram_failed = ram_outcomes.iter().any(|o| !o.ok);
    let status = if any_ram_failed {
        "partial"
    } else if !still_running.is_empty() {
        "still_running"
    } else {
        "done"
    };

    if a.json {
        out(&json_pretty(&make_doc(
            status,
            serde_json::json!({
                "available_before": avail_before,
                "available_after": avail_after,
                "measured_ram_freed": measured_ram_freed,
                "reclaimed_disk_bytes": total_disk_freed,
                "deleted_disk_files": disk_outcome.deleted_files,
                "skipped_disk_files": disk_outcome.skipped_files,
                "state_compacted_bytes": state_compacted_bytes,
                "still_running": still_running,
                "containers": container_notes,
            }),
        ))?);
    }

    Ok(if any_ram_failed && plan.targets.len() == 1 {
        1
    } else {
        0
    })
}
