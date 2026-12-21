//! Sampler with tiered cadence (SPEC §6.2): host stats every 1 s; per-process basics every 2 s; expensive
//! reads every 5–10 s or on demand. Failing/slow sources back off exponentially (max 60 s). Each source gets
//! the per-sample budget (≤ 50 ms, SPEC §14).
//!
//! "Slow" is measured, not assumed: a read whose `read_us` exceeds [`OVERRUN_FACTOR`] × its budget is an
//! overrun; from the second consecutive overrun the source is read less often (interval × 2, × 4, … up to
//! 60 s) and reported `partial` with the reason, until a read fits its budget again. After a failed read
//! the values kept from the last good sample are relabeled as carried-over estimates.

use crate::decode::decode;
use crate::raw::RawSample;
use crate::{now_ms, Source, SourceError};
use oomtop_core::{OsKind, Snapshot, SourceStatus};
use std::time::Duration;

/// Cadence tier of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// every `Cadence::host_ms` (1 s)
    Host,
    /// every `Cadence::procs_ms` (2 s)
    Procs,
    /// every `Cadence::expensive_ms` (10 s) or on demand
    Expensive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cadence {
    pub host_ms: u64,
    pub procs_ms: u64,
    pub expensive_ms: u64,
}

impl Default for Cadence {
    fn default() -> Self {
        Cadence {
            host_ms: 1000,
            procs_ms: 2000,
            expensive_ms: 10_000,
        }
    }
}

impl Cadence {
    pub fn interval_ms(&self, t: Tier) -> u64 {
        match t {
            Tier::Host => self.host_ms,
            Tier::Procs => self.procs_ms,
            Tier::Expensive => self.expensive_ms,
        }
    }
}

/// Options for [`Sampler::platform_default`].
#[derive(Debug, Clone, PartialEq)]
pub struct SamplerOptions {
    pub cadence: Cadence,
    /// Per-source budget (hard cap 50 ms for host sources; the process listing may take up to 4×).
    pub budget: Duration,
    /// Marker-key allowlist (config `privacy.marker_allowlist`).
    pub marker_allowlist: Vec<String>,
}

impl Default for SamplerOptions {
    fn default() -> Self {
        SamplerOptions {
            cadence: Cadence::default(),
            budget: Duration::from_millis(50),
            marker_allowlist: oomtop_core::redact::default_allowlist(),
        }
    }
}

/// A read that took more than this many times its budget counts as an overrun (sources stop at their
/// budget themselves, so a small excess is normal; this is a stuck sysfs file or a stalled syscall).
pub const OVERRUN_FACTOR: u32 = 2;
const MAX_BACKOFF_MS: u64 = 60_000;

fn error_status(e: SourceError) -> SourceStatus {
    match e {
        SourceError::Unavailable(r) => SourceStatus::Unavailable(r),
        SourceError::Timeout(ms) => SourceStatus::Partial(format!("timed out after {ms} ms")),
        SourceError::Io(r) => SourceStatus::Unavailable(r),
    }
}

/// How long a source that overran its budget `overruns` times in a row is left alone: nothing for a single
/// overrun (a cold first read), then interval × 2, × 4, … capped at 60 s.
fn slow_backoff_ms(interval: u64, overruns: u32) -> Option<u64> {
    (overruns >= 2).then(|| (interval << (overruns - 1).min(6)).min(MAX_BACKOFF_MS))
}

/// The last good sample of a source whose read failed, decoded with every value marked as carried over.
fn carried_over(last: &RawSample, prev: Option<&RawSample>) -> crate::decode::PartialSnapshot {
    let mut part = decode(last, prev);
    part.mark_carried_over();
    part
}

struct Slot {
    source: Box<dyn Source>,
    tier: Tier,
    last_run_ms: Option<u64>,
    last: Option<RawSample>,
    /// The raw sample before `last` (decode needs both for deltas): lets the sampler re-derive this slot's
    /// part of the snapshot after handing its processes out without a copy.
    prev: Option<RawSample>,
    failures: u32,
    /// Consecutive reads that overran their budget.
    overruns: u32,
    backoff_until_ms: u64,
}

