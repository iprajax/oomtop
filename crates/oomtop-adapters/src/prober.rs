//! Stateful probing with caches and budgets (SPEC §14: adapters must not blow the sampling budget).
//!
//! - weight-file scans (open files / maps) are cached per `ProcId` (servers 10 s, other large processes 30 s)
//!   and bounded per probe in count and time;
//! - GGUF-header KV estimates are cached per (file, ctx, KV type);
//! - vLLM token counters are kept to derive tok/s;
//! - container engines refresh every 10 s within a time budget, rotating which containers get stats;
//! - the Kubernetes adapter ([`crate::k8s`]) re-reads kubeconfig and calls callable (loopback plain-HTTP)
//!   contexts every 10 s, within two adapter timeouts, only when something Kubernetes-shaped runs.
//!
//! [`crate::probe`] uses one process-wide `Prober`, so callers get caching without holding state.

use crate::docker::{carry_over, engine_sockets, merge_engine, probe_engine, EngineProbe};
use crate::env::HostEnv;
use crate::models::{self, classify, merge_status};
use crate::sandboxes::{detect_sandboxes, detect_seatbelt, enrich_live, seatbelt_check};
use crate::weights::scan_process;
use crate::{Probe, ProbeOptions};
use oomtop_core::{ProcId, Snapshot, SourceStatus};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq)]
pub struct ProberConfig {
    /// Re-scan a model server's open/mapped files after this long.
    pub server_scan_ttl: Duration,
    /// Re-scan other large processes after this long.
    pub scan_ttl: Duration,
    /// Time budget for weight scans per probe.
    pub scan_budget: Duration,
    /// At most this many (uncached) processes are scanned per probe.
    pub max_scans: usize,
    /// Processes below this footprint are not scanned unless they are model servers.
    pub scan_min_footprint: u64,
    pub engine_refresh: Duration,
    /// Time budget per engine refresh (all engines).
    pub engine_budget: Duration,
    /// Containers that get stats per engine refresh.
    pub engine_max_stats: usize,
}

impl Default for ProberConfig {
    fn default() -> Self {
        ProberConfig {
            server_scan_ttl: Duration::from_secs(10),
            scan_ttl: Duration::from_secs(30),
            scan_budget: Duration::from_millis(25),
            max_scans: 16,
            scan_min_footprint: 512 * 1024 * 1024,
            engine_refresh: Duration::from_secs(10),
            // Engines refresh every 10 s; keep a refresh near the 200 ms adapter timeout so it never stalls a
            // frame for long (containers without fresh stats rotate into the next refresh).
            engine_budget: Duration::from_millis(300),
            engine_max_stats: 16,
        }
    }
}

/// First wait after a failed or timed-out probe of one server; doubles per consecutive failure.
pub const BACKOFF_BASE: Duration = Duration::from_secs(4);
/// Longest wait between probes of a failing server.
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// A server (or API socket) that is not asked again before `until`.
#[derive(Debug, Clone)]
pub(crate) struct Backoff {
    pub(crate) failures: u32,
    pub(crate) until: Instant,
    /// What the failed probe reported; shown unchanged while waiting.
    pub(crate) status: SourceStatus,
}

/// Records a failure of `id` and schedules the next attempt.
pub(crate) fn note_failure(map: &mut HashMap<ProcId, Backoff>, id: ProcId, status: SourceStatus) {
    let failures = map.get(&id).map_or(0, |b| b.failures).saturating_add(1);
    let delay = BACKOFF_BASE
        .saturating_mul(1u32 << (failures - 1).min(8))
        .min(BACKOFF_MAX);
    map.insert(
        id,
        Backoff {
            failures,
            until: Instant::now() + delay,
            status,
        },
    );
}

/// The stored status of `id` while it is still backing off.
pub(crate) fn backing_off(map: &HashMap<ProcId, Backoff>, id: ProcId) -> Option<&SourceStatus> {
    map.get(&id)
        .filter(|b| Instant::now() < b.until)
        .map(|b| &b.status)
}

