//! "How long, how stale" (SPEC §5 time fields, §7 staleness). Pure: everything here is a function of one
//! [`Snapshot`], a [`StalenessConfig`] and what the caller knows about ended agent sessions.
//!
//! [`apply`] fills, in this order:
//! - per process: `age_s` (now − start), `duty_pct` (CPU time ÷ age) and `idle_rent_gib_h`;
//! - per group: `age_s` (root, else oldest member), `cpu_time_s`, `duty_pct`, `longest_idle_s` /
//!   `longest_idle`, `idle_rent_gib_h`, `project`, `cohort` and `staleness` (score + ordered evidence);
//! - on the snapshot: `cohorts` (leftovers bucketed by the agent session that ended) and `duplicates`
//!   (more than one live instance of one fingerprint in one project).
//!
//! The decoders provide the per-process inputs (`cpu_time_s`, `cwd_missing`, `exe_change`, `project`,
//! `transcript_mtime_ms`); this module never touches the filesystem.
//!
//! **Score.** Every piece of evidence has a weight in 0..1; the score is the noisy-OR of the weights,
//! `1 − Π(1 − wᵢ)`, so independent signals add up without ever exceeding 1 and one strong signal is enough.
//! A group is flagged `stale` when the score reaches [`StalenessConfig::stale_score`] and the group is at
//! least [`StalenessConfig::min_age_s`] old. Protected groups, oomtop itself and system groups are never
//! scored (score 0, no evidence): nothing about them is actionable.

use crate::measured::sum_f64;
use crate::model::{Bytes, Group, GroupKind, Measured, ProcId, ProcState, Process, Quality, Snapshot};
use crate::units::format_duration;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const GIB: f64 = (1u64 << 30) as f64;

/// Source label of process and group ages.
pub const SOURCE_AGE: &str = "now − start time";
/// Source label of duty cycles.
pub const SOURCE_DUTY: &str = "CPU time ÷ age";
/// Source label of idle rent.
pub const SOURCE_RENT: &str = "footprint now × idle time (footprint assumed constant while idle)";

// ---------------------------------------------------------------------------------------------------------
// Types stored in the snapshot (referenced from `model.rs`)
// ---------------------------------------------------------------------------------------------------------

/// What happened to a process's executable file since the process started.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ExeChange {
    /// The file is gone (Linux: the `exe` link ends in " (deleted)"; macOS: the path no longer exists).
    Deleted,
    /// The file at that path is newer than the process (macOS: mtime later than the start time): the
    /// process still runs the old version.
    Replaced,
}

/// One kind of staleness evidence. Serialized in snake_case (`cwd_missing`, `exe_deleted`, …).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum StaleSignal {
    /// The working directory no longer exists.
    CwdMissing,
    /// The executable was deleted since the process started.
    ExeDeleted,
    /// The executable was replaced since the process started.
    ExeReplaced,
    /// The process is stopped / suspended (state T).
    Stopped,
    /// Orphaned: started by an agent session or tool that is gone.
    Orphaned,
    /// Idle for longer than `thresholds.stale_idle_s`.
    #[default]
    IdleLong,
    /// The agent session's transcript was not modified for `thresholds.stale_transcript_s`.
    TranscriptQuiet,
    /// Listening on a port with no clients. **Reserved slot**: produced only when a collector fills
    /// `Process::listening_no_clients` (network data; not collected by this module's inputs yet).
    ListeningNoClients,
}

impl StaleSignal {
    pub const ALL: [StaleSignal; 8] = [
        StaleSignal::CwdMissing,
        StaleSignal::ExeDeleted,
        StaleSignal::ExeReplaced,
        StaleSignal::Stopped,
        StaleSignal::Orphaned,
        StaleSignal::IdleLong,
        StaleSignal::TranscriptQuiet,
        StaleSignal::ListeningNoClients,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            StaleSignal::CwdMissing => "cwd_missing",
            StaleSignal::ExeDeleted => "exe_deleted",
            StaleSignal::ExeReplaced => "exe_replaced",
            StaleSignal::Stopped => "stopped",
            StaleSignal::Orphaned => "orphaned",
            StaleSignal::IdleLong => "idle_long",
            StaleSignal::TranscriptQuiet => "transcript_quiet",
            StaleSignal::ListeningNoClients => "listening_no_clients",
        }
    }

    /// Weight of the signal when it applies fully (see the module docs for how weights combine).
    pub fn base_weight(self) -> f64 {
        match self {
            StaleSignal::CwdMissing => 0.6,
            StaleSignal::Orphaned => 0.6,
            StaleSignal::Stopped => 0.5,
            StaleSignal::ExeDeleted => 0.45,
            StaleSignal::TranscriptQuiet => 0.4,
            StaleSignal::ExeReplaced => 0.35,
            StaleSignal::IdleLong => 0.3,
            StaleSignal::ListeningNoClients => 0.3,
        }
    }
}

/// One typed piece of evidence with its human sentence.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct StaleEvidence {
    pub signal: StaleSignal,
    /// Contribution to the score, 0..1.
    pub weight: f64,
    /// One plain sentence without a trailing period, e.g. "idle for 5h 12m (threshold 4h)".
    pub sentence: String,
    /// The member the evidence is about, when it is about one process.
    pub pid: Option<u32>,
    /// How many members show the signal (1 for group-level signals).
    pub members: u32,
}

/// Staleness of one group: a score and the evidence behind it, strongest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Staleness {
    /// 0..1, noisy-OR of the evidence weights. Always an estimate (a heuristic).
    pub score: f64,
    /// `score ≥ thresholds.stale_score` and the group is at least `thresholds.stale_min_age_s` old.
    pub stale: bool,
    /// Strongest first; ties in [`StaleSignal`] declaration order.
    pub evidence: Vec<StaleEvidence>,
}

impl Staleness {
    pub fn has(&self, signal: StaleSignal) -> bool {
        self.evidence.iter().any(|e| e.signal == signal)
    }
}

/// Groups left behind by one agent session that has ended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Cohort {
    /// The dead session's key as it appears in `Group::owner_group` (`agent:<hash12>` or the session's
    /// former group id).
    pub id: String,
    /// The session's label when known (lineage journal), else "agent session".
    pub label: String,
    /// When the session was last seen alive by oomtop (an estimate: it ended at or after this time);
    /// unavailable without journal data.
    pub ended_at_ms: Measured<u64>,
    /// Groups it left, largest footprint first.
    pub group_ids: Vec<String>,
    /// Σ footprint of those groups.
    pub footprint: Measured<Bytes>,
    pub process_count: u32,
    /// "left by the Claude Code session that ended 3h ago".
    pub sentence: String,
}

