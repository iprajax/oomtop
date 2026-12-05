//! `linux.net`: sockets per process (SPEC §5 "Network"). I/O only; parsing is
//! [`crate::decode::net`].
//!
//! - `/proc/<pid>/fd/*` → `socket:[inode]` (readlink; the owner or root only, `man 5 proc`).
//! - `/proc/net/{tcp,tcp6,udp,udp6,unix}` — the tables of *oomtop's* network namespace (`/proc/net` is
//!   `/proc/self/net`). A process whose `/proc/<pid>/ns/net` differs lives in another namespace with its
//!   own tables: it is reported as a gap ("other network namespace") instead of being joined against
//!   the wrong tables.
//!
//! Budget (SPEC §6.2): the fd walk rotates through processes from where the previous read stopped until
//! [`READ_BUDGET`] is spent; the others keep their previous read (marked stale by the decoder). The tables
//! are read whole every time.

use super::{io_reason, list_dir, read_text, LinuxRoots};
use crate::raw::{names, LinuxNetRaw, LinuxProcSocketsRaw, RawPayload, RawSample};
use crate::{now_ms, Source, SourceError};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Most time one read may spend.
pub const READ_BUDGET: Duration = Duration::from_millis(25);
/// Descriptors walked per process at most.
const MAX_FDS: usize = 16_384;
pub const TABLES: [&str; 5] = ["tcp", "tcp6", "udp", "udp6", "unix"];

/// `socket:[12345]` → 12345.
pub fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

pub struct LinuxNetSource {
    roots: LinuxRoots,
    cache: HashMap<u32, LinuxProcSocketsRaw>,
    resume_at: Option<u32>,
    btime: Option<u64>,
    clk_tck: u64,
}

impl Default for LinuxNetSource {
    fn default() -> Self {
        Self::new(LinuxRoots::system())
    }
}

impl LinuxNetSource {
    pub fn new(roots: LinuxRoots) -> Self {
        LinuxNetSource {
            roots,
            cache: HashMap::new(),
            resume_at: None,
            btime: None,
            clk_tck: super::clk_tck(),
        }
    }

    fn read_proc(&self, pid: u32, self_ns: Option<&str>, end: Instant, now: u64) -> LinuxProcSocketsRaw {
        let dir = self.roots.proc_path(&pid.to_string());
        let mut out = LinuxProcSocketsRaw {
            pid,
            read_ms: now,
            ..Default::default()
        };
        match read_text(&dir.join("stat")) {
            Ok(t) => {
                out.start_ticks = crate::decode::linux::parse_stat(&t)
                    .map(|s| s.starttime)
                    .unwrap_or(0)
            }
            Err(e) => {
                out.error = Some(io_reason(&e));
                return out;
            }
        }
        if let Some(me) = self_ns {
            match std::fs::read_link(dir.join("ns/net")) {
                Ok(ns) => {
                    let ns = ns.to_string_lossy().into_owned();
                    if ns != me {
                        out.error = Some(format!(
                            "other network namespace ({ns}): its sockets are not in oomtop's tables"
                        ));
                        return out;
                    }
                }
                Err(e) => {
                    out.error = Some(io_reason(&e));
                    return out;
                }
            }
        }
        let rd = match std::fs::read_dir(dir.join("fd")) {
            Ok(rd) => rd,
            Err(e) => {
                out.error = Some(io_reason(&e));
                return out;
            }
        };
        for e in rd.flatten().take(MAX_FDS) {
            if Instant::now() > end {
                break;
            }
            if let Ok(t) = std::fs::read_link(e.path()) {
                if let Some(i) = t.to_str().and_then(socket_inode) {
                    out.inodes.push(i);
                }
            }
        }
        out.inodes.sort_unstable();
        out.inodes.dedup();
        out
    }
}