/// Caches shared by the model-server adapters.
#[derive(Debug, Default)]
pub struct Caches {
    /// Servers whose API failed or timed out, with the time of the next attempt.
    pub(crate) backoff: HashMap<ProcId, Backoff>,
    /// Servers that answered but had an endpoint time out in this probe (set by the adapter, consumed by
    /// `models::detect`, which backs them off like a failure).
    pub(crate) slow: HashSet<ProcId>,
    /// `--host localhost` servers that answered on `[::1]` (tried first from then on).
    pub(crate) v6_localhost: HashSet<ProcId>,
    pub(crate) kv: HashMap<(String, u64, u64), Option<u64>>,
    pub(crate) vllm_prev: HashMap<ProcId, (Instant, f64)>,
    /// llama.cpp `(tokens_predicted_total, tokens_predicted_seconds_total)` of the previous probe.
    pub(crate) llama_prev: HashMap<ProcId, (f64, f64)>,
}

#[derive(Debug)]
struct Scan {
    at: Instant,
    files: Vec<String>,
}

#[derive(Debug, Default)]
struct EngineCache {
    at: Option<Instant>,
    engines: Vec<EngineProbe>,
    status: BTreeMap<String, SourceStatus>,
    rotation: usize,
}

/// Probes model servers and sandboxes with caching. One per sampling loop.
#[derive(Debug)]
pub struct Prober {
    cfg: ProberConfig,
    env: HostEnv,
    caches: Caches,
    scans: HashMap<ProcId, Scan>,
    engines: EngineCache,
    /// Seatbelt state per process (fixed after exec for tools; only definite answers are cached).
    seatbelt: HashMap<ProcId, bool>,
    /// Seatbelt sandboxes found so far, carried while their root lives. Not re-derived each probe: once
    /// reported, attribution moves their processes out of the agent session group that detection scans,
    /// so the next probe would miss them and the list (and the groups) would flip every other sample.
    seatbelt_found: Vec<oomtop_core::Sandbox>,
    /// Sandbox API sockets (Firecracker) that did not answer.
    sandbox_backoff: HashMap<ProcId, Backoff>,
    kube: KubeCache,
    /// `$KUBECONFIG` at construction (the kubeconfig search path).
    kubeconfig_var: Option<String>,
}

#[derive(Debug, Default)]
struct KubeCache {
    at: Option<Instant>,
    contexts: Vec<oomtop_core::cluster::KubeContextSummary>,
    data: Vec<oomtop_core::cluster::KubeApiData>,
    status: Option<SourceStatus>,
    /// Consecutive failed refreshes of live contexts (backs off like a model server).
    failures: u32,
    until: Option<Instant>,
}

impl Default for Prober {
    fn default() -> Self {
        Prober::new(ProberConfig::default(), HostEnv::from_env())
    }
}

impl Prober {
    pub fn new(cfg: ProberConfig, env: HostEnv) -> Prober {
        Prober {
            cfg,
            env,
            caches: Caches::default(),
            scans: HashMap::new(),
            engines: EngineCache::default(),
            seatbelt: HashMap::new(),
            seatbelt_found: Vec::new(),
            sandbox_backoff: HashMap::new(),
            kube: KubeCache::default(),
            kubeconfig_var: std::env::var("KUBECONFIG").ok(),
        }
    }

    pub fn env(&self) -> &HostEnv {
        &self.env
    }

