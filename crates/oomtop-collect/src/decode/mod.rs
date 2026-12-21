//! Pure decoders: `decode(raw, prev) -> PartialSnapshot` (SPEC §6.1). No I/O, compiled on every OS so
//! fixtures from any machine replay anywhere.

pub mod linux;
pub mod macos;
pub mod macos_extras;
pub mod net;
pub mod stale;
pub mod windows;

use crate::raw::{RawPayload, RawSample};
use oomtop_core::{
    Accelerator, HostCpu, HostInfo, HostMemory, Oom, ProcState, Process, Snapshot, SourceStatus, TaskCounts,
    Thermal,
};
use std::collections::BTreeMap;

/// The part of a snapshot one source contributes. `None` fields are left untouched when applied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PartialSnapshot {
    pub host: Option<HostInfo>,
    pub memory: Option<HostMemory>,
    pub cpu: Option<HostCpu>,
    pub oom: Option<Oom>,
    pub accelerators: Option<Vec<Accelerator>>,
    pub thermal: Option<Thermal>,
    pub processes: Option<Vec<Process>>,
    /// Sockets (socket sources only; listeners/links are derived later by `oomtop_core::net::analyze`).
    pub net: Option<oomtop_core::net::Net>,
    /// Linux container / limited cgroups (`linux::ns`), replacing `Snapshot::cgroups` when present.
    pub cgroups: Option<Vec<oomtop_core::limits::CgroupMem>>,
    pub status: BTreeMap<String, SourceStatus>,
}

impl PartialSnapshot {
    pub fn unavailable(source: &str, reason: impl Into<String>) -> Self {
        let mut status = BTreeMap::new();
        status.insert(source.to_string(), SourceStatus::Unavailable(reason.into()));
        PartialSnapshot {
            status,
            ..Default::default()
        }
    }

    /// Merges into `s`: present fields replace; host info merges non-empty fields.
    pub fn apply(self, s: &mut Snapshot) {
        if let Some(h) = self.host {
            merge_host(&mut s.host, h);
        }
        if let Some(m) = self.memory {
            s.memory = m;
        }
        if let Some(mut c) = self.cpu {
            // Core kinds are static topology that only some sources read (Linux: the process source, every
            // 2 s; the host source, every 1 s, does not): a sample without them keeps the known ones
            // instead of flipping the meters between P/E and unknown.
            if c.core_kinds.is_empty()
                && !s.cpu.core_kinds.is_empty()
                && (c.per_core_pct.is_empty() || c.per_core_pct.len() == s.cpu.core_kinds.len())
            {
                c.core_kinds = std::mem::take(&mut s.cpu.core_kinds);
            }
            s.cpu = c;
        }
        if let Some(o) = self.oom {
            s.oom = o;
        }
        if let Some(a) = self.accelerators {
            s.accelerators = a;
        }
        if let Some(t) = self.thermal {
            s.thermal = t;
        }
        if let Some(p) = self.processes {
            s.processes = p;
        }
        if let Some(n) = self.net {
            s.net = n;
        }
        if let Some(c) = self.cgroups {
            s.cgroups = c;
        }
        s.source_status.extend(self.status);
        s.cpu.tasks = task_counts(&s.processes);
    }
}

/// Appended to the source of every value kept from a source's last good sample after its read failed.
pub const CARRIED_OVER_NOTE: &str = " (carried over: last read failed)";

impl PartialSnapshot {
    /// Marks every exact value as an estimate carried over from an earlier sample (the source's latest
    /// read failed), so stale numbers are never presented as current measurements. Runs on the error path
    /// only; walks the serialized form so no `Measured` field can be forgotten.
    pub fn mark_carried_over(&mut self) {
        fn walk(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(m) => {
                    let measured = m.len() == 3
                        && m.contains_key("value")
                        && m.get("quality").and_then(|q| q.as_str()) == Some("exact")
                        && m.get("source").is_some_and(|s| s.is_string());
                    if measured {
                        m.insert("quality".into(), "estimate".into());
                        if let Some(serde_json::Value::String(s)) = m.get_mut("source") {
                            s.push_str(CARRIED_OVER_NOTE);
                        }
                    }
                    m.values_mut().for_each(walk);
                }
                serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
                _ => {}
            }
        }
        fn mark<T: serde::Serialize + serde::de::DeserializeOwned>(x: &mut Option<T>) {
            let Some(cur) = x.as_ref() else { return };
            let Ok(mut v) = serde_json::to_value(cur) else {
                return;
            };
            walk(&mut v);
            if let Ok(marked) = serde_json::from_value(v) {
                *x = Some(marked);
            }
        }
        mark(&mut self.memory);
        mark(&mut self.cpu);
        mark(&mut self.oom);
        mark(&mut self.accelerators);
        mark(&mut self.thermal);
        mark(&mut self.processes);
        if let Some(n) = &mut self.net {
            if n.quality == oomtop_core::Quality::Exact {
                n.quality = oomtop_core::Quality::Estimate;
            }
            n.source.push_str(CARRIED_OVER_NOTE);
            n.sockets.iter_mut().for_each(|s| s.stale = true);
        }
    }
}