impl Source for LinuxNetSource {
    fn name(&self) -> &'static str {
        names::LINUX_NET
    }

    fn read(&mut self, budget: Duration) -> Result<RawSample, SourceError> {
        let start = Instant::now();
        let end = start + budget.min(READ_BUDGET);
        let taken = now_ms();
        let stat = read_text(&self.roots.proc_path("stat")).ok();
        let btime = super::pin_btime(&self.roots, stat.as_deref(), &mut self.btime);
        let mut raw = LinuxNetRaw {
            btime_s: btime,
            clk_tck: self.clk_tck,
            big_endian: cfg!(target_endian = "big"),
            ..Default::default()
        };
        for t in TABLES {
            match read_text(&self.roots.proc_path(&format!("net/{t}"))) {
                Ok(text) => {
                    raw.tables.insert(t.to_string(), text);
                }
                Err(e) => {
                    raw.missing.insert(t.to_string(), io_reason(&e));
                }
            }
        }
        if raw.tables.is_empty() {
            return Err(SourceError::Unavailable(format!(
                "{}/net not readable",
                self.roots.proc.display()
            )));
        }
        let self_ns = std::fs::read_link(self.roots.proc_path("self/ns/net"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let mut pids: Vec<u32> = list_dir(&self.roots.proc)
            .iter()
            .filter_map(|n| n.parse().ok())
            .collect();
        pids.sort_unstable();
        self.cache.retain(|pid, _| pids.binary_search(pid).is_ok());
        super::rotate_from(&mut pids, self.resume_at.take());
        for pid in &pids {
            if Instant::now() > end {
                raw.truncated = true;
                self.resume_at = Some(*pid);
                break;
            }
            let entry = self.read_proc(*pid, self_ns.as_deref(), end, taken);
            if entry.error.as_deref() == Some("not found")
                || entry.error.as_deref() == Some("no such process")
            {
                self.cache.remove(pid);
                continue;
            }
            // A reused pid: the start time changed (the new read replaces the old entry either way).
            self.cache.insert(*pid, entry);
        }
        raw.procs_total = pids.len() as u32;
        let mut procs: Vec<LinuxProcSocketsRaw> = self.cache.values().cloned().collect();
        procs.sort_by_key(|p| p.pid);
        raw.procs = procs;
        Ok(RawSample {
            source: names::LINUX_NET.into(),
            taken_at_ms: taken,
            read_us: start.elapsed().as_micros() as u64,
            payload: RawPayload::LinuxNet(raw),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_links_parse() {
        assert_eq!(socket_inode("socket:[12345]"), Some(12345));
        assert_eq!(socket_inode("pipe:[12345]"), None);
        assert_eq!(socket_inode("/dev/null"), None);
    }

    /// A fake procfs (symlinks + files): tables joined with fd links; another namespace is a gap.
    #[test]
    fn reads_a_fake_procfs() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().join("proc");
        std::fs::create_dir_all(proc.join("net")).unwrap();
        std::fs::write(proc.join("stat"), "cpu 1 2 3\nbtime 1700000000\n").unwrap();
        std::fs::write(
            proc.join("net/tcp"),
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:2CAA 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 777 1 0 100 0 0 10 0\n",
        )
        .unwrap();
        std::fs::create_dir_all(proc.join("self/ns")).unwrap();
        symlink("net:[1]", proc.join("self/ns/net")).unwrap();
        for (pid, ns, inode) in [(10u32, "net:[1]", 777u64), (11, "net:[2]", 778)] {
            let p = proc.join(pid.to_string());
            std::fs::create_dir_all(p.join("fd")).unwrap();
            std::fs::create_dir_all(p.join("ns")).unwrap();
            std::fs::write(
                p.join("stat"),
                format!("{pid} (srv) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 250 0 0"),
            )
            .unwrap();
            symlink(ns, p.join("ns/net")).unwrap();
            symlink(format!("socket:[{inode}]"), p.join("fd/3")).unwrap();
            symlink("/dev/null", p.join("fd/0")).unwrap();
        }
        let mut src = LinuxNetSource::new(LinuxRoots::from_proc_root(&proc));
        let raw = src.read(Duration::from_millis(50)).unwrap();
        let RawPayload::LinuxNet(l) = &raw.payload else {
            panic!()
        };
        assert_eq!(l.missing.len(), 4, "only tcp exists here");
        assert_eq!(l.procs.len(), 2);
        assert_eq!(l.procs[0].inodes, vec![777]);
        assert_eq!(l.procs[0].start_ticks, 250);
        assert!(l.procs[1]
            .error
            .as_deref()
            .unwrap()
            .contains("other network namespace"));
        let part = crate::decode::decode(&raw, None);
        let net = part.net.unwrap();
        assert_eq!(net.sockets.len(), 1);
        assert_eq!(net.sockets[0].owner.pid, 10);
        assert_eq!(net.gaps.len(), 1);
        assert!(matches!(
            part.status.get("linux.net"),
            Some(oomtop_core::SourceStatus::Partial(_))
        ));
    }
}