    /// One probe of `snapshot` (groups should already be attributed so `group_id` / `started_by_group`
    /// can be filled). With `opts.http == false` nothing outside the snapshot is read.
    pub fn probe(&mut self, s: &Snapshot, opts: &ProbeOptions) -> Probe {
        let mut status = BTreeMap::new();
        let files = if opts.http {
            self.scan_weights(s)
        } else {
            BTreeMap::new()
        };
        let model_servers = models::detect(s, opts, &files, &mut self.caches, &self.env, &mut status);
        let mut sandboxes = detect_sandboxes(s);
        if opts.http {
            enrich_live(
                &mut sandboxes,
                s,
                &self.env,
                opts.effective_timeout(),
                &mut self.sandbox_backoff,
                &mut status,
            );
            self.engines(s, opts, &mut sandboxes, &mut status);
            self.kube(s, opts, &mut status);
            let carried = carry_seatbelt(&self.seatbelt_found, s);
            let known: Vec<oomtop_core::Sandbox> = sandboxes.iter().chain(&carried).cloned().collect();
            let cache = &mut self.seatbelt;
            let found = detect_seatbelt(s, &known, self.env.uid, |id| {
                if let Some(&v) = cache.get(&id) {
                    return Some(v);
                }
                let v = seatbelt_check(id);
                if let Some(v) = v {
                    cache.insert(id, v);
                }
                v
            });
            let mut seatbelt = carried;
            seatbelt.extend(found);
            seatbelt.sort_by(|a, b| a.id.cmp(&b.id));
            self.seatbelt_found = seatbelt.clone();
            sandboxes.extend(seatbelt);
        }
        self.gc(s);
        let (containers, kube_contexts, kube) = if opts.http {
            (
                self.engines
                    .engines
                    .iter()
                    .flat_map(|e| e.infos.iter().cloned())
                    .collect(),
                self.kube.contexts.clone(),
                self.kube.data.clone(),
            )
        } else {
            Default::default()
        };
        Probe {
            model_servers,
            sandboxes,
            status,
            process_model_files: files,
            containers,
            kube_contexts,
            kube,
        }
    }

