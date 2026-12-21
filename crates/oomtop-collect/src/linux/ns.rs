//! Linux namespaces and container/limited cgroups for the `linux.procs` Source (SPEC §8.3, §11).
//!
//! **Namespaces.** `readlink /proc/<pid>/ns/{pid,net,mnt,user,uts,ipc,cgroup}` for the processes whose
//! private files are readable (the kernel's ptrace-read check), stored as one synthetic record per pid,
//! `<pid>/@ns` = the seven link targets, one per line (`net:[4026531840]`). Cached per `(pid, starttime)`
//! and re-read every [`NS_RESCAN_MS`]; at most [`NS_NEW_PER_SAMPLE`] processes are read per sample, the
//! rest on the next one (`@status/ns` says so).
//!
//! **cgroups.** Every [`CG_DISCOVERY_MS`] the distinct cgroup v2 paths of all listed processes (and their
//! ancestors) get `memory.max` / `memory.high` read; the ones with a limit, plus container and kubelet
//! pod/container cgroups, are *watched* (at most [`CG_MAX_WATCH`], limited ones first). Each sample reads
//! the watched cgroups' `memory.current`, `memory.events`, `memory.peak`, `memory.swap.current` and the
//! `inactive_file` / `anon` / `file` lines of `memory.stat`, under the usual absolute keys
//! (`/sys/fs/cgroup/<path>/memory.current`), and re-emits the cached limits. All of these files are
//! world-readable; nothing needs root. `@cgroups/at` holds the read time.
//!
//! The decoder ([`decode_into`]) is pure and runs on every OS.

use super::parse::{cgroup_ancestors, cgroup_v2_path, parse_space_kv, parse_u64};
use super::smaps::ProcKey;
use super::Reader;
use crate::decode::PartialSnapshot;
use crate::raw::LinuxFilesRaw;
use oomtop_core::attribution::{parse_cgroup, parse_kube_cgroup, CgroupScope};
use oomtop_core::forecast::parse_memory_events;
use oomtop_core::limits::CgroupMem;
use oomtop_core::namespaces::parse_ns_links;
use oomtop_core::SourceStatus;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// `/proc/<pid>/ns/*` links read.
pub const NS_LINKS: [&str; 7] = ["pid", "net", "mnt", "user", "uts", "ipc", "cgroup"];
/// Synthetic per-pid key with the link targets.
pub const NS_KEY: &str = "@ns";
/// Read time of the cgroup files (ms since the epoch).
pub const CG_AT_KEY: &str = "@cgroups/at";
pub const NS_RESCAN_MS: u64 = 60_000;
pub const NS_NEW_PER_SAMPLE: usize = 512;
pub const CG_DISCOVERY_MS: u64 = 10_000;
/// cgroup directories whose limits are read per discovery pass.
pub const CG_MAX_DISCOVER: usize = 512;
/// cgroups whose usage is read every sample.
pub const CG_MAX_WATCH: usize = 96;
/// `memory.stat` lines kept.
#[cfg_attr(not(unix), allow(dead_code))]
const STAT_KEYS: [&str; 3] = ["anon", "file", "inactive_file"];
const CG_ROOT: &str = "/sys/fs/cgroup";

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub(crate) struct IsolationReader {
    ns: HashMap<ProcKey, (u64, String)>,
    /// path → (memory.max, memory.high) raw text (None = file absent).
    limits: BTreeMap<String, (Option<String>, Option<String>)>,
    watched: Vec<String>,
    discovered_ms: Option<u64>,
}

/// Container / kubelet cgroups get watched even without a limit (the cluster tree shows their memory).
#[cfg_attr(not(unix), allow(dead_code))]
fn is_container_cgroup(path: &str) -> bool {
    parse_kube_cgroup(path).is_some() || matches!(parse_cgroup(path), Some(CgroupScope::Container { .. }))
}