/// Runs sources on their cadence and merges decoded partials into one snapshot.
pub struct Sampler {
    slots: Vec<Slot>,
    cadence: Cadence,
    budget: Duration,
    current: Snapshot,
    /// `current.processes` was moved into the last returned snapshot (every source ran, the common case at
    /// the default cadence); a later partial run re-derives it from the slots' raw samples.
    procs_moved: bool,
}

impl std::fmt::Debug for Sampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sampler")
            .field(
                "sources",
                &self.slots.iter().map(|s| s.source.name()).collect::<Vec<_>>(),
            )
            .field("cadence", &self.cadence)
            .finish()
    }
}

fn base_snapshot() -> Snapshot {
    Snapshot {
        host: oomtop_core::HostInfo {
            os: if cfg!(target_os = "macos") {
                OsKind::Macos
            } else if cfg!(target_os = "linux") {
                OsKind::Linux
            } else if cfg!(target_os = "windows") {
                OsKind::Windows
            } else {
                OsKind::Other
            },
            arch: std::env::consts::ARCH.to_string(),
            ..Default::default()
        },
        self_pid: Some(std::process::id()),
        ..Default::default()
    }
}

impl Sampler {
    pub fn new(sources: Vec<(Box<dyn Source>, Tier)>, cadence: Cadence, budget: Duration) -> Self {
        Sampler {
            slots: sources
                .into_iter()
                .map(|(source, tier)| Slot {
                    source,
                    tier,
                    last_run_ms: None,
                    last: None,
                    prev: None,
                    failures: 0,
                    overruns: 0,
                    backoff_until_ms: 0,
                })
                .collect(),
            cadence,
            budget,
            current: base_snapshot(),
            procs_moved: false,
        }
    }

    /// The platform's sources (macOS: host + procs; Linux: host + procs; other: none → all unavailable).
    pub fn platform_default(opts: &SamplerOptions) -> Self {
        #[allow(unused_mut)]
        let mut sources: Vec<(Box<dyn Source>, Tier)> = Vec::new();
        #[cfg(target_os = "macos")]
        {
            sources.push((Box::new(crate::macos::MacHostSource::new()), Tier::Host));
            sources.push((
                Box::new(crate::macos::MacProcSource::new(opts.marker_allowlist.clone())),
                Tier::Procs,
            ));
            // Sockets (ports, links): its own 25 ms budget, rotating through processes (SPEC §6.2).
            sources.push((Box::new(crate::macos::net::MacNetSource::new()), Tier::Procs));
        }
        #[cfg(target_os = "linux")]
        {
            sources.push((Box::new(crate::linux::LinuxHostSource::default()), Tier::Host));
            sources.push((
                Box::new(crate::linux::LinuxProcSource::new(
                    "/proc",
                    opts.marker_allowlist.clone(),
                )),
                Tier::Procs,
            ));
            sources.push((
                Box::new(crate::linux::net::LinuxNetSource::default()),
                Tier::Procs,
            ));
        }
        #[cfg(target_os = "windows")]
        {
            sources.push((Box::new(crate::windows::WindowsHostSource::new()), Tier::Host));
            sources.push((
                Box::new(crate::windows::WindowsProcSource::new(
                    opts.marker_allowlist.clone(),
                )),
                Tier::Procs,
            ));
            sources.push((Box::new(crate::windows::WindowsNetSource::new()), Tier::Procs));
        }
        Sampler::new(sources, opts.cadence, opts.budget)
    }