/// Header "Tasks" line from the process list: process count, thread sum where readable, running count.
pub fn task_counts(ps: &[Process]) -> TaskCounts {
    let mut threads = None::<u32>;
    for t in ps.iter().filter_map(|p| p.threads) {
        threads = Some(threads.unwrap_or(0).saturating_add(t));
    }
    TaskCounts {
        processes: ps.len() as u32,
        threads,
        running: ps.iter().filter(|p| p.state == ProcState::Running).count() as u32,
    }
}

fn merge_host(dst: &mut HostInfo, src: HostInfo) {
    if !src.hostname.is_empty() {
        dst.hostname = src.hostname;
    }
    if src.os != oomtop_core::OsKind::Other {
        dst.os = src.os;
    }
    if !src.os_version.is_empty() {
        dst.os_version = src.os_version;
    }
    if !src.arch.is_empty() {
        dst.arch = src.arch;
    }
    dst.model = src.model.or(dst.model.take());
    dst.cpu_brand = src.cpu_brand.or(dst.cpu_brand.take());
    if src.cores_logical > 0 {
        dst.cores_logical = src.cores_logical;
    }
    dst.cores_performance = src.cores_performance.or(dst.cores_performance);
    dst.cores_efficiency = src.cores_efficiency.or(dst.cores_efficiency);
    if src.mem_total > 0 {
        dst.mem_total = src.mem_total;
    }
    dst.unified_memory |= src.unified_memory;
    dst.fanless = src.fanless.or(dst.fanless);
    if src.page_size > 0 {
        dst.page_size = src.page_size;
    }
    dst.boot_time_ms = src.boot_time_ms.or(dst.boot_time_ms);
}

/// Decodes one raw sample; `prev` is the previous sample of the same source (for rates / CPU %).
pub fn decode(raw: &RawSample, prev: Option<&RawSample>) -> PartialSnapshot {
    let prev_payload = prev.filter(|p| p.source == raw.source && p.taken_at_ms < raw.taken_at_ms);
    let dt_ms = prev_payload.map(|p| raw.taken_at_ms - p.taken_at_ms);
    match &raw.payload {
        RawPayload::Unavailable { reason } => PartialSnapshot::unavailable(&raw.source, reason.clone()),
        RawPayload::MacHost(h) => {
            let p = prev_payload.and_then(|p| match &p.payload {
                RawPayload::MacHost(x) => Some(x),
                _ => None,
            });
            // Host counters + thermal / power / GPU / jetsam extras (all pure, any OS).
            macos_extras::decode_host_full(&raw.source, h, p, dt_ms, raw.taken_at_ms)
        }
        RawPayload::MacProcs(ps) => {
            let p = prev_payload.and_then(|p| match &p.payload {
                RawPayload::MacProcs(x) => Some(x),
                _ => None,
            });
            macos::decode_procs(&raw.source, ps, p, dt_ms)
        }
        RawPayload::LinuxFiles(f) => {
            let p = prev_payload.and_then(|p| match &p.payload {
                RawPayload::LinuxFiles(x) => Some(x),
                _ => None,
            });
            let mut part = linux::decode_files(&raw.source, f, p, dt_ms);
            // cgroup, OOM killers, thermal, GPU, per-process GPU/io and model-file enrichment (pure, any OS).
            crate::linux::enrich(&raw.source, f, p, dt_ms, &mut part);
            part
        }
        RawPayload::WindowsHost(h) => {
            let p = prev_payload.and_then(|p| match &p.payload {
                RawPayload::WindowsHost(x) => Some(x),
                _ => None,
            });
            windows::decode_host(&raw.source, h, p)
        }
        RawPayload::WindowsProcs(ps) => {
            let p = prev_payload.and_then(|p| match &p.payload {
                RawPayload::WindowsProcs(x) => Some(x),
                _ => None,
            });
            windows::decode_procs(&raw.source, ps, p, dt_ms)
        }
        RawPayload::WindowsNet(n) => windows::decode_net(&raw.source, n),
        RawPayload::MacNet(_) | RawPayload::LinuxNet(_) => net::decode(raw)
            .unwrap_or_else(|| PartialSnapshot::unavailable(&raw.source, "not a socket sample")),
    }
}