    /// The Kubernetes adapter (SPEC §11, §13): kubeconfig verdicts and API data of callable contexts.
    fn kube(&mut self, s: &Snapshot, opts: &ProbeOptions, status: &mut BTreeMap<String, SourceStatus>) {
        use crate::k8s;
        let containers: Vec<oomtop_core::cluster::ContainerInfo> = self
            .engines
            .engines
            .iter()
            .flat_map(|e| e.infos.iter().cloned())
            .collect();
        if !k8s::wanted(s, &containers) {
            self.kube = KubeCache::default();
            return;
        }
        let due = self
            .kube
            .at
            .is_none_or(|t| t.elapsed() >= self.cfg.engine_refresh);
        if due {
            let paths = k8s::kubeconfig_paths(self.kubeconfig_var.as_deref(), self.env.home.as_deref());
            let (cfg, notes) = k8s::load_kubeconfig(&paths);
            let verdicts = k8s::judge(&cfg, &k8s::read_credential_file);
            self.kube.contexts = verdicts.iter().map(|v| v.summary()).collect();
            let live: Vec<&k8s::ContextVerdict> = verdicts
                .iter()
                .filter(|v| matches!(v.verdict, k8s::Verdict::Live { .. }))
                .take(k8s::MAX_LIVE_CONTEXTS)
                .collect();
            let backing_off = self.kube.until.is_some_and(|u| Instant::now() < u);
            let mut data = Vec::new();
            if !backing_off {
                let start = Instant::now();
                let budget = opts.effective_timeout() * 2;
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                for v in &live {
                    let left = budget.saturating_sub(start.elapsed());
                    if left.is_zero() {
                        break;
                    }
                    data.push(k8s::fetch(v, opts.effective_timeout(), left, now_ms));
                }
                let failed = !data.is_empty()
                    && data
                        .iter()
                        .all(|d| matches!(d.status, SourceStatus::Unavailable(_)));
                if failed {
                    self.kube.failures = self.kube.failures.saturating_add(1);
                    let delay = BACKOFF_BASE
                        .saturating_mul(1u32 << (self.kube.failures - 1).min(8))
                        .min(BACKOFF_MAX);
                    self.kube.until = Some(Instant::now() + delay);
                } else {
                    self.kube.failures = 0;
                    self.kube.until = None;
                }
                self.kube.data = data;
            }
            let n = self.kube.contexts.len();
            let local = self.kube.contexts.iter().filter(|c| c.local).count();
            let note = if notes.is_empty() {
                String::new()
            } else {
                format!("; {}", notes.join("; "))
            };
            self.kube.status = Some(if n == 0 {
                SourceStatus::Unavailable(format!(
                    "no kubeconfig contexts ({}){note}",
                    if paths.is_empty() {
                        "no kubeconfig path".to_string()
                    } else {
                        paths
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(":")
                    }
                ))
            } else if live.is_empty() {
                let why: Vec<String> = self
                    .kube
                    .contexts
                    .iter()
                    .filter(|c| c.local)
                    .take(3)
                    .map(|c| format!("{}: {}", c.name, c.verdict))
                    .collect();
                let why = if why.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", why.join("; "))
                };
                SourceStatus::Unavailable(format!("{n} contexts, {local} local, none callable{why}{note}"))
            } else if backing_off {
                SourceStatus::Partial("API failed recently; retrying later".into())
            } else {
                let bad: Vec<String> = self
                    .kube
                    .data
                    .iter()
                    .filter_map(|d| match &d.status {
                        SourceStatus::Available => None,
                        SourceStatus::Partial(r) | SourceStatus::Unavailable(r) => {
                            Some(format!("{}: {r}", d.context))
                        }
                    })
                    .collect();
                if bad.is_empty() {
                    SourceStatus::Available
                } else if bad.len() == self.kube.data.len() {
                    SourceStatus::Unavailable(bad.join("; "))
                } else {
                    SourceStatus::Partial(bad.join("; "))
                }
            });
            self.kube.at = Some(Instant::now());
        }
        if let Some(st) = &self.kube.status {
            status.insert("adapter.k8s".into(), st.clone());
        }
    }

    fn scan_weights(&mut self, s: &Snapshot) -> BTreeMap<ProcId, Vec<String>> {
        let now = Instant::now();
        let start = now;
        let servers: HashSet<ProcId> = s
            .processes
            .iter()
            .filter(|p| classify(p).is_some())
            .map(|p| p.id)
            .collect();
        // Children of servers (runners, workers) are scanned like servers.
        let server_pids: HashSet<u32> = servers.iter().map(|id| id.pid).collect();
        let mut cands: Vec<(bool, u64, ProcId)> = s
            .processes
            .iter()
            .filter(|p| self.env.uid.is_none() || p.uid.is_none() || p.uid == self.env.uid)
            .filter_map(|p| {
                let is_server = servers.contains(&p.id) || p.ppid.is_some_and(|pp| server_pids.contains(&pp));
                let fp = p.mem.footprint_or_pss.value.or(p.mem.resident.value).unwrap_or(0);
                (is_server || fp >= self.cfg.scan_min_footprint).then_some((is_server, fp, p.id))
            })
            .collect();
        cands.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut scanned = 0usize;
        let mut out = BTreeMap::new();
        for (is_server, _, id) in cands {
            let ttl = if is_server {
                self.cfg.server_scan_ttl
            } else {
                self.cfg.scan_ttl
            };
            let fresh = self
                .scans
                .get(&id)
                .is_some_and(|c| now.duration_since(c.at) < ttl);
            if !fresh {
                let left = self.cfg.scan_budget.saturating_sub(start.elapsed());
                if scanned >= self.cfg.max_scans || left.is_zero() {
                    // Keep a stale result rather than nothing.
                    if let Some(c) = self.scans.get(&id).filter(|c| !c.files.is_empty()) {
                        out.insert(id, c.files.clone());
                    }
                    continue;
                }
                scanned += 1;
                let files = scan_process(id.pid, left).unwrap_or_default();
                self.scans.insert(
                    id,
                    Scan {
                        at: Instant::now(),
                        files,
                    },
                );
            }
            if let Some(c) = self.scans.get(&id).filter(|c| !c.files.is_empty()) {
                out.insert(id, c.files.clone());
            }
        }
        out
    }

    fn engines(
        &mut self,
        s: &Snapshot,
        opts: &ProbeOptions,
        sandboxes: &mut Vec<oomtop_core::Sandbox>,
        status: &mut BTreeMap<String, SourceStatus>,
    ) {
        let due = self
            .engines
            .at
            .is_none_or(|t| t.elapsed() >= self.cfg.engine_refresh);
        if due {
            let sockets = engine_sockets(s, &self.env);
            let start = Instant::now();
            let mut engines = Vec::new();
            let mut st = BTreeMap::new();
            for ep in sockets {
                let left = self.cfg.engine_budget.saturating_sub(start.elapsed());
                let key = format!("adapter.{}", ep.runtime);
                if left.is_zero() {
                    merge_status(
                        &mut st,
                        key,
                        &SourceStatus::Partial("engine budget exceeded".into()),
                    );
                    continue;
                }
                match probe_engine(
                    &ep,
                    s,
                    &self.env,
                    opts.effective_timeout(),
                    left,
                    self.cfg.engine_max_stats,
                    self.engines.rotation,
                ) {
                    Ok(mut e) => {
                        // Containers that did not fit this round keep what the last round read.
                        if let Some(old) = self.engines.engines.iter().find(|o| o.socket == e.socket) {
                            carry_over(&mut e, old);
                        }
                        let s2 = if e.stats_skipped > 0 {
                            SourceStatus::Partial(format!(
                                "{} containers without fresh stats",
                                e.stats_skipped
                            ))
                        } else {
                            SourceStatus::Available
                        };
                        merge_status(&mut st, format!("adapter.{}", e.runtime), &s2);
                        engines.push(e);
                    }
                    Err(err) => merge_status(&mut st, key, &SourceStatus::Unavailable(err.to_string())),
                }
            }
            // Advance by what was actually read (the smallest engine's count), so every container gets its
            // turn even when the time budget, not `engine_max_stats`, is the limit.
            let step = engines
                .iter()
                .filter(|e| !e.containers.is_empty())
                .map(|e| e.stats_done)
                .min()
                .unwrap_or(self.cfg.engine_max_stats)
                .max(1);
            self.engines = EngineCache {
                at: Some(Instant::now()),
                engines,
                status: st,
                rotation: self.engines.rotation.wrapping_add(step),
            };
        }
        let alive: HashSet<ProcId> = s.processes.iter().map(|p| p.id).collect();
        for e in &self.engines.engines {
            let mut e = e.clone();
            for c in &mut e.containers {
                c.host_pids.retain(|id| alive.contains(id));
            }
            merge_engine(sandboxes, &e, s);
        }
        status.extend(self.engines.status.clone());
    }

    fn gc(&mut self, s: &Snapshot) {
        let alive: HashSet<ProcId> = s.processes.iter().map(|p| p.id).collect();
        self.scans.retain(|id, _| alive.contains(id));
        self.seatbelt.retain(|id, _| alive.contains(id));
        self.caches.vllm_prev.retain(|id, _| alive.contains(id));
        self.caches.llama_prev.retain(|id, _| alive.contains(id));
        self.caches.backoff.retain(|id, _| alive.contains(id));
        self.caches.slow.retain(|id| alive.contains(id));
        self.caches.v6_localhost.retain(|id| alive.contains(id));
        self.sandbox_backoff.retain(|id, _| alive.contains(id));
        if self.caches.kv.len() > 256 {
            self.caches.kv.clear();
        }
    }
}