/// More than one live instance of the same fingerprint in the same project directory.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct DuplicateSet {
    pub fingerprint: String,
    pub kind: GroupKind,
    pub label: String,
    pub project: String,
    /// Instances, oldest first (the first one is the likely keeper).
    pub group_ids: Vec<String>,
    /// Σ footprint of all instances.
    pub footprint: Measured<Bytes>,
    /// Σ footprint of every instance but the largest: what stopping the extras would give back at most.
    pub extra_footprint: Measured<Bytes>,
}

// ---------------------------------------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------------------------------------

/// Thresholds (config section `thresholds`, see `oomtop config init`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StalenessConfig {
    /// A group idle for at least this long shows `idle_long` evidence (default 4 h).
    pub idle_s: u64,
    /// An agent session whose transcript was not modified for this long shows `transcript_quiet`
    /// (default 12 h).
    pub transcript_s: u64,
    /// Score at or above which a group is flagged stale (default 0.5).
    pub stale_score: f64,
    /// Groups younger than this are never flagged stale (default 600 s).
    pub min_age_s: u64,
    /// Idle rent accrues for processes idle at least this long (`thresholds.idle_after_s`, default 1800).
    pub rent_after_s: u64,
}

impl Default for StalenessConfig {
    fn default() -> Self {
        StalenessConfig {
            idle_s: 4 * 3600,
            transcript_s: 12 * 3600,
            stale_score: 0.5,
            min_age_s: 600,
            rent_after_s: 1800,
        }
    }
}

/// What is known about an agent session that is no longer running (from the lineage journal or from
/// having watched it disappear).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EndedSession {
    pub label: String,
    /// Last time the session was seen alive, ms since the epoch.
    pub last_seen_ms: Option<u64>,
}

// ---------------------------------------------------------------------------------------------------------
// serde helpers: fields that were never computed are left out, so snapshots that did not go through
// `apply` (raw decoder output, older fixtures) serialize exactly as before.
// ---------------------------------------------------------------------------------------------------------

/// `skip_serializing_if` for `Measured` fields that were never filled in.
pub fn not_collected<T>(m: &Measured<T>) -> bool {
    m.value.is_none() && m.source.is_empty() && m.quality == Quality::default()
}

/// `skip_serializing_if` for a [`Staleness`] that was never computed.
pub fn no_staleness(s: &Staleness) -> bool {
    s.score == 0.0 && !s.stale && s.evidence.is_empty()
}

// ---------------------------------------------------------------------------------------------------------
// Per-process times
// ---------------------------------------------------------------------------------------------------------

/// Age of a process at `now_ms`. Exact when the start time is known.
pub fn age_of(id: ProcId, now_ms: u64) -> Measured<u64> {
    if id.start_time == 0 {
        return Measured::unavailable(SOURCE_AGE, "start time unknown");
    }
    Measured::exact(now_ms.saturating_sub(id.start_time) / 1000, SOURCE_AGE)
}

/// Duty cycle in percent of one core: `cpu_time ÷ age × 100` (100 = one core busy for its whole life).
/// Exact when both inputs are; unavailable for processes younger than a second.
pub fn duty_pct(cpu_time_s: &Measured<f64>, age_s: &Measured<u64>) -> Measured<f64> {
    let (Some(cpu), Some(age)) = (cpu_time_s.value, age_s.value) else {
        let why = cpu_time_s
            .unavailable_reason()
            .or(age_s.unavailable_reason())
            .unwrap_or("CPU time or age unavailable");
        return Measured::unavailable(SOURCE_DUTY, why);
    };
    if age == 0 {
        return Measured::unavailable(SOURCE_DUTY, "younger than a second");
    }
    let v = (cpu / age as f64 * 100.0).max(0.0);
    if cpu_time_s.quality == Quality::Exact && age_s.quality == Quality::Exact {
        Measured::exact(v, SOURCE_DUTY)
    } else {
        Measured::estimate(v, SOURCE_DUTY)
    }
}

/// Idle rent in GiB-hours: footprint × idle time, counted once the process has been idle for
/// `rent_after_s`. Always an estimate (the footprint is today's, the idle time is sampled).
pub fn idle_rent(
    footprint: &Measured<Bytes>,
    idle_for_s: &Measured<u64>,
    rent_after_s: u64,
) -> Measured<f64> {
    let Some(idle) = idle_for_s.value else {
        return Measured::unavailable(
            SOURCE_RENT,
            idle_for_s.unavailable_reason().unwrap_or("idle time unknown"),
        );
    };
    if idle < rent_after_s {
        return Measured::estimate(0.0, SOURCE_RENT);
    }
    match footprint.value {
        Some(b) => Measured::estimate(b as f64 / GIB * idle as f64 / 3600.0, SOURCE_RENT),
        None => Measured::unavailable(
            SOURCE_RENT,
            footprint.unavailable_reason().unwrap_or("footprint unavailable"),
        ),
    }
}

// ---------------------------------------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------------------------------------

/// Weight growth of a duration signal: the base weight at the threshold, twice that at 8× the threshold
/// (log scale), never more.
fn duration_weight(base: f64, value_s: u64, threshold_s: u64) -> f64 {
    let ratio = value_s as f64 / threshold_s.max(1) as f64;
    let grow = (ratio.max(1.0).log2() / 3.0).clamp(0.0, 1.0);
    base * (1.0 + grow)
}

/// Weight of a per-member signal seen on `n` of `m` members: full when the root shows it or every member
/// does, otherwise scaled by the share (at least half).
fn member_weight(base: f64, n: usize, m: usize, root_hit: bool) -> f64 {
    if root_hit || n >= m {
        base
    } else {
        base * (n as f64 / m.max(1) as f64).max(0.5)
    }
}

/// Evidence for a signal that individual members show. `one`: sentence tail for a single process
/// ("runs in a working directory that no longer exists"); `many`: tail after "N of M processes".
fn member_evidence(
    signal: StaleSignal,
    hits: &[&Process],
    total: usize,
    root: Option<ProcId>,
    one: &str,
    many: &str,
) -> Option<StaleEvidence> {
    let first = hits.first()?;
    let root_hit = root.is_some_and(|r| hits.iter().any(|p| p.id == r));
    let subject = root
        .and_then(|r| hits.iter().find(|p| p.id == r))
        .unwrap_or(first);
    let sentence = if hits.len() == 1 || total == 1 {
        format!("{} (pid {}) {one}", subject.name, subject.id.pid)
    } else {
        format!("{} of {total} processes {many}", hits.len())
    };
    Some(StaleEvidence {
        signal,
        weight: member_weight(signal.base_weight(), hits.len(), total, root_hit),
        sentence,
        pid: (hits.len() == 1).then_some(subject.id.pid),
        members: hits.len() as u32,
    })
}