#[cfg_attr(not(unix), allow(dead_code))]
fn limited(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|t| parse_u64(t).is_some())
}

#[cfg_attr(not(unix), allow(dead_code))]
impl IsolationReader {
    /// Namespaces of `readable` processes, then the cgroup pass. `cgroups` = each listed process's cgroup v2
    /// path (all processes: `/proc/<pid>/cgroup` is world-readable).
    pub(crate) fn read(
        &mut self,
        r: &mut Reader<'_>,
        now: u64,
        readable: &[ProcKey],
        complete_listing: bool,
    ) {
        self.read_ns(r, now, readable, complete_listing);
        self.read_cgroups(r, now);
    }

    fn read_ns(&mut self, r: &mut Reader<'_>, now: u64, readable: &[ProcKey], complete_listing: bool) {
        let mut fresh = 0usize;
        let mut deferred = 0usize;
        let mut readable_any = false;
        for key in readable {
            let due = self
                .ns
                .get(key)
                .is_none_or(|(at, _)| now.saturating_sub(*at) >= NS_RESCAN_MS);
            if due {
                if fresh >= NS_NEW_PER_SAMPLE || r.spent(0.9) {
                    deferred += 1;
                } else {
                    fresh += 1;
                    let mut text = String::new();
                    for l in NS_LINKS {
                        if let Ok(t) = std::fs::read_link(r.roots.proc_path(&format!("{}/ns/{l}", key.0))) {
                            text.push_str(&t.to_string_lossy());
                            text.push('\n');
                        }
                    }
                    if text.is_empty() {
                        // Exited or not ours after all: remember the attempt so it is not retried at once.
                        self.ns.insert(*key, (now, String::new()));
                    } else {
                        self.ns.insert(*key, (now, text));
                    }
                }
            }
            if let Some((_, t)) = self.ns.get(key).filter(|(_, t)| !t.is_empty()) {
                readable_any = true;
                r.raw.files.insert(format!("{}/{NS_KEY}", key.0), t.clone());
            }
        }
        if deferred > 0 {
            r.raw.files.insert(
                super::keys::status("ns"),
                format!("partial: time budget; namespaces of {deferred} processes deferred"),
            );
        } else if !readable_any && !readable.is_empty() {
            r.raw.files.insert(
                super::keys::status("ns"),
                "unavailable: /proc/<pid>/ns links not readable".into(),
            );
        }
        if complete_listing {
            let alive: BTreeSet<ProcKey> = readable.iter().copied().collect();
            self.ns.retain(|k, _| alive.contains(k));
        }
    }

    fn read_cgroups(&mut self, r: &mut Reader<'_>, now: u64) {
        if r.roots.fs.is_none() {
            return;
        }
        let due = self
            .discovered_ms
            .is_none_or(|t| now.saturating_sub(t) >= CG_DISCOVERY_MS || now < t);
        if due && !r.spent(0.8) {
            self.discover(r, now);
        }
        let mut n = 0usize;
        for path in &self.watched {
            if r.spent(0.95) {
                r.raw.files.insert(
                    super::keys::status("cgroups"),
                    format!(
                        "partial: time budget; {} of {} cgroups read",
                        n,
                        self.watched.len()
                    ),
                );
                break;
            }
            n += 1;
            let base = format!("{CG_ROOT}{path}");
            if let Some((max, high)) = self.limits.get(path) {
                if let Some(m) = max {
                    r.raw.files.insert(format!("{base}/memory.max"), m.clone());
                }
                if let Some(h) = high {
                    r.raw.files.insert(format!("{base}/memory.high"), h.clone());
                }
            }
            if r.abs(&format!("{base}/memory.current")).is_none() {
                continue;
            }
            for f in ["memory.events", "memory.peak", "memory.swap.current"] {
                r.abs(&format!("{base}/{f}"));
            }
            if let Some(p) = r.roots.fs_path(&format!("{base}/memory.stat")) {
                if let Ok(t) = super::read_text(&p) {
                    let kept: String = t
                        .lines()
                        .filter(|l| STAT_KEYS.contains(&l.split_whitespace().next().unwrap_or("")))
                        .map(|l| format!("{l}\n"))
                        .collect();
                    r.raw.files.insert(format!("{base}/memory.stat"), kept);
                }
            }
        }
        if n > 0 {
            r.raw.files.insert(CG_AT_KEY.into(), format!("{now}\n"));
        }
    }

