//! Smart Clean RAM & orphan sweep analyzer ("CCleaner-style" live memory recovery).
//!
//! Pure over a [`Snapshot`] and [`ProtectContext`] (no I/O). Categorizes safely stoppable or unloadable
//! memory consumers beyond narrow build-daemon reclaim:
//! - **Orphans**: orphaned processes and leftovers of ended agent sessions (`g.orphan`, `StaleSignal::Orphaned`,
//!   or ended-session `cohorts`).
//! - **Broken processes**: idle processes whose working directory or executable file was deleted on disk.
//! - **Stopped / frozen**: forgotten `Ctrl-Z` / `SIGSTOP` processes holding RAM while suspended.
//! - **Abandoned servers**: stale, idle local servers listening on a port with zero connected clients
//!   (e.g. a forgotten 6 GiB Python/Node dev or inference script).
//! - **Idle model weights**: idle model servers (unloaded gently via API first when available).
//! - **Idle build daemons**: idle Gradle, Kotlin, Bazel, Cargo, Maven, Sbt, Nix or bundler daemons.
//! - **Stale agent sessions** (`CleanScope::Aggressive`): agent sessions idle past the staleness threshold
//!   with quiet transcripts (never the calling session).
//! - **Duplicate project instances** (`CleanScope::Aggressive`): extra idle/older duplicate instances of the
//!   same tool in the same project directory (always keeping at least one primary instance untouched).
//!
//! Every item passes [`plan_group`] and [`is_protected_process`]: `oomtop` itself, its terminal/shell ancestry,
//! the calling agent session, system processes, config-protected names, and other users' processes are never
//! proposed.

use crate::actions::{is_protected_process, plan_group, ActionKind, ProtectContext};
use crate::headroom::{group_gpu_gain, group_reclaim_gain, group_swap_gain, is_reclaim_candidate};
use crate::model::{Bytes, Group, GroupKind, ProcId, Snapshot};
use crate::staleness::StaleSignal;
use crate::units::format_duration;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// How broad the RAM & leftover sweep should be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanScope {
    /// Orphans, broken-cwd/deleted-exe idle processes, stopped jobs, abandoned 0-client servers, idle model
    /// servers, and idle build daemons. Never touches agent sessions or duplicate instances.
    #[default]
    Safe,
    /// Everything in [`CleanScope::Safe`], plus stale idle agent sessions and extra duplicate instances in
    /// the same project.
    Aggressive,
}

/// CCleaner-style RAM recovery category, ordered by priority when classifying a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RamCategory {
    Orphan,
    BrokenProcess,
    Stopped,
    AbandonedServer,
    IdleModel,
    IdleDaemon,
    StaleAgent,
    DuplicateInstance,
}

impl RamCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            RamCategory::Orphan => "orphan",
            RamCategory::BrokenProcess => "broken_process",
            RamCategory::Stopped => "stopped",
            RamCategory::AbandonedServer => "abandoned_server",
            RamCategory::IdleModel => "idle_model",
            RamCategory::IdleDaemon => "idle_daemon",
            RamCategory::StaleAgent => "stale_agent",
            RamCategory::DuplicateInstance => "duplicate_instance",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            RamCategory::Orphan => "Orphaned processes",
            RamCategory::BrokenProcess => "Deleted dir / binary leftovers",
            RamCategory::Stopped => "Suspended (frozen) processes",
            RamCategory::AbandonedServer => "Abandoned local servers (0 clients)",
            RamCategory::IdleModel => "Idle model servers & weights",
            RamCategory::IdleDaemon => "Idle build daemons",
            RamCategory::StaleAgent => "Stale agent sessions",
            RamCategory::DuplicateInstance => "Duplicate project instances",
        }
    }
}

/// One cleanable process group in RAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RamCleanItem {
    pub group_id: String,
    pub label: String,
    pub kind: GroupKind,
    pub category: RamCategory,
    pub root: ProcId,
    /// Estimated RAM freed if unloaded/stopped.
    pub gain: Bytes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_gain: Option<Bytes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_gain: Option<Bytes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_for_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_s: Option<u64>,
    /// Concise human explanation of why this item is unwanted / safe to clean.
    pub reason: String,
}

/// Rollup of one [`RamCategory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RamCategorySummary {
    pub category: RamCategory,
    pub title: String,
    pub count: usize,
    pub gain: Bytes,
}