/// Score and evidence for one group. `members`: the group's processes that are in the snapshot;
/// `cohort`: the ended session that left it, when known. Deterministic: same inputs, same output.
/// Executables installed by the OS itself (macOS sealed system volume, Linux system daemons).
fn is_os_path(exe: &str) -> bool {
    [
        "/System/",
        "/usr/libexec/",
        "/usr/sbin/",
        "/sbin/",
        "/usr/lib/systemd/",
        "/lib/systemd/",
    ]
    .iter()
    .any(|pre| exe.starts_with(pre))
}

pub fn score_group(
    g: &Group,
    members: &[&Process],
    now_ms: u64,
    cfg: &StalenessConfig,
    cohort: Option<&Cohort>,
) -> Staleness {
    if g.protected || g.is_self || g.kind == GroupKind::System || members.is_empty() {
        return Staleness::default();
    }
    // Apps the OS ships (Spotlight, ControlCenter, Siri: bundles under /System) sit idle for days by design
    // and are not the user's to stop; calling them stale is noise. Same paths attribution treats as system.
    let root = g
        .root
        .and_then(|r| members.iter().find(|p| p.id == r))
        .or(members.first());
    if root.is_some_and(|p| is_os_path(&p.exe)) {
        return Staleness::default();
    }
    let total = members.len();
    let mut ev: Vec<StaleEvidence> = Vec::new();
    let pick = |f: &dyn Fn(&Process) -> bool| -> Vec<&Process> {
        members.iter().copied().filter(|p| f(p)).collect()
    };

    let hits = pick(&|p| p.cwd_missing == Some(true));
    ev.extend(member_evidence(
        StaleSignal::CwdMissing,
        &hits,
        total,
        g.root,
        "runs in a working directory that no longer exists",
        "run in a working directory that no longer exists",
    ));
    let hits = pick(&|p| p.exe_change == Some(ExeChange::Deleted));
    ev.extend(member_evidence(
        StaleSignal::ExeDeleted,
        &hits,
        total,
        g.root,
        "runs an executable that was deleted after it started",
        "run an executable that was deleted after they started",
    ));
    let hits = pick(&|p| p.exe_change == Some(ExeChange::Replaced));
    ev.extend(member_evidence(
        StaleSignal::ExeReplaced,
        &hits,
        total,
        g.root,
        "runs an executable that was replaced after it started (still the old version)",
        "run an executable that was replaced after they started (still the old version)",
    ));
    let hits = pick(&|p| p.state == ProcState::Stopped);
    ev.extend(member_evidence(
        StaleSignal::Stopped,
        &hits,
        total,
        g.root,
        "is stopped (suspended, state T)",
        "are stopped (suspended, state T)",
    ));
    // A listener with no clients is normal for apps (AirPlay receivers), agent sessions (IDE / MCP ports),
    // sandboxes and the OS's own services: it only says "forgotten" for things that exist to be connected
    // to — model servers, build daemons, loose dev servers — or for anything already orphaned.
    let listening_matters = g.orphan
        || matches!(
            g.kind,
            GroupKind::ModelServer | GroupKind::BuildDaemon | GroupKind::Other
        );
    let hits = if listening_matters {
        pick(&|p| p.listening_no_clients == Some(true))
    } else {
        Vec::new()
    };
    ev.extend(member_evidence(
        StaleSignal::ListeningNoClients,
        &hits,
        total,
        g.root,
        "listens on a port with no clients",
        "listen on a port with no clients",
    ));

    if g.orphan {
        let sentence = match cohort {
            Some(c) => format!("orphaned: {}", c.sentence),
            None => "orphaned: the agent session or tool that started it is gone".to_string(),
        };
        ev.push(StaleEvidence {
            signal: StaleSignal::Orphaned,
            weight: StaleSignal::Orphaned.base_weight(),
            sentence,
            pid: None,
            members: 1,
        });
    }

    if let Some(idle) = g.idle_for_s.filter(|i| *i >= cfg.idle_s && cfg.idle_s > 0) {
        ev.push(StaleEvidence {
            signal: StaleSignal::IdleLong,
            weight: duration_weight(StaleSignal::IdleLong.base_weight(), idle, cfg.idle_s),
            sentence: format!(
                "idle for {} (threshold {})",
                format_duration(idle),
                format_duration(cfg.idle_s)
            ),
            pid: None,
            members: 1,
        });
    }

    if g.kind == GroupKind::AgentSession && cfg.transcript_s > 0 {
        // The newest transcript any member reports (the session root carries it).
        let newest = members
            .iter()
            .filter_map(|p| p.transcript_mtime_ms.value.map(|t| (t, p.id.pid)))
            .max();
        if let Some((mtime, pid)) = newest {
            let quiet = now_ms.saturating_sub(mtime) / 1000;
            if quiet >= cfg.transcript_s {
                ev.push(StaleEvidence {
                    signal: StaleSignal::TranscriptQuiet,
                    weight: duration_weight(
                        StaleSignal::TranscriptQuiet.base_weight(),
                        quiet,
                        cfg.transcript_s,
                    ),
                    sentence: format!(
                        "session transcript not modified for {} (threshold {})",
                        format_duration(quiet),
                        format_duration(cfg.transcript_s)
                    ),
                    pid: Some(pid),
                    members: 1,
                });
            }
        }
    }

    for e in &mut ev {
        e.weight = e.weight.clamp(0.0, 1.0);
    }
    ev.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.signal.cmp(&b.signal))
    });
    let score = 1.0 - ev.iter().map(|e| 1.0 - e.weight).product::<f64>();
    let old_enough = g.age_s.value.is_none_or(|a| a >= cfg.min_age_s);
    Staleness {
        score,
        stale: !ev.is_empty() && score >= cfg.stale_score && old_enough,
        evidence: ev,
    }
}

// ---------------------------------------------------------------------------------------------------------
// Cohorts and duplicates
// ---------------------------------------------------------------------------------------------------------

/// The dead agent session a group was left by: its `owner_group` names an agent session that is not a
/// live group. `live`: ids of the groups in the snapshot.
pub fn cohort_key<'a>(g: &'a Group, live: &HashMap<&str, GroupKind>) -> Option<&'a str> {
    let o = g.owner_group.as_deref()?;
    if o == g.id || live.contains_key(o) || !o.starts_with("agent:") {
        return None;
    }
    Some(o)
}

fn cohort_sentence(label: &str, ended_ms: Option<u64>, now_ms: u64) -> String {
    let who = if label.is_empty() || label == "agent session" {
        "an agent session".to_string()
    } else {
        format!("the {label} session")
    };
    match ended_ms {
        Some(t) => format!(
            "left by {who} that ended {} ago",
            format_duration(now_ms.saturating_sub(t) / 1000)
        ),
        None => format!("left by {who} that has ended"),
    }
}