#[cfg(test)]
mod task_tests {
    use super::*;
    use oomtop_core::{CoreKind, Measured, Quality};

    #[test]
    fn core_kinds_survive_a_sample_that_does_not_carry_them() {
        let mut s = Snapshot::default();
        let with = PartialSnapshot {
            cpu: Some(HostCpu {
                per_core_pct: vec![10.0, 20.0],
                core_kinds: vec![CoreKind::Performance, CoreKind::Efficiency],
                ..Default::default()
            }),
            ..Default::default()
        };
        with.apply(&mut s);
        let without = PartialSnapshot {
            cpu: Some(HostCpu {
                per_core_pct: vec![30.0, 40.0],
                ..Default::default()
            }),
            ..Default::default()
        };
        without.apply(&mut s);
        assert_eq!(s.cpu.per_core_pct, vec![30.0, 40.0]);
        assert_eq!(
            s.cpu.core_kinds,
            vec![CoreKind::Performance, CoreKind::Efficiency]
        );
        // A different core count (hotplug) does not keep kinds that no longer line up.
        let other = PartialSnapshot {
            cpu: Some(HostCpu {
                per_core_pct: vec![1.0, 2.0, 3.0],
                ..Default::default()
            }),
            ..Default::default()
        };
        other.apply(&mut s);
        assert!(s.cpu.core_kinds.is_empty());
    }

    #[test]
    fn carried_over_values_become_labeled_estimates() {
        let mut part = PartialSnapshot {
            memory: Some(HostMemory {
                total: Measured::exact(24u64 << 30, "sysctl hw.memsize"),
                free: Measured::estimate(1u64 << 30, "derived"),
                wired: Measured::unavailable("x", "not read"),
                ..Default::default()
            }),
            processes: Some(vec![Process {
                cpu_pct: Measured::exact(12.5, "Δ ticks"),
                ..Default::default()
            }]),
            ..Default::default()
        };
        part.mark_carried_over();
        let m = part.memory.unwrap();
        assert_eq!(m.total.value, Some(24u64 << 30));
        assert_eq!(m.total.quality, Quality::Estimate);
        assert_eq!(m.total.source, format!("sysctl hw.memsize{CARRIED_OVER_NOTE}"));
        assert_eq!(m.free.source, "derived", "already an estimate: untouched");
        assert_eq!(m.wired.value, None);
        assert!(matches!(m.wired.quality, Quality::Unavailable(_)));
        let p = &part.processes.unwrap()[0];
        assert_eq!(p.cpu_pct.value, Some(12.5));
        assert_eq!(p.cpu_pct.quality, Quality::Estimate);
    }

    #[test]
    fn tasks_count_processes_threads_and_running() {
        let mk = |state, threads| Process {
            state,
            threads,
            ..Default::default()
        };
        let t = task_counts(&[
            mk(ProcState::Running, Some(4)),
            mk(ProcState::Sleeping, Some(2)),
            mk(ProcState::Unknown, None),
        ]);
        assert_eq!(t.processes, 3);
        assert_eq!(t.threads, Some(6));
        assert_eq!(t.running, 1);
        assert_eq!(task_counts(&[mk(ProcState::Unknown, None)]).threads, None);

        let mut s = Snapshot::default();
        PartialSnapshot {
            processes: Some(vec![mk(ProcState::Running, Some(1))]),
            ..Default::default()
        }
        .apply(&mut s);
        // A later host-only partial replaces `cpu` but the task counts are kept in sync.
        PartialSnapshot {
            cpu: Some(HostCpu::default()),
            ..Default::default()
        }
        .apply(&mut s);
        assert_eq!(s.cpu.tasks.processes, 1);
    }
}