/// Seatbelt sandboxes of an earlier probe that still hold: the root process is alive with the same
/// identity (a sandbox profile cannot be lifted, so the answer stands); members that exited are dropped.
fn carry_seatbelt(found: &[oomtop_core::Sandbox], s: &Snapshot) -> Vec<oomtop_core::Sandbox> {
    let alive: HashSet<ProcId> = s.processes.iter().map(|p| p.id).collect();
    found
        .iter()
        .filter(|sb| sb.host_pids.first().is_some_and(|root| alive.contains(root)))
        .map(|sb| {
            let mut sb = sb.clone();
            sb.host_pids.retain(|id| alive.contains(id));
            sb
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oomtop_core::{Measured, MemBreakdown, Process};

    #[test]
    fn offline_probe_reads_nothing_outside_the_snapshot() {
        let mut pr = Prober::new(ProberConfig::default(), HostEnv::default());
        let s = Snapshot {
            processes: vec![Process {
                id: ProcId::new(std::process::id(), 1),
                exe: "/x/llama-server".into(),
                cmdline: vec![
                    "llama-server".into(),
                    "-m".into(),
                    "/definitely/not/here.gguf".into(),
                ],
                mem: MemBreakdown {
                    footprint_or_pss: Measured::exact(8 << 30, "t"),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let p = pr.probe(
            &s,
            &ProbeOptions {
                http: false,
                ..Default::default()
            },
        );
        assert!(p.process_model_files.is_empty());
        assert_eq!(p.model_servers.len(), 1);
        assert_eq!(
            p.model_servers[0].models[0].weights_bytes.unavailable_reason(),
            Some("not probed (offline)")
        );
        assert!(pr.scans.is_empty());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn weight_scans_are_cached_and_bounded() {
        use std::os::unix::io::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.gguf");
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        f.set_len(crate::weights::MIN_WEIGHT_FILE_BYTES).unwrap();
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                0,
            )
        };
        assert_ne!(ptr, libc::MAP_FAILED);
        let me = ProcId::new(std::process::id(), 1);
        let s = Snapshot {
            processes: vec![Process {
                id: me,
                exe: "/usr/bin/python3".into(),
                cmdline: vec!["python3".into(), "app.py".into()],
                uid: None,
                mem: MemBreakdown {
                    footprint_or_pss: Measured::exact(1 << 30, "t"),
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut pr = Prober::new(ProberConfig::default(), HostEnv::default());
        let opts = ProbeOptions {
            timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let p1 = pr.probe(&s, &opts);
        let canon = std::fs::canonicalize(&path).unwrap().display().to_string();
        // (Parallel tests in this process may have other weight files open too.)
        assert!(
            p1.process_model_files
                .get(&me)
                .is_some_and(|f| f.contains(&canon)),
            "{p1:?}"
        );
        // Weight files make it a Generic model server.
        assert_eq!(p1.model_servers.len(), 1);
        assert_eq!(p1.model_servers[0].kind, oomtop_core::ModelServerKind::Generic);
        assert!(p1.model_servers[0]
            .models
            .iter()
            .any(|m| m.file.as_deref() == Some(canon.as_str())));
        let at = pr.scans[&me].at;
        let _p2 = pr.probe(&s, &opts);
        assert_eq!(pr.scans[&me].at, at, "second probe uses the cache");
        // Gone process → cache entry dropped.
        pr.probe(&Snapshot::default(), &opts);
        assert!(pr.scans.is_empty());
        unsafe { libc::munmap(ptr, 4096) };
    }

    /// Regression: seatbelt sandboxes flipped between found and empty every other sample, because once
    /// reported, attribution moved their processes out of the agent session group that detection scans.
    #[test]
    fn seatbelt_sandboxes_are_carried_while_their_root_lives() {
        use crate::sandboxes::detect_seatbelt;
        use oomtop_core::model::{Group, GroupKind, Member};
        let proc = |pid: u32, start: u64, ppid: u32| Process {
            id: ProcId::new(pid, start),
            ppid: Some(ppid),
            name: format!("p{pid}"),
            ..Default::default()
        };
        let member = |pid: u32| Member {
            id: ProcId::new(pid, 1),
            ..Default::default()
        };
        let mut s = Snapshot {
            processes: vec![proc(10, 1, 1), proc(20, 1, 10), proc(21, 1, 20)],
            ..Default::default()
        };
        // Sample 1: the sandboxed tree sits in the agent session, so detection finds it.
        s.groups = vec![Group {
            id: "agent:a".into(),
            kind: GroupKind::AgentSession,
            root: Some(ProcId::new(10, 1)),
            members: vec![member(10), member(20), member(21)],
            ..Default::default()
        }];
        let sandboxed = |id: ProcId| Some(id.pid != 10);
        let found = detect_seatbelt(&s, &[], None, sandboxed);
        assert_eq!(found.len(), 1);
        // Sample 2: attribution has made it a sandbox group: detection alone now finds nothing ...
        s.groups[0].members.truncate(1);
        s.groups.push(Group {
            id: "sandbox:seatbelt:20".into(),
            kind: GroupKind::Sandbox,
            root: Some(ProcId::new(20, 1)),
            members: vec![member(20), member(21)],
            ..Default::default()
        });
        assert!(detect_seatbelt(&s, &[], None, sandboxed).is_empty(), "the flip");
        // ... and the carried copy keeps it.
        let carried = carry_seatbelt(&found, &s);
        assert_eq!(carried, found);
        // A member that exited is dropped; the sandbox stays while its root lives.
        s.processes.retain(|p| p.id.pid != 21);
        let carried = carry_seatbelt(&found, &s);
        assert_eq!(carried[0].host_pids, vec![ProcId::new(20, 1)]);
        // A root that exited, or a new process reusing its pid, ends it.
        s.processes[1] = proc(20, 2, 10);
        assert!(carry_seatbelt(&found, &s).is_empty());
    }
}