/// Buckets the groups whose owning agent session has ended by that session. Newest ended session first;
/// sessions whose end time is unknown last, by id.
pub fn cohorts(s: &Snapshot, ended: &BTreeMap<String, EndedSession>) -> Vec<Cohort> {
    let live: HashMap<&str, GroupKind> = s.groups.iter().map(|g| (g.id.as_str(), g.kind)).collect();
    let mut by_key: BTreeMap<&str, Vec<&Group>> = BTreeMap::new();
    for g in &s.groups {
        if let Some(k) = cohort_key(g, &live) {
            by_key.entry(k).or_default().push(g);
        }
    }
    let mut out: Vec<Cohort> = by_key
        .into_iter()
        .map(|(key, mut groups)| {
            groups.sort_by(|a, b| {
                b.totals
                    .footprint
                    .value
                    .unwrap_or(0)
                    .cmp(&a.totals.footprint.value.unwrap_or(0))
                    .then(a.id.cmp(&b.id))
            });
            let known = ended.get(key);
            let label = known
                .map(|e| e.label.clone())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| "agent session".to_string());
            let ended_ms = known.and_then(|e| e.last_seen_ms).map(|t| t.min(s.taken_at_ms));
            Cohort {
                id: key.to_string(),
                sentence: cohort_sentence(&label, ended_ms, s.taken_at_ms),
                label,
                ended_at_ms: match ended_ms {
                    Some(t) => Measured::estimate(t, "lineage journal: session last seen"),
                    None => Measured::unavailable(
                        "lineage journal",
                        "the session was never recorded (no journal data)",
                    ),
                },
                group_ids: groups.iter().map(|g| g.id.clone()).collect(),
                footprint: crate::measured::sum_bytes(
                    groups.iter().map(|g| &g.totals.footprint),
                    "Σ group footprint",
                ),
                process_count: groups.iter().map(|g| g.totals.process_count).sum(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.ended_at_ms
            .value
            .cmp(&a.ended_at_ms.value)
            .then(a.id.cmp(&b.id))
    });
    out
}

/// More than one live group with the same fingerprint in the same project. Protected, system and oomtop's
/// own groups are left out. Largest total footprint first.
pub fn duplicates(s: &Snapshot) -> Vec<DuplicateSet> {
    let start: HashMap<ProcId, u64> = s.processes.iter().map(|p| (p.id, p.id.start_time)).collect();
    let born = |g: &Group| -> u64 {
        g.root
            .and_then(|r| start.get(&r).copied())
            .or_else(|| g.members.iter().filter_map(|m| start.get(&m.id).copied()).min())
            .unwrap_or(u64::MAX)
    };
    let mut sets: BTreeMap<(&str, &str), Vec<&Group>> = BTreeMap::new();
    for g in &s.groups {
        if g.protected || g.is_self || g.kind == GroupKind::System || g.fingerprint.is_empty() {
            continue;
        }
        let Some(project) = g.project.as_deref().filter(|p| !p.is_empty()) else {
            continue;
        };
        sets.entry((g.fingerprint.as_str(), project)).or_default().push(g);
    }
    let mut out: Vec<DuplicateSet> = sets
        .into_iter()
        .filter(|(_, gs)| gs.len() > 1)
        .map(|((fp, project), mut gs)| {
            gs.sort_by(|a, b| born(a).cmp(&born(b)).then(a.id.cmp(&b.id)));
            let footprint =
                crate::measured::sum_bytes(gs.iter().map(|g| &g.totals.footprint), "Σ group footprint");
            let largest = gs.iter().filter_map(|g| g.totals.footprint.value).max();
            let extra_footprint = match (footprint.value, largest) {
                (Some(sum), Some(max)) => {
                    Measured::estimate(sum.saturating_sub(max), "Σ footprint − largest instance")
                }
                _ => Measured::unavailable("Σ footprint − largest instance", "footprint unavailable"),
            };
            DuplicateSet {
                fingerprint: fp.to_string(),
                kind: gs[0].kind,
                label: gs[0].label.clone(),
                project: project.to_string(),
                group_ids: gs.iter().map(|g| g.id.clone()).collect(),
                footprint,
                extra_footprint,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.footprint
            .value
            .unwrap_or(0)
            .cmp(&a.footprint.value.unwrap_or(0))
            .then(a.fingerprint.cmp(&b.fingerprint))
            .then(a.project.cmp(&b.project))
    });
    out
}

// ---------------------------------------------------------------------------------------------------------
// apply
// ---------------------------------------------------------------------------------------------------------

/// The project of a group: its root's, else the most common among its members (ties: smallest path).
fn group_project(root: Option<&Process>, members: &[&Process]) -> Option<String> {
    if let Some(p) = root.and_then(|r| r.project.clone()).filter(|p| !p.is_empty()) {
        return Some(p);
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for p in members {
        if let Some(pr) = p.project.as_deref().filter(|p| !p.is_empty()) {
            *counts.entry(pr).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
        .map(|(p, _)| p.to_string())
}

/// Fills every time and staleness field of the snapshot (see the module docs). Call after attribution and
/// [`crate::idle::IdleTracker::apply`]; calling it again recomputes everything.
pub fn apply(s: &mut Snapshot, cfg: &StalenessConfig, ended: &BTreeMap<String, EndedSession>) {
    let now = s.taken_at_ms;
    for p in &mut s.processes {
        p.age_s = age_of(p.id, now);
        // An idle time cannot exceed the age (a journal seeded from a reused pid would claim it).
        if let (Some(idle), Some(age)) = (p.idle_for_s.value, p.age_s.value) {
            if idle > age {
                p.idle_for_s.value = Some(age);
            }
        }
        if not_collected(&p.cpu_time_s) {
            p.cpu_time_s = Measured::unavailable("cpu time", "not reported by this source");
        }
        p.duty_pct = duty_pct(&p.cpu_time_s, &p.age_s);
        p.idle_rent_gib_h = idle_rent(&p.mem.footprint_or_pss, &p.idle_for_s, cfg.rent_after_s);
        if not_collected(&p.transcript_mtime_ms) {
            p.transcript_mtime_ms = Measured::unavailable("agent transcript", "not an agent session root");
        }
    }

    // Groups: everything but staleness (which wants the cohorts, which want `project`-free groups only).
    struct Times {
        age_s: Measured<u64>,
        cpu_time_s: Measured<f64>,
        duty_pct: Measured<f64>,
        longest_idle: Option<(u64, ProcId)>,
        rent: Measured<f64>,
        project: Option<String>,
    }
    let by_id: HashMap<ProcId, &Process> = s.processes.iter().map(|p| (p.id, p)).collect();
    let live: HashMap<&str, GroupKind> = s.groups.iter().map(|g| (g.id.as_str(), g.kind)).collect();
    let mut times: Vec<Times> = Vec::with_capacity(s.groups.len());
    let mut cohort_keys: Vec<Option<String>> = Vec::with_capacity(s.groups.len());
    for g in &s.groups {
        let members: Vec<&Process> = g
            .members
            .iter()
            .filter_map(|m| by_id.get(&m.id).copied())
            .collect();
        let root = g.root.and_then(|r| by_id.get(&r).copied());
        let age_s = match root.filter(|r| r.age_s.value.is_some()) {
            Some(r) => Measured {
                source: format!("root process: {SOURCE_AGE}"),
                ..r.age_s.clone()
            },
            None => match members.iter().filter_map(|p| p.age_s.value).max() {
                Some(a) => Measured::exact(a, format!("oldest member: {SOURCE_AGE}")),
                None => Measured::unavailable(SOURCE_AGE, "start time unknown"),
            },
        };
        let cpu_time_s = sum_f64(members.iter().map(|p| &p.cpu_time_s), "Σ member CPU time");
        let duty = duty_pct(&cpu_time_s, &age_s);
        let longest_idle = members
            .iter()
            .filter_map(|p| p.idle_for_s.value.map(|i| (i, p.id)))
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let rent = {
            let mut m = sum_f64(members.iter().map(|p| &p.idle_rent_gib_h), SOURCE_RENT);
            if m.value.is_some() {
                m.quality = Quality::Estimate;
            }
            m
        };
        times.push(Times {
            age_s,
            cpu_time_s,
            duty_pct: duty,
            longest_idle,
            rent,
            project: group_project(root, &members),
        });
        cohort_keys.push(cohort_key(g, &live).map(str::to_string));
    }
    drop(by_id);
    drop(live);
    for ((g, t), c) in s.groups.iter_mut().zip(times).zip(cohort_keys) {
        g.age_s = t.age_s;
        g.cpu_time_s = t.cpu_time_s;
        g.duty_pct = t.duty_pct;
        g.longest_idle_s = t.longest_idle.map(|x| x.0);
        g.longest_idle = t.longest_idle.map(|x| x.1);
        g.idle_rent_gib_h = t.rent;
        g.project = t.project;
        g.cohort = c;
    }

    s.cohorts = cohorts(s, ended);
    s.duplicates = duplicates(s);

    let by_id: HashMap<ProcId, &Process> = s.processes.iter().map(|p| (p.id, p)).collect();
    let cohort_of: HashMap<&str, &Cohort> = s.cohorts.iter().map(|c| (c.id.as_str(), c)).collect();
    let scores: Vec<Staleness> = s
        .groups
        .iter()
        .map(|g| {
            let members: Vec<&Process> = g
                .members
                .iter()
                .filter_map(|m| by_id.get(&m.id).copied())
                .collect();
            let cohort = g.cohort.as_deref().and_then(|c| cohort_of.get(c).copied());
            score_group(g, &members, now, cfg, cohort)
        })
        .collect();
    for (g, st) in s.groups.iter_mut().zip(scores) {
        g.staleness = st;
    }
}

/// Groups worth showing in a "stale" list: those with any evidence, most stale first (score, then idle
/// rent, then footprint, then id — fully deterministic).
pub fn ranked(s: &Snapshot) -> Vec<&Group> {
    let mut v: Vec<&Group> = s
        .groups
        .iter()
        .filter(|g| !g.staleness.evidence.is_empty())
        .collect();
    v.sort_by(|a, b| {
        b.staleness
            .stale
            .cmp(&a.staleness.stale)
            .then(
                b.staleness
                    .score
                    .partial_cmp(&a.staleness.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                b.idle_rent_gib_h
                    .value
                    .unwrap_or(0.0)
                    .partial_cmp(&a.idle_rent_gib_h.value.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                b.totals
                    .footprint
                    .value
                    .unwrap_or(0)
                    .cmp(&a.totals.footprint.value.unwrap_or(0)),
            )
            .then(a.id.cmp(&b.id))
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Member;

    const NOW: u64 = 2_000_000_000_000;
    const H: u64 = 3600;

    fn proc(pid: u32, age_s: u64) -> Process {
        Process {
            id: ProcId::new(pid, NOW - age_s * 1000),
            name: format!("p{pid}"),
            mem: crate::model::MemBreakdown {
                footprint_or_pss: Measured::exact(2 << 30, "test"),
                ..Default::default()
            },
            cpu_time_s: Measured::exact(36.0, "test"),
            idle_for_s: Measured::estimate(0, "test"),
            ..Default::default()
        }
    }

    fn group(id: &str, kind: GroupKind, procs: &[&Process]) -> Group {
        Group {
            id: id.into(),
            kind,
            label: id.into(),
            fingerprint: format!("fp-{id}"),
            root: procs.first().map(|p| p.id),
            members: procs
                .iter()
                .map(|p| Member {
                    id: p.id,
                    ..Default::default()
                })
                .collect(),
            totals: crate::model::GroupTotals {
                footprint: Measured::exact(
                    procs.iter().filter_map(|p| p.mem.footprint_or_pss.value).sum(),
                    "test",
                ),
                process_count: procs.len() as u32,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn snap(procs: Vec<Process>, groups: Vec<Group>) -> Snapshot {
        Snapshot {
            taken_at_ms: NOW,
            processes: procs,
            groups,
            ..Default::default()
        }
    }

    fn one(p: Process, kind: GroupKind, edit: impl FnOnce(&mut Group)) -> Snapshot {
        let mut g = group("g", kind, &[&p]);
        edit(&mut g);
        let mut s = snap(vec![p], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        s
    }

    #[test]
    fn age_cpu_time_and_duty_per_process_and_group() {
        let a = proc(1, 3600);
        let mut b = proc(2, 600);
        b.cpu_time_s = Measured::exact(60.0, "test");
        let g = group("g", GroupKind::Other, &[&a, &b]);
        let mut s = snap(vec![a, b], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        let p = &s.processes[0];
        assert_eq!(p.age_s.value, Some(3600));
        assert_eq!(p.age_s.quality, Quality::Exact);
        assert_eq!(
            p.duty_pct.value,
            Some(1.0),
            "36 s of CPU in 3600 s = 1 % of one core"
        );
        assert_eq!(p.duty_pct.quality, Quality::Exact);
        assert_eq!(s.processes[1].duty_pct.value, Some(10.0));
        let g = &s.groups[0];
        assert_eq!(g.age_s.value, Some(3600), "the root's age");
        assert!(g.age_s.source.starts_with("root process"));
        assert_eq!(g.cpu_time_s.value, Some(96.0));
        assert!((g.duty_pct.value.unwrap() - 96.0 / 3600.0 * 100.0).abs() < 1e-9);
    }

    #[test]
    fn unknown_inputs_stay_unavailable_never_zero() {
        let mut p = proc(1, 100);
        p.id.start_time = 0;
        p.cpu_time_s = Measured::default();
        p.idle_for_s = Measured::unavailable("idle tracker", "no CPU data");
        let s = one(p, GroupKind::Other, |_| {});
        let p = &s.processes[0];
        assert_eq!(p.age_s.value, None);
        assert_eq!(p.age_s.unavailable_reason(), Some("start time unknown"));
        assert_eq!(
            p.cpu_time_s.unavailable_reason(),
            Some("not reported by this source")
        );
        assert_eq!(p.duty_pct.value, None);
        assert_eq!(p.idle_rent_gib_h.value, None);
        assert_eq!(p.idle_rent_gib_h.unavailable_reason(), Some("no CPU data"));
        let g = &s.groups[0];
        assert_eq!(
            (g.age_s.value, g.cpu_time_s.value, g.duty_pct.value),
            (None, None, None)
        );
        assert_eq!(g.idle_rent_gib_h.value, None);
    }

    #[test]
    fn group_age_falls_back_to_the_oldest_member() {
        let a = proc(1, 100);
        let b = proc(2, 900);
        let mut g = group("g", GroupKind::Other, &[&a, &b]);
        g.root = None;
        let mut s = snap(vec![a, b], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        assert_eq!(s.groups[0].age_s.value, Some(900));
        assert!(s.groups[0].age_s.source.starts_with("oldest member"));
    }

    #[test]
    fn idle_rent_is_gib_hours_and_an_estimate() {
        // 2 GiB idle for 5 h = 10 GiB·h; a member idle for less than the rent threshold adds nothing.
        let mut a = proc(1, 10 * H);
        a.idle_for_s = Measured::estimate(5 * H, "test");
        let mut b = proc(2, 10 * H);
        b.idle_for_s = Measured::estimate(60, "test");
        let g = group("g", GroupKind::Other, &[&a, &b]);
        let mut s = snap(vec![a, b], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        assert_eq!(s.processes[0].idle_rent_gib_h.value, Some(10.0));
        assert_eq!(s.processes[0].idle_rent_gib_h.quality, Quality::Estimate);
        assert_eq!(s.processes[1].idle_rent_gib_h.value, Some(0.0));
        let g = &s.groups[0];
        assert_eq!(g.idle_rent_gib_h.value, Some(10.0));
        assert_eq!(g.idle_rent_gib_h.quality, Quality::Estimate);
        assert_eq!(g.longest_idle_s, Some(5 * H));
        assert_eq!(g.longest_idle.map(|p| p.pid), Some(1));
    }

    #[test]
    fn idle_time_is_capped_by_age() {
        let mut p = proc(1, 100);
        p.idle_for_s = Measured::estimate(5_000, "test");
        let s = one(p, GroupKind::Other, |_| {});
        assert_eq!(s.processes[0].idle_for_s.value, Some(100));
    }

    /// One row per signal: the evidence it produces, its weight and whether it alone makes a group stale.
    #[test]
    fn signal_table() {
        type Edit = fn(&mut Process, &mut Group);
        let rows: [(StaleSignal, Edit, f64, bool, &str); 8] = [
            (
                StaleSignal::CwdMissing,
                |p, _| p.cwd_missing = Some(true),
                0.6,
                true,
                "p1 (pid 1) runs in a working directory that no longer exists",
            ),
            (
                StaleSignal::ExeDeleted,
                |p, _| p.exe_change = Some(ExeChange::Deleted),
                0.45,
                false,
                "p1 (pid 1) runs an executable that was deleted after it started",
            ),
            (
                StaleSignal::ExeReplaced,
                |p, _| p.exe_change = Some(ExeChange::Replaced),
                0.35,
                false,
                "p1 (pid 1) runs an executable that was replaced after it started (still the old version)",
            ),
            (
                StaleSignal::Stopped,
                |p, _| p.state = ProcState::Stopped,
                0.5,
                true,
                "p1 (pid 1) is stopped (suspended, state T)",
            ),
            (
                StaleSignal::Orphaned,
                |_, g| g.orphan = true,
                0.6,
                true,
                "orphaned: the agent session or tool that started it is gone",
            ),
            (
                StaleSignal::IdleLong,
                |_, g| g.idle_for_s = Some(4 * H),
                0.3,
                false,
                "idle for 4h (threshold 4h)",
            ),
            (
                StaleSignal::TranscriptQuiet,
                |p, g| {
                    g.kind = GroupKind::AgentSession;
                    p.transcript_mtime_ms = Measured::exact(NOW - 12 * H * 1000, "test");
                },
                0.4,
                false,
                "session transcript not modified for 12h (threshold 12h)",
            ),
            (
                StaleSignal::ListeningNoClients,
                |p, _| p.listening_no_clients = Some(true),
                0.3,
                false,
                "p1 (pid 1) listens on a port with no clients",
            ),
        ];
        for (signal, edit, weight, stale, sentence) in rows {
            let mut p = proc(1, 100 * H);
            let mut g = group("g", GroupKind::Other, &[&p]);
            edit(&mut p, &mut g);
            let mut s = snap(vec![p], vec![g]);
            apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
            let st = &s.groups[0].staleness;
            assert_eq!(st.evidence.len(), 1, "{signal:?}: {st:?}");
            let e = &st.evidence[0];
            assert_eq!(e.signal, signal);
            assert!(
                (e.weight - weight).abs() < 1e-9,
                "{signal:?}: weight {}",
                e.weight
            );
            assert!((st.score - weight).abs() < 1e-9, "{signal:?}: score {}", st.score);
            assert_eq!(st.stale, stale, "{signal:?}");
            assert_eq!(e.sentence, sentence);
        }
    }

    #[test]
    fn no_evidence_means_score_zero_and_not_stale() {
        let s = one(proc(1, 100 * H), GroupKind::Other, |_| {});
        assert_eq!(s.groups[0].staleness, Staleness::default());
        assert!(ranked(&s).is_empty());
    }

    #[test]
    fn evidence_combines_as_noisy_or_strongest_first() {
        let mut p = proc(1, 100 * H);
        p.exe_change = Some(ExeChange::Replaced);
        p.cwd_missing = Some(true);
        let s = one(p, GroupKind::Other, |g| g.idle_for_s = Some(4 * H));
        let st = &s.groups[0].staleness;
        let signals: Vec<StaleSignal> = st.evidence.iter().map(|e| e.signal).collect();
        assert_eq!(
            signals,
            vec![
                StaleSignal::CwdMissing,
                StaleSignal::ExeReplaced,
                StaleSignal::IdleLong
            ]
        );
        let want = 1.0 - 0.4 * 0.65 * 0.7;
        assert!((st.score - want).abs() < 1e-9);
        assert!(st.stale);
        assert!(st.score < 1.0);
    }

    #[test]
    fn duration_signals_grow_with_the_duration_up_to_twice_the_base() {
        for (idle_h, want) in [(4, 0.3), (8, 0.4), (16, 0.5), (32, 0.6), (1000, 0.6)] {
            let s = one(proc(1, 2000 * H), GroupKind::Other, |g| {
                g.idle_for_s = Some(idle_h * H)
            });
            let w = s.groups[0].staleness.evidence[0].weight;
            assert!((w - want).abs() < 1e-9, "{idle_h} h: {w}");
        }
        // below the threshold: no evidence at all
        let s = one(proc(1, 2000 * H), GroupKind::Other, |g| {
            g.idle_for_s = Some(4 * H - 1)
        });
        assert!(s.groups[0].staleness.evidence.is_empty());
        // 32 h idle alone is enough to be stale
        let s = one(proc(1, 2000 * H), GroupKind::Other, |g| {
            g.idle_for_s = Some(32 * H)
        });
        assert!(s.groups[0].staleness.stale);
    }

    #[test]
    fn thresholds_come_from_the_config() {
        let p = proc(1, 100 * H);
        let mut g = group("g", GroupKind::Other, &[&p]);
        g.idle_for_s = Some(H);
        let mut s = snap(vec![p], vec![g]);
        let cfg = StalenessConfig {
            idle_s: H,
            stale_score: 0.25,
            ..Default::default()
        };
        apply(&mut s, &cfg, &BTreeMap::new());
        let st = &s.groups[0].staleness;
        assert_eq!(st.evidence[0].sentence, "idle for 1h (threshold 1h)");
        assert!(st.stale, "0.3 ≥ 0.25");
        // idle_s = 0 turns the signal off
        let cfg = StalenessConfig {
            idle_s: 0,
            ..Default::default()
        };
        apply(&mut s, &cfg, &BTreeMap::new());
        assert!(s.groups[0].staleness.evidence.is_empty());
    }

    #[test]
    fn young_groups_are_scored_but_never_flagged() {
        let mut p = proc(1, 60);
        p.cwd_missing = Some(true);
        let s = one(p, GroupKind::Other, |_| {});
        let st = &s.groups[0].staleness;
        assert!((st.score - 0.6).abs() < 1e-9);
        assert!(!st.stale, "younger than min_age_s");
    }

    #[test]
    fn protected_system_and_self_groups_are_never_scored() {
        for edit in [
            (|g: &mut Group| g.protected = true) as fn(&mut Group),
            |g| g.is_self = true,
            |g| g.kind = GroupKind::System,
        ] {
            let mut p = proc(1, 100 * H);
            p.cwd_missing = Some(true);
            p.state = ProcState::Stopped;
            let s = one(p, GroupKind::Other, |g| {
                g.orphan = true;
                edit(g)
            });
            assert_eq!(s.groups[0].staleness, Staleness::default());
        }
    }

    #[test]
    fn member_signals_count_members_and_weigh_by_share() {
        let root = proc(1, 100 * H);
        let mut a = proc(2, 100 * H);
        a.state = ProcState::Stopped;
        let b = proc(3, 100 * H);
        let c = proc(4, 100 * H);
        let g = group("g", GroupKind::Other, &[&root, &a, &b, &c]);
        let mut s = snap(vec![root, a, b, c], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        let e = &s.groups[0].staleness.evidence[0];
        // 1 of 4 members, not the root: half the base weight (the floor)
        assert!((e.weight - 0.25).abs() < 1e-9);
        assert_eq!(e.sentence, "p2 (pid 2) is stopped (suspended, state T)");
        assert_eq!((e.pid, e.members), (Some(2), 1));

        // three of four, including the root: full weight, counted sentence
        for p in s.processes.iter_mut().take(3) {
            p.state = ProcState::Stopped;
        }
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        let e = &s.groups[0].staleness.evidence[0];
        assert!((e.weight - 0.5).abs() < 1e-9);
        assert_eq!(e.sentence, "3 of 4 processes are stopped (suspended, state T)");
        assert_eq!((e.pid, e.members), (None, 3));
    }

    #[test]
    fn transcript_signal_is_for_agent_sessions_only() {
        let mut p = proc(1, 100 * H);
        p.transcript_mtime_ms = Measured::exact(NOW - 20 * H * 1000, "test");
        let s = one(p.clone(), GroupKind::App, |_| {});
        assert!(s.groups[0].staleness.evidence.is_empty());
        let s = one(p, GroupKind::AgentSession, |_| {});
        assert_eq!(
            s.groups[0].staleness.evidence[0].signal,
            StaleSignal::TranscriptQuiet
        );
        // a process without a transcript gets a reason, not a zero
        let s = one(proc(1, 100), GroupKind::AgentSession, |_| {});
        assert_eq!(
            s.processes[0].transcript_mtime_ms.unavailable_reason(),
            Some("not an agent session root")
        );
    }

    fn leftovers() -> Snapshot {
        let live_root = proc(1, 10 * H);
        let a = proc(2, 9 * H);
        let mut b = proc(3, 8 * H);
        b.mem.footprint_or_pss = Measured::exact(5 << 30, "test");
        let c = proc(4, 7 * H);
        let d = proc(5, 7 * H);
        let live = group("agent:claude-code:1", GroupKind::AgentSession, &[&live_root]);
        let mut ga = group("daemon:a:2", GroupKind::BuildDaemon, &[&a]);
        ga.owner_group = Some("agent:deadbeef0001".into());
        ga.orphan = true;
        let mut gb = group("other:b:3", GroupKind::Other, &[&b]);
        gb.owner_group = Some("agent:deadbeef0001".into());
        let mut gc = group("other:c:4", GroupKind::Other, &[&c]);
        gc.owner_group = Some("agent:feedface0002".into());
        // owned by a live session: not a cohort
        let mut gd = group("other:d:5", GroupKind::Other, &[&d]);
        gd.owner_group = Some("agent:claude-code:1".into());
        snap(vec![live_root, a, b, c, d], vec![live, ga, gb, gc, gd])
    }

    #[test]
    fn cohorts_bucket_leftovers_by_the_session_that_ended() {
        let mut s = leftovers();
        let mut ended = BTreeMap::new();
        ended.insert(
            "agent:deadbeef0001".to_string(),
            EndedSession {
                label: "Claude Code".into(),
                last_seen_ms: Some(NOW - 3 * H * 1000),
            },
        );
        apply(&mut s, &StalenessConfig::default(), &ended);
        assert_eq!(s.cohorts.len(), 2);
        let c = &s.cohorts[0];
        assert_eq!(c.id, "agent:deadbeef0001");
        assert_eq!(c.label, "Claude Code");
        assert_eq!(c.ended_at_ms.value, Some(NOW - 3 * H * 1000));
        assert_eq!(c.ended_at_ms.quality, Quality::Estimate);
        assert_eq!(c.group_ids, vec!["other:b:3", "daemon:a:2"], "largest first");
        assert_eq!(c.footprint.value, Some(7 << 30));
        assert_eq!(c.process_count, 2);
        assert_eq!(c.sentence, "left by the Claude Code session that ended 3h ago");
        // no journal data: still a cohort, the end time is unavailable with a reason
        let c = &s.cohorts[1];
        assert_eq!(c.id, "agent:feedface0002");
        assert_eq!(c.ended_at_ms.value, None);
        assert!(c.ended_at_ms.unavailable_reason().is_some());
        assert_eq!(c.sentence, "left by an agent session that has ended");
        // groups carry their cohort; the live session's child does not
        let cohort = |id: &str| s.group(id).unwrap().cohort.clone();
        assert_eq!(cohort("daemon:a:2").as_deref(), Some("agent:deadbeef0001"));
        assert_eq!(cohort("other:d:5"), None);
        assert_eq!(cohort("agent:claude-code:1"), None);
        // the orphan's evidence names the session
        let ev = &s.group("daemon:a:2").unwrap().staleness.evidence[0];
        assert_eq!(
            ev.sentence,
            "orphaned: left by the Claude Code session that ended 3h ago"
        );
    }

    #[test]
    fn duplicates_are_same_fingerprint_in_the_same_project() {
        let mut procs = Vec::new();
        let mut groups = Vec::new();
        for (pid, age, project, fp) in [
            (1u32, 500, Some("/w/app"), "gradle"),
            (2, 900, Some("/w/app"), "gradle"),
            (3, 100, Some("/w/app"), "gradle"),
            (4, 100, Some("/w/other"), "gradle"),
            (5, 100, Some("/w/app"), "tsserver"),
            (6, 100, None, "nop"),
            (7, 100, None, "nop"),
        ] {
            let mut p = proc(pid, age);
            p.project = project.map(str::to_string);
            let mut g = group(&format!("g{pid}"), GroupKind::BuildDaemon, &[&p]);
            g.fingerprint = fp.into();
            procs.push(p);
            groups.push(g);
        }
        let mut s = snap(procs, groups);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        assert_eq!(s.duplicates.len(), 1, "{:?}", s.duplicates);
        let d = &s.duplicates[0];
        assert_eq!((d.fingerprint.as_str(), d.project.as_str()), ("gradle", "/w/app"));
        assert_eq!(d.group_ids, vec!["g2", "g1", "g3"], "oldest first");
        assert_eq!(d.footprint.value, Some(6 << 30));
        assert_eq!(d.extra_footprint.value, Some(4 << 30));
        assert_eq!(d.extra_footprint.quality, Quality::Estimate);
        assert_eq!(s.group("g1").unwrap().project.as_deref(), Some("/w/app"));
    }

    #[test]
    fn group_project_prefers_the_root_then_the_majority() {
        let mut root = proc(1, 100);
        let mut a = proc(2, 100);
        let mut b = proc(3, 100);
        a.project = Some("/w/x".into());
        b.project = Some("/w/x".into());
        let g = group("g", GroupKind::Other, &[&root, &a, &b]);
        let mut s = snap(vec![root.clone(), a.clone(), b.clone()], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        assert_eq!(s.groups[0].project.as_deref(), Some("/w/x"));
        root.project = Some("/w/root".into());
        let g = group("g", GroupKind::Other, &[&root, &a, &b]);
        let mut s = snap(vec![root, a, b], vec![g]);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        assert_eq!(s.groups[0].project.as_deref(), Some("/w/root"));
    }

    #[test]
    fn ranking_is_deterministic_and_stale_first() {
        let mut a = proc(1, 100 * H);
        a.cwd_missing = Some(true);
        let mut b = proc(2, 100 * H);
        b.exe_change = Some(ExeChange::Replaced);
        let mut c = proc(3, 100 * H);
        c.cwd_missing = Some(true);
        c.mem.footprint_or_pss = Measured::exact(9 << 30, "test");
        let quiet = proc(4, 100 * H);
        let groups = vec![
            group("a", GroupKind::Other, &[&a]),
            group("b", GroupKind::Other, &[&b]),
            group("c", GroupKind::Other, &[&c]),
            group("quiet", GroupKind::Other, &[&quiet]),
        ];
        let mut s = snap(vec![a, b, c, quiet], groups);
        apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
        let ids: Vec<&str> = ranked(&s).iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, vec!["c", "a", "b"], "same score: larger footprint first");
        let again = {
            let mut t = s.clone();
            apply(&mut t, &StalenessConfig::default(), &BTreeMap::new());
            t
        };
        assert_eq!(again, s, "apply is idempotent");
    }

    #[test]
    fn uncomputed_fields_are_not_serialized() {
        let s = snap(vec![proc(1, 100)], vec![group("g", GroupKind::Other, &[])]);
        let mut p = s.processes[0].clone();
        p.cpu_time_s = Measured::default();
        let j = serde_json::to_value(&p).unwrap();
        for k in [
            "age_s",
            "cpu_time_s",
            "duty_pct",
            "idle_rent_gib_h",
            "cwd_missing",
            "project",
        ] {
            assert!(j.get(k).is_none(), "{k} serialized before apply");
        }
        let j = serde_json::to_value(&s.groups[0]).unwrap();
        for k in [
            "age_s",
            "staleness",
            "cohort",
            "idle_rent_gib_h",
            "longest_idle_s",
        ] {
            assert!(j.get(k).is_none(), "{k} serialized before apply");
        }
        let j = serde_json::to_value(&s).unwrap();
        assert!(j.get("cohorts").is_none() && j.get("duplicates").is_none());
        // …and after apply they are there and round-trip
        let mut t = s.clone();
        apply(&mut t, &StalenessConfig::default(), &BTreeMap::new());
        let j = serde_json::to_string(&t).unwrap();
        assert!(j.contains("\"age_s\"") && j.contains("\"duty_pct\""));
        let back: Snapshot = serde_json::from_str(&j).unwrap();
        assert_eq!(back, t);
    }
}