/// Result of analyzing a [`Snapshot`] for unwanted RAM consumers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RamCleanAnalysis {
    pub scope: CleanScope,
    pub items: Vec<RamCleanItem>,
    pub categories: Vec<RamCategorySummary>,
    pub total_ram_gain: Bytes,
    pub total_swap_gain: Bytes,
    pub total_gpu_gain: Bytes,
    pub skipped_protected: usize,
}

/// Extra duplicate group ids (keeping the primary active/newest instance in each project untouched).
fn extra_duplicate_groups(s: &Snapshot) -> HashSet<&str> {
    let mut extras = HashSet::new();
    for dup in &s.duplicates {
        if dup.group_ids.len() < 2 {
            continue;
        }
        // Pick one keeper: prefer non-idle, then highest CPU, then youngest (smallest age_s).
        let keeper = dup
            .group_ids
            .iter()
            .filter_map(|id| s.group(id))
            .max_by(|a, b| {
                (!a.idle)
                    .cmp(&(!b.idle))
                    .then_with(|| {
                        let ca = a.totals.cpu_pct.value.unwrap_or(0.0);
                        let cb = b.totals.cpu_pct.value.unwrap_or(0.0);
                        ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then_with(|| {
                        let aa = a.age_s.value.unwrap_or(0);
                        let ab = b.age_s.value.unwrap_or(0);
                        ab.cmp(&aa) // younger wins
                    })
            })
            .map(|g| g.id.as_str());
        for id in &dup.group_ids {
            if Some(id.as_str()) != keeper {
                if let Some(g) = s.group(id) {
                    if g.idle {
                        extras.insert(g.id.as_str());
                    }
                }
            }
        }
    }
    extras
}

fn classify_group(
    g: &Group,
    s: &Snapshot,
    scope: CleanScope,
    dup_extras: &HashSet<&str>,
) -> Option<(RamCategory, String)> {
    if g.protected || g.is_self || g.kind == GroupKind::System {
        return None;
    }

    // 1. Orphans (explicit orphan flag, staleness orphan signal, or ended-session cohort).
    if g.orphan || g.staleness.has(StaleSignal::Orphaned) || g.cohort.is_some() {
        let why = g
            .staleness
            .evidence
            .iter()
            .find(|e| e.signal == StaleSignal::Orphaned)
            .map(|e| e.sentence.clone())
            .or_else(|| {
                g.cohort
                    .as_ref()
                    .map(|c| format!("left behind by ended session {c}"))
            })
            .unwrap_or_else(|| "orphaned process (parent session exited)".into());
        return Some((RamCategory::Orphan, why));
    }

    // 2. Deleted working directory or deleted executable on an idle non-app group.
    if g.idle
        && !matches!(g.kind, GroupKind::App | GroupKind::Sandbox)
        && (g.staleness.has(StaleSignal::CwdMissing) || g.staleness.has(StaleSignal::ExeDeleted))
    {
        let why = g
            .staleness
            .evidence
            .iter()
            .find(|e| matches!(e.signal, StaleSignal::CwdMissing | StaleSignal::ExeDeleted))
            .map(|e| e.sentence.clone())
            .unwrap_or_else(|| "working directory or binary no longer exists".into());
        return Some((RamCategory::BrokenProcess, why));
    }

    // 3. Forgotten stopped / suspended jobs (state T, age >= 5 min so a fresh Ctrl-Z is left alone).
    if g.staleness.has(StaleSignal::Stopped) && g.age_s.value.unwrap_or(600) >= 300 {
        let why = g
            .staleness
            .evidence
            .iter()
            .find(|e| e.signal == StaleSignal::Stopped)
            .map(|e| e.sentence.clone())
            .unwrap_or_else(|| "suspended (SIGSTOP/Ctrl-Z) and holding memory".into());
        return Some((RamCategory::Stopped, why));
    }

    // 4. Idle model servers (unloaded gently via API first when supported).
    if g.kind == GroupKind::ModelServer && is_reclaim_candidate(g) {
        let busy_api = s.model_servers.iter().any(|m| {
            m.group_id.as_deref() == Some(g.id.as_str())
                && (m.busy.value == Some(true) || m.queue.value.unwrap_or(0) > 0)
        });
        if busy_api {
            return None;
        }
        let idle_txt = g
            .idle_for_s
            .map(|sec| format!("idle {}", format_duration(sec)))
            .unwrap_or_else(|| "idle model server".into());
        return Some((RamCategory::IdleModel, idle_txt));
    }

    // 5. Idle build daemons (reuses `is_reclaim_candidate` so active LSPs and <60s daemons stay safe).
    if g.kind == GroupKind::BuildDaemon && is_reclaim_candidate(g) {
        let idle_txt = g
            .idle_for_s
            .filter(|&sec| sec > 0)
            .map(|sec| {
                if g.idle {
                    format!("idle {}", format_duration(sec))
                } else {
                    format!("quiet {}", format_duration(sec))
                }
            })
            .unwrap_or_else(|| "idle build daemon".into());
        return Some((RamCategory::IdleDaemon, idle_txt));
    }

    // 6. Abandoned local servers: stale + idle + listening on a port with 0 clients (never desktop apps or
    // sandboxes; catches forgotten `python server.py`, `uvicorn`, `node`, etc. holding gigabytes).
    if g.staleness.stale
        && g.idle
        && g.staleness.has(StaleSignal::ListeningNoClients)
        && !matches!(
            g.kind,
            GroupKind::App | GroupKind::AgentSession | GroupKind::Sandbox
        )
    {
        let parts: Vec<&str> = g
            .staleness
            .evidence
            .iter()
            .take(2)
            .map(|e| e.sentence.as_str())
            .collect();
        let why = if parts.is_empty() {
            "stale server listening with no clients".into()
        } else {
            parts.join(" · ")
        };
        return Some((RamCategory::AbandonedServer, why));
    }

    // 7. Aggressive scope: stale idle agent sessions and extra duplicate project instances.
    if scope == CleanScope::Aggressive {
        if g.kind == GroupKind::AgentSession && g.staleness.stale && g.idle {
            let parts: Vec<&str> = g
                .staleness
                .evidence
                .iter()
                .take(2)
                .map(|e| e.sentence.as_str())
                .collect();
            let why = if parts.is_empty() {
                "stale idle agent session".into()
            } else {
                parts.join(" · ")
            };
            return Some((RamCategory::StaleAgent, why));
        }
        if dup_extras.contains(g.id.as_str()) && !matches!(g.kind, GroupKind::App | GroupKind::Sandbox) {
            let proj = g.project.as_deref().unwrap_or("same project");
            return Some((
                RamCategory::DuplicateInstance,
                format!("idle extra duplicate instance in {proj}"),
            ));
        }
    }

    None
}

/// Analyzes `s` for unwanted / reclaimable RAM consumers under `scope`, respecting `protect`.
pub fn analyze_ram(s: &Snapshot, protect: &ProtectContext, scope: CleanScope) -> RamCleanAnalysis {
    let dup_extras = if scope == CleanScope::Aggressive {
        extra_duplicate_groups(s)
    } else {
        HashSet::new()
    };

    let mut items = Vec::new();
    let mut skipped_protected = 0usize;

    for g in &s.groups {
        if protect.caller_group.as_deref() == Some(g.id.as_str()) {
            continue;
        }
        let Some((category, reason)) = classify_group(g, s, scope, &dup_extras) else {
            continue;
        };
        let Ok(target) = plan_group(g, ActionKind::Terminate, protect) else {
            skipped_protected += 1;
            continue;
        };
        let Some(root_proc) = s.process(target.root) else {
            continue;
        };
        if is_protected_process(root_proc, s, protect) {
            skipped_protected += 1;
            continue;
        }
        let gain = g
            .reclaim_gain
            .value
            .filter(|_| g.reclaim_gain.quality.is_available())
            .or_else(|| group_reclaim_gain(g, s).value)
            .unwrap_or(0);
        let swap_gain = g
            .swap_gain
            .value
            .filter(|_| g.swap_gain.quality.is_available())
            .or_else(|| group_swap_gain(g, s).value)
            .filter(|&b| b > 0);
        let gpu_gain = group_gpu_gain(g, s).filter(|&b| b > 0);
        if gain == 0 && gpu_gain.unwrap_or(0) == 0 && swap_gain.unwrap_or(0) == 0 {
            continue;
        }
        items.push(RamCleanItem {
            group_id: g.id.clone(),
            label: g.label.clone(),
            kind: g.kind,
            category,
            root: target.root,
            gain,
            swap_gain,
            gpu_gain,
            idle_for_s: g.idle_for_s,
            age_s: g.age_s.value,
            reason,
        });
    }

    items.sort_by(|a, b| {
        b.gain
            .cmp(&a.gain)
            .then_with(|| b.gpu_gain.cmp(&a.gpu_gain))
            .then_with(|| a.group_id.cmp(&b.group_id))
    });

    let mut by_cat: BTreeMap<RamCategory, (usize, Bytes)> = BTreeMap::new();
    let mut total_ram_gain: Bytes = 0;
    let mut total_swap_gain: Bytes = 0;
    let mut total_gpu_gain: Bytes = 0;
    for it in &items {
        let entry = by_cat.entry(it.category).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(it.gain);
        total_ram_gain = total_ram_gain.saturating_add(it.gain);
        total_swap_gain = total_swap_gain.saturating_add(it.swap_gain.unwrap_or(0));
        total_gpu_gain = total_gpu_gain.saturating_add(it.gpu_gain.unwrap_or(0));
    }

    let mut categories: Vec<RamCategorySummary> = by_cat
        .into_iter()
        .map(|(category, (count, gain))| RamCategorySummary {
            category,
            title: category.title().to_string(),
            count,
            gain,
        })
        .collect();
    categories.sort_by(|a, b| b.gain.cmp(&a.gain).then_with(|| a.category.cmp(&b.category)));

    RamCleanAnalysis {
        scope,
        items,
        categories,
        total_ram_gain,
        total_swap_gain,
        total_gpu_gain,
        skipped_protected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AttributionSignal, Confidence, GroupTotals, Measured, Member, ProcState, Process};
    use crate::staleness::{DuplicateSet, StaleEvidence, Staleness};

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    fn mk_proc(pid: u32, name: &str, mem: u64) -> Process {
        let mut p = Process {
            id: ProcId::new(pid, 1_000),
            ppid: Some(1),
            uid: Some(501),
            name: name.into(),
            exe: format!("/usr/local/bin/{name}"),
            cmdline: vec![name.into()],
            state: ProcState::Sleeping,
            ..Default::default()
        };
        p.mem.footprint_or_pss = Measured::exact(mem, "test");
        p.mem.resident = Measured::exact(mem, "test");
        p
    }

    fn mk_group(id: &str, label: &str, kind: GroupKind, pid: u32, mem: u64) -> Group {
        let pid = ProcId::new(pid, 1_000);
        Group {
            id: id.into(),
            kind,
            label: label.into(),
            fingerprint: format!("fp-{id}"),
            root: Some(pid),
            members: vec![Member {
                id: pid,
                confidence: Confidence::High,
                via: AttributionSignal::Rule,
            }],
            totals: GroupTotals {
                footprint: Measured::exact(mem, "test"),
                resident: Measured::exact(mem, "test"),
                cpu_pct: Measured::exact(0.0, "test"),
                process_count: 1,
                ..Default::default()
            },
            reclaim_gain: Measured::estimate(mem, "test"),
            age_s: Measured::exact(7_200, "test"),
            ..Default::default()
        }
    }

    #[test]
    fn catches_orphans_abandoned_servers_broken_dirs_and_respects_protection() {
        let mut s = Snapshot {
            self_pid: Some(999),
            processes: vec![
                mk_proc(101, "chrome-headless", 400 * MIB),
                mk_proc(102, "python3", 6 * GIB),
                mk_proc(103, "node", 512 * MIB),
                mk_proc(104, "java", 3 * GIB),
                mk_proc(105, "claude", 300 * MIB),
                mk_proc(999, "oomtop", 30 * MIB),
            ],
            ..Default::default()
        };

        let mut orphan = mk_group(
            "other:headless",
            "chrome-headless",
            GroupKind::Other,
            101,
            400 * MIB,
        );
        orphan.orphan = true;

        // Like the live 6.2 GiB `server.py` sitting idle 18h with 0 clients!
        let mut server_py = mk_group("other:server.py", "server.py", GroupKind::Other, 102, 6 * GIB);
        server_py.idle = true;
        server_py.idle_for_s = Some(64_800);
        server_py.staleness = Staleness {
            score: 0.72,
            stale: true,
            evidence: vec![
                StaleEvidence {
                    signal: StaleSignal::IdleLong,
                    weight: 0.45,
                    sentence: "idle 18h".into(),
                    pid: None,
                    members: 1,
                },
                StaleEvidence {
                    signal: StaleSignal::ListeningNoClients,
                    weight: 0.3,
                    sentence: "listening, nobody connected".into(),
                    pid: Some(102),
                    members: 1,
                },
            ],
        };

        let mut broken = mk_group("other:node", "node", GroupKind::Other, 103, 512 * MIB);
        broken.idle = true;
        broken.staleness = Staleness {
            score: 0.6,
            stale: true,
            evidence: vec![StaleEvidence {
                signal: StaleSignal::CwdMissing,
                weight: 0.6,
                sentence: "working directory deleted".into(),
                pid: Some(103),
                members: 1,
            }],
        };

        let mut gradle = mk_group(
            "daemon:gradle",
            "GradleDaemon",
            GroupKind::BuildDaemon,
            104,
            3 * GIB,
        );
        gradle.idle = true;
        gradle.idle_for_s = Some(3_600);

        let mut stale_agent = mk_group(
            "agent:claude:105",
            "Claude Code",
            GroupKind::AgentSession,
            105,
            300 * MIB,
        );
        stale_agent.idle = true;
        stale_agent.staleness = Staleness {
            score: 0.65,
            stale: true,
            evidence: vec![StaleEvidence {
                signal: StaleSignal::TranscriptQuiet,
                weight: 0.4,
                sentence: "transcript quiet 18h".into(),
                pid: Some(105),
                members: 1,
            }],
        };

        let mut me = mk_group("self:oomtop", "oomtop", GroupKind::Other, 999, 30 * MIB);
        me.is_self = true;

        s.groups = vec![orphan, server_py, broken, gradle, stale_agent, me];

        let protect = ProtectContext {
            self_pid: Some(999),
            self_uid: Some(501),
            ..Default::default()
        };

        // Safe scope: catches server.py, gradle, broken node, and orphan, but leaves the agent session alone!
        let safe = analyze_ram(&s, &protect, CleanScope::Safe);
        let ids: Vec<&str> = safe.items.iter().map(|i| i.group_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["other:server.py", "daemon:gradle", "other:node", "other:headless"]
        );
        assert_eq!(safe.total_ram_gain, 6 * GIB + 3 * GIB + 512 * MIB + 400 * MIB);

        // Aggressive scope: also includes the stale idle agent session (unless it is the caller!).
        let agg = analyze_ram(&s, &protect, CleanScope::Aggressive);
        assert!(agg.items.iter().any(|i| i.group_id == "agent:claude:105"));

        let mut caller_protect = protect;
        caller_protect.caller_group = Some("agent:claude:105".into());
        let agg_caller = analyze_ram(&s, &caller_protect, CleanScope::Aggressive);
        assert!(!agg_caller.items.iter().any(|i| i.group_id == "agent:claude:105"));
    }

    #[test]
    fn aggressive_duplicates_always_keep_one_primary_instance() {
        let mut g1 = mk_group("other:vite:201", "vite", GroupKind::Other, 201, 300 * MIB);
        g1.idle = true;
        g1.age_s = Measured::exact(10_000, "test");
        g1.project = Some("~/app".into());
        let mut g2 = mk_group("other:vite:202", "vite", GroupKind::Other, 202, 300 * MIB);
        g2.idle = true;
        g2.age_s = Measured::exact(1_000, "test"); // younger -> kept!
        g2.project = Some("~/app".into());
        let s = Snapshot {
            processes: vec![mk_proc(201, "vite", 300 * MIB), mk_proc(202, "vite", 300 * MIB)],
            groups: vec![g1, g2],
            duplicates: vec![DuplicateSet {
                fingerprint: "fp-vite".into(),
                label: "vite".into(),
                kind: GroupKind::Other,
                project: "~/app".into(),
                group_ids: vec!["other:vite:201".into(), "other:vite:202".into()],
                footprint: Measured::exact(600 * MIB, "test"),
                extra_footprint: Measured::exact(300 * MIB, "test"),
            }],
            ..Default::default()
        };
        let protect = ProtectContext {
            self_uid: Some(501),
            ..Default::default()
        };
        let agg = analyze_ram(&s, &protect, CleanScope::Aggressive);
        assert_eq!(agg.items.len(), 1);
        assert_eq!(
            agg.items[0].group_id, "other:vite:201",
            "older extra cleaned, younger kept"
        );
    }
}