    fn discover(&mut self, r: &mut Reader<'_>, now: u64) {
        let mut paths: BTreeSet<String> = BTreeSet::new();
        for (k, v) in r.raw.files.iter() {
            if k.ends_with("/cgroup") && !k.starts_with('/') && !k.starts_with('@') {
                if let Some(p) = cgroup_v2_path(v) {
                    paths.insert(p);
                }
            }
        }
        // Container and kubelet cgroups first (the tree needs them), then everything else, shortest first.
        let mut cands: Vec<String> = paths
            .iter()
            .flat_map(|p| cgroup_ancestors(p))
            .filter(|p| !p.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        cands.sort_by_key(|p| (!is_container_cgroup(p), p.matches('/').count(), p.clone()));
        let mut limits = BTreeMap::new();
        let mut cut = false;
        for p in cands.into_iter().take(CG_MAX_DISCOVER) {
            if r.spent(0.8) {
                cut = true;
                break;
            }
            let read = |f: &str| {
                r.roots
                    .fs_path(&format!("{CG_ROOT}{p}/{f}"))
                    .and_then(|path| super::read_text(&path).ok())
            };
            let max = read("memory.max");
            let high = read("memory.high");
            limits.insert(p, (max, high));
        }
        if cut {
            // Keep what an earlier pass knew about the rest.
            for (k, v) in std::mem::take(&mut self.limits) {
                limits.entry(k).or_insert(v);
            }
        }
        let mut watched: Vec<(u8, String)> = limits
            .iter()
            .filter_map(|(p, (max, high))| {
                if limited(max) || limited(high) {
                    Some((0, p.clone()))
                } else if is_container_cgroup(p) && max.is_some() {
                    Some((1, p.clone()))
                } else {
                    None
                }
            })
            .collect();
        watched.sort();
        let total = watched.len();
        self.watched = watched.into_iter().take(CG_MAX_WATCH).map(|(_, p)| p).collect();
        if total > CG_MAX_WATCH {
            r.raw.files.insert(
                super::keys::status("cgroups"),
                format!("partial: watching {CG_MAX_WATCH} of {total} container/limited cgroups"),
            );
        }
        self.limits = limits;
        self.discovered_ms = Some(now);
    }
}

/// Decodes `<pid>/@ns` into `Process::ns` and the cgroup files into `PartialSnapshot::cgroups`, with the
/// `linux.ns` / `linux.cgroups` statuses. Pure.
pub fn decode_into(f: &LinuxFilesRaw, part: &mut PartialSnapshot) {
    let status_of = |name: &str| -> Option<SourceStatus> {
        let t = f.files.get(&super::keys::status(name))?.trim().to_string();
        Some(if let Some(r) = t.strip_prefix("unavailable:") {
            SourceStatus::Unavailable(r.trim().to_string())
        } else if let Some(r) = t.strip_prefix("partial:") {
            SourceStatus::Partial(r.trim().to_string())
        } else {
            SourceStatus::Available
        })
    };
    let mut any_ns = false;
    if let Some(procs) = part.processes.as_mut() {
        for p in procs.iter_mut() {
            if let Some(t) = f.files.get(&format!("{}/{NS_KEY}", p.id.pid)) {
                let ids = parse_ns_links(t);
                if !ids.is_empty() {
                    p.ns = Some(ids);
                    any_ns = true;
                }
            }
        }
    }
    // Fixtures recorded before namespaces were collected carry neither: no status rather than a false
    // "unavailable".
    if let Some(st) = status_of("ns").or(any_ns.then_some(SourceStatus::Available)) {
        part.status.insert("linux.ns".into(), st);
    }

    let at = f.files.get(CG_AT_KEY).and_then(|t| parse_u64(t)).unwrap_or(0);
    let mut by: BTreeMap<String, CgroupMem> = BTreeMap::new();
    let prefix = format!("{CG_ROOT}/");
    for (k, v) in f.files.range(prefix.clone()..) {
        if !k.starts_with(&prefix) {
            break;
        }
        let Some((dir, leaf)) = k.rsplit_once('/') else {
            continue;
        };
        if !leaf.starts_with("memory.") {
            continue;
        }
        let path = dir.trim_start_matches(CG_ROOT).to_string();
        let e = by.entry(path.clone()).or_insert_with(|| CgroupMem {
            path,
            at_ms: at,
            ..Default::default()
        });
        match leaf {
            "memory.current" => e.current = parse_u64(v),
            "memory.max" => {
                e.limits_read = true;
                e.max = parse_u64(v);
            }
            "memory.high" => {
                e.limits_read = true;
                e.high = parse_u64(v);
            }
            "memory.peak" => e.peak = parse_u64(v),
            "memory.swap.current" => e.swap_current = parse_u64(v),
            "memory.events" => e.events = Some(parse_memory_events(v)),
            "memory.stat" => {
                let kv = parse_space_kv(v);
                e.inactive_file = kv.get("inactive_file").copied();
                e.anon = kv.get("anon").copied();
                e.file = kv.get("file").copied();
            }
            _ => {}
        }
    }
    // Only cgroups this pass watched (a current reading); the host source's own-cgroup files are not here.
    let cgroups: Vec<CgroupMem> = by.into_values().filter(|c| c.current.is_some()).collect();
    if f.files.contains_key(CG_AT_KEY) || status_of("cgroups").is_some() {
        part.status.insert(
            "linux.cgroups".into(),
            status_of("cgroups").unwrap_or(SourceStatus::Available),
        );
        part.cgroups = Some(cgroups);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::LinuxRoots;
    use oomtop_core::{ProcId, Process};
    use std::time::{Duration, Instant};

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let p = root.join(rel.trim_start_matches('/'));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    const CID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A fake tree: one container process with a 256 MiB limit, one systemd unit with MemoryHigh, one plain
    /// user process. Discovery watches the first two; the decoder rebuilds `CgroupMem` and the statuses.
    #[test]
    fn cgroups_are_discovered_watched_and_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ctr = format!("/system.slice/docker-{CID}.scope");
        let svc = "/system.slice/ollama.service";
        let user = "/user.slice/user-1000.slice/session-2.scope";
        for (base, max, high) in [
            (ctr.as_str(), "268435456\n", "max\n"),
            (svc, "max\n", "1073741824\n"),
            (user, "max\n", "max\n"),
            ("/system.slice", "max\n", "max\n"),
            ("/user.slice", "max\n", "max\n"),
            ("/user.slice/user-1000.slice", "max\n", "max\n"),
        ] {
            let b = format!("/sys/fs/cgroup{base}");
            write(root, &format!("{b}/memory.max"), max);
            write(root, &format!("{b}/memory.high"), high);
            write(root, &format!("{b}/memory.current"), "209715200\n");
            write(
                root,
                &format!("{b}/memory.events"),
                "low 0\nhigh 0\nmax 4\noom 1\noom_kill 1\n",
            );
            write(
                root,
                &format!("{b}/memory.stat"),
                "anon 150000000\nfile 59715200\nkernel 1\ninactive_file 52428800\n",
            );
        }
        let roots = LinuxRoots::under(root);
        let mut raw = LinuxFilesRaw::default();
        raw.files.insert("10/cgroup".into(), format!("0::{ctr}\n"));
        raw.files.insert("11/cgroup".into(), format!("0::{svc}\n"));
        raw.files.insert("12/cgroup".into(), format!("0::{user}\n"));
        let mut rd = IsolationReader::default();
        {
            let mut r = Reader::new(&mut raw, &roots, Instant::now(), Duration::from_secs(10));
            rd.read(&mut r, 1_000, &[], true);
        }
        assert_eq!(rd.watched.len(), 2, "{:?}", rd.watched);
        assert!(raw
            .files
            .contains_key(&format!("/sys/fs/cgroup{ctr}/memory.current")));
        assert!(!raw
            .files
            .contains_key(&format!("/sys/fs/cgroup{user}/memory.current")));
        let stat = &raw.files[&format!("/sys/fs/cgroup{ctr}/memory.stat")];
        assert!(!stat.contains("kernel"), "only the kept lines");
        let mut part = PartialSnapshot {
            processes: Some(vec![]),
            ..Default::default()
        };
        decode_into(&raw, &mut part);
        let cg = part.cgroups.unwrap();
        assert_eq!(cg.len(), 2);
        let c = cg.iter().find(|c| c.path == ctr).unwrap();
        assert_eq!(c.max, Some(256 << 20));
        assert_eq!(c.high, None);
        assert_eq!(c.working_set(), Some(209715200 - 52428800));
        assert_eq!(c.events.unwrap().oom_kill, 1);
        assert_eq!(c.at_ms, 1_000);
        let s = cg.iter().find(|c| c.path == svc).unwrap();
        assert_eq!((s.max, s.high), (None, Some(1 << 30)));
        assert_eq!(part.status["linux.cgroups"], SourceStatus::Available);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn own_namespaces_are_read() {
        let roots = LinuxRoots::system();
        let mut raw = LinuxFilesRaw::default();
        let me = std::process::id();
        let mut rd = IsolationReader::default();
        {
            let mut r = Reader::new(&mut raw, &roots, Instant::now(), Duration::from_secs(10));
            rd.read_ns(&mut r, 1, &[(me, 1)], true);
        }
        let t = &raw.files[&format!("{me}/{NS_KEY}")];
        assert!(parse_ns_links(t).net.is_some(), "{t}");
    }

    #[test]
    fn ns_records_decode_onto_processes() {
        let mut raw = LinuxFilesRaw::default();
        raw.files.insert(
            format!("7/{NS_KEY}"),
            "pid:[4026531836]\nnet:[4026532001]\nmnt:[4026531841]\n".into(),
        );
        let mut part = PartialSnapshot {
            processes: Some(vec![
                Process {
                    id: ProcId::new(7, 1),
                    ..Default::default()
                },
                Process {
                    id: ProcId::new(8, 1),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        };
        decode_into(&raw, &mut part);
        let ps = part.processes.unwrap();
        assert_eq!(ps[0].ns.unwrap().net, Some(4026532001));
        assert_eq!(ps[1].ns, None);
        assert_eq!(part.status["linux.ns"], SourceStatus::Available);
        assert!(part.cgroups.is_none(), "no cgroup pass in this sample");
    }

    #[test]
    fn ns_budget_defers() {
        let dir = tempfile::tempdir().unwrap();
        let roots = LinuxRoots::under(dir.path());
        let mut raw = LinuxFilesRaw::default();
        let keys: Vec<ProcKey> = (1..=(NS_NEW_PER_SAMPLE as u32 + 3)).map(|p| (p, 1)).collect();
        let mut rd = IsolationReader::default();
        {
            let mut r = Reader::new(&mut raw, &roots, Instant::now(), Duration::from_secs(10));
            rd.read_ns(&mut r, 1, &keys, true);
        }
        assert!(raw.files[&super::super::keys::status("ns")].contains("3 processes deferred"));
    }
}