    pub fn source_names(&self) -> Vec<&'static str> {
        self.slots.iter().map(|s| s.source.name()).collect()
    }

    /// Latest raw samples (for `tools/capture`).
    pub fn last_raw(&self) -> Vec<RawSample> {
        self.slots.iter().filter_map(|s| s.last.clone()).collect()
    }

    fn run(&mut self, force: bool) -> Snapshot {
        let now = now_ms();
        let mut all_ran = true;
        for slot in &mut self.slots {
            let interval = self.cadence.interval_ms(slot.tier);
            let due = force
                || slot
                    .last_run_ms
                    .map(|t| now.saturating_sub(t) + 5 >= interval)
                    .unwrap_or(true);
            if !due || (!force && now < slot.backoff_until_ms) {
                all_ran = false;
                if self.procs_moved {
                    // This slot's part of the snapshot left with the previous result: re-derive it (pure).
                    // Its status is kept: a failure or slow-source note outlives the ticks in between.
                    if let Some(raw) = &slot.last {
                        let name = slot.source.name();
                        let status = self.current.source_status.get(name).cloned();
                        if slot.failures > 0 {
                            carried_over(raw, slot.prev.as_ref()).apply(&mut self.current);
                        } else {
                            decode(raw, slot.prev.as_ref()).apply(&mut self.current);
                        }
                        if let Some(st) = status {
                            self.current.source_status.insert(name.to_string(), st);
                        }
                    }
                }
                continue;
            }
            let budget = match slot.tier {
                Tier::Procs => self.budget * 4,
                _ => self.budget,
            };
            slot.last_run_ms = Some(now);
            match slot.source.read(budget) {
                Ok(raw) => {
                    let part = decode(&raw, slot.last.as_ref());
                    part.apply(&mut self.current);
                    let took_ms = raw.read_us / 1000;
                    let budget_ms = budget.as_millis() as u64;
                    slot.prev = slot.last.take();
                    slot.last = Some(raw);
                    slot.failures = 0;
                    slot.backoff_until_ms = 0;
                    if took_ms > budget_ms.saturating_mul(u64::from(OVERRUN_FACTOR)) {
                        slot.overruns = slot.overruns.saturating_add(1);
                    } else {
                        slot.overruns = 0;
                    }
                    if let Some(backoff) = slow_backoff_ms(interval, slot.overruns) {
                        // Slow source: read it less often and say so. The values are real (just read).
                        slot.backoff_until_ms = now + backoff;
                        let note = match error_status(SourceError::Timeout(took_ms)) {
                            SourceStatus::Partial(r) => format!(
                                "{r} (budget {budget_ms} ms): next read in {} s",
                                backoff.div_ceil(1000)
                            ),
                            _ => String::new(),
                        };
                        let name = slot.source.name().to_string();
                        let status = match self.current.source_status.get(&name) {
                            Some(SourceStatus::Unavailable(r)) => SourceStatus::Unavailable(r.clone()),
                            Some(SourceStatus::Partial(r)) => SourceStatus::Partial(format!("{r}; {note}")),
                            _ => SourceStatus::Partial(note),
                        };
                        self.current.source_status.insert(name, status);
                    }
                }
                Err(e) => {
                    // Whatever this source contributed before stays visible, but as a carried-over
                    // estimate rather than a current exact measurement.
                    if let Some(raw) = &slot.last {
                        carried_over(raw, slot.prev.as_ref()).apply(&mut self.current);
                    }
                    slot.failures += 1;
                    slot.overruns = 0;
                    let backoff = (interval << slot.failures.min(6)).min(MAX_BACKOFF_MS);
                    slot.backoff_until_ms = now + backoff;
                    self.current
                        .source_status
                        .insert(slot.source.name().to_string(), error_status(e));
                }
            }
        }
        if self.slots.is_empty() {
            self.current.source_status.insert(
                "platform".into(),
                SourceStatus::Unavailable("no collectors for this OS".into()),
            );
        }
        self.current.taken_at_ms = now;
        self.current.self_pid = Some(std::process::id());
        // Every source ran: hand the process list out instead of deep-copying ~700 processes (their argv
        // and per-value source strings) every refresh (SPEC §14 CPU budget). Otherwise clone as usual.
        if all_ran && !self.slots.is_empty() {
            let procs = std::mem::take(&mut self.current.processes);
            let mut out = self.current.clone();
            out.processes = procs;
            self.procs_moved = true;
            out
        } else {
            self.procs_moved = false;
            self.current.clone()
        }
    }

    /// Runs the sources that are due (all of them on the first call) and returns the merged snapshot.
    /// Groups/model servers/sandboxes are left empty — attribution and adapters run in the caller's pipeline.
    pub fn sample_once(&mut self) -> Snapshot {
        self.run(false)
    }

    /// Runs every source now, ignoring cadence and backoff (MCP on-demand sampling).
    pub fn sample_all(&mut self) -> Snapshot {
        self.run(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::RawPayload;

    struct Failing;
    impl Source for Failing {
        fn name(&self) -> &'static str {
            "test.failing"
        }
        fn read(&mut self, _b: Duration) -> Result<RawSample, SourceError> {
            Err(SourceError::Unavailable("nope".into()))
        }
    }

    struct Fixed;
    impl Source for Fixed {
        fn name(&self) -> &'static str {
            "test.fixed"
        }
        fn read(&mut self, _b: Duration) -> Result<RawSample, SourceError> {
            Ok(RawSample {
                source: "test.fixed".into(),
                taken_at_ms: now_ms(),
                read_us: 0,
                payload: RawPayload::Unavailable {
                    reason: "fixture".into(),
                },
            })
        }
    }

    #[test]
    fn failing_sources_are_unavailable_not_panics() {
        let mut s = Sampler::new(
            vec![(Box::new(Failing), Tier::Host), (Box::new(Fixed), Tier::Procs)],
            Cadence::default(),
            Duration::from_millis(50),
        );
        let snap = s.sample_once();
        assert_eq!(
            snap.source_status.get("test.failing"),
            Some(&SourceStatus::Unavailable("nope".into()))
        );
        assert_eq!(
            snap.source_status.get("test.fixed"),
            Some(&SourceStatus::Unavailable("fixture".into()))
        );
        assert_eq!(snap.self_pid, Some(std::process::id()));
    }

    /// Reads fine `ok` times, then fails; `took_us` is the read time it reports.
    struct Flaky {
        ok: u32,
        took_us: u64,
        reads: std::sync::Arc<std::sync::atomic::AtomicU32>,
    }
    impl Source for Flaky {
        fn name(&self) -> &'static str {
            "macos.procs"
        }
        fn read(&mut self, _b: Duration) -> Result<RawSample, SourceError> {
            let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n >= self.ok {
                return Err(SourceError::Io("gone".into()));
            }
            Ok(RawSample {
                source: "macos.procs".into(),
                taken_at_ms: now_ms(),
                read_us: self.took_us,
                payload: RawPayload::MacProcs(crate::raw::MacProcsRaw {
                    procs: vec![crate::raw::MacProcRaw {
                        pid: 7,
                        start_tvsec: 1,
                        name: "p".into(),
                        rusage: Some(crate::raw::MacRusage {
                            phys_footprint: 1 << 20,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    timebase_numer: 1,
                    timebase_denom: 1,
                    ..Default::default()
                }),
            })
        }
    }

    #[test]
    fn values_kept_after_a_failed_read_are_marked_carried_over() {
        use crate::decode::CARRIED_OVER_NOTE;
        use oomtop_core::Quality;
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let src = Flaky {
            ok: 1,
            took_us: 0,
            reads: reads.clone(),
        };
        let mut s = Sampler::new(
            vec![(Box::new(src), Tier::Procs)],
            Cadence::default(),
            Duration::from_millis(50),
        );
        let good = s.sample_all();
        assert_eq!(good.processes[0].mem.footprint_or_pss.quality, Quality::Exact);
        for _ in 0..2 {
            // Twice: the list was handed out by the previous call and must come back marked each time.
            let bad = s.sample_all();
            let fp = &bad.processes[0].mem.footprint_or_pss;
            assert_eq!(fp.value, Some(1 << 20), "the last value stays visible");
            assert_eq!(fp.quality, Quality::Estimate);
            assert!(fp.source.ends_with(CARRIED_OVER_NOTE), "{}", fp.source);
            assert_eq!(
                bad.source_status.get("macos.procs"),
                Some(&SourceStatus::Unavailable("gone".into()))
            );
        }
        // Not due (backing off): still marked, still unavailable.
        let idle = s.sample_once();
        assert_eq!(idle.processes[0].mem.footprint_or_pss.quality, Quality::Estimate);
        assert!(matches!(
            idle.source_status.get("macos.procs"),
            Some(SourceStatus::Unavailable(_))
        ));
    }

    #[test]
    fn sources_that_overrun_their_budget_back_off() {
        assert_eq!(slow_backoff_ms(2000, 0), None);
        assert_eq!(
            slow_backoff_ms(2000, 1),
            None,
            "one slow read (cold start) is tolerated"
        );
        assert_eq!(slow_backoff_ms(2000, 2), Some(4000));
        assert_eq!(slow_backoff_ms(2000, 3), Some(8000));
        assert_eq!(slow_backoff_ms(2000, 40), Some(60_000));

        let reads = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let src = Flaky {
            ok: u32::MAX,
            took_us: 900_000, // 900 ms against a 200 ms process budget
            reads: reads.clone(),
        };
        let mut s = Sampler::new(
            vec![(Box::new(src), Tier::Procs)],
            Cadence {
                host_ms: 1,
                procs_ms: 1,
                expensive_ms: 1,
            },
            Duration::from_millis(50),
        );
        let n = || reads.load(std::sync::atomic::Ordering::SeqCst);
        let first = s.sample_once();
        assert_eq!(
            first.source_status.get("macos.procs"),
            Some(&SourceStatus::Available)
        );
        std::thread::sleep(Duration::from_millis(3));
        let second = s.sample_once(); // second overrun in a row: back off 2 ms
        assert_eq!(n(), 2);
        match second.source_status.get("macos.procs") {
            Some(SourceStatus::Partial(r)) => {
                assert!(r.contains("timed out after 900 ms (budget 200 ms)"), "{r}")
            }
            other => panic!("expected partial, got {other:?}"),
        }
        assert_eq!(
            second.processes[0].mem.footprint_or_pss.quality,
            oomtop_core::Quality::Exact,
            "a slow read is still a real read"
        );
        let third = s.sample_once(); // due by cadence, but backing off
        assert_eq!(n(), 2, "not read while backing off");
        assert!(matches!(
            third.source_status.get("macos.procs"),
            Some(SourceStatus::Partial(_))
        ));
        assert_eq!(third.processes.len(), 1);
        let _ = s.sample_all(); // on-demand sampling ignores the backoff
        assert_eq!(n(), 3);
    }

    /// A process source whose listing changes on every read (so a stale copy would be visible).
    struct Procs(u32);
    impl Source for Procs {
        fn name(&self) -> &'static str {
            "test.procs"
        }
        fn read(&mut self, _b: Duration) -> Result<RawSample, SourceError> {
            self.0 += 1;
            Ok(RawSample {
                source: "macos.procs".into(),
                taken_at_ms: now_ms(),
                read_us: 0,
                payload: RawPayload::MacProcs(crate::raw::MacProcsRaw {
                    procs: (0..3)
                        .map(|i| crate::raw::MacProcRaw {
                            pid: 100 + i,
                            start_tvsec: 1,
                            name: format!("p{i}-{}", self.0),
                            argv: Some(vec![format!("p{i}"), "--flag".into()]),
                            ..Default::default()
                        })
                        .collect(),
                    timebase_numer: 1,
                    timebase_denom: 1,
                    ..Default::default()
                }),
            })
        }
    }

    #[test]
    fn processes_survive_a_partial_run_after_being_handed_out() {
        let mut s = Sampler::new(
            vec![(Box::new(Fixed), Tier::Host), (Box::new(Procs(0)), Tier::Procs)],
            Cadence {
                host_ms: 1,
                procs_ms: 60_000,
                expensive_ms: 60_000,
            },
            Duration::from_millis(50),
        );
        let first = s.sample_once(); // every source runs: processes are moved out
        assert_eq!(first.processes.len(), 3);
        std::thread::sleep(Duration::from_millis(10));
        let second = s.sample_once(); // only the host tier is due
        assert_eq!(
            second.processes, first.processes,
            "re-derived, not lost or re-read"
        );
        let third = s.sample_all(); // forced: a fresh listing
        assert_eq!(third.processes[0].name, "p0-2");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn platform_sampler_reads_memory() {
        let mut s = Sampler::platform_default(&SamplerOptions::default());
        let snap = s.sample_all();
        assert!(
            snap.memory.total.value.unwrap_or(0) > 0,
            "{:?}",
            snap.source_status
        );
        assert!(!snap.processes.is_empty());
    }
}
