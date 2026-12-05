//! Decoders fill the time and staleness inputs (SPEC §5 "Time and staleness") from recorded fixtures:
//! CPU time from rusage / `stat`, and — for samples that carry them — the probe results and Linux links.

use oomtop_collect::decode::decode;
use oomtop_collect::raw::{
    LinuxFilesRaw, MacProcRaw, MacProcsRaw, MacRusage, ProcProbeRaw, RawPayload, RawSample,
};
use oomtop_collect::replay::{load_fixture, replay};
use oomtop_core::staleness::ExeChange;
use oomtop_core::Quality;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn fixtures_replay_with_cpu_time_and_without_claims() {
    for rel in [
        "fixtures/macos/m5-air-agents.json",
        "fixtures/linux/nvidia-oom-trend.json",
    ] {
        let fx = load_fixture(&root().join(rel)).unwrap();
        let frames = replay(&fx);
        let s = frames.last().unwrap();
        assert!(!s.processes.is_empty(), "{rel}");
        let exact = s
            .processes
            .iter()
            .filter(|p| p.cpu_time_s.value.is_some() && p.cpu_time_s.quality == Quality::Exact)
            .count();
        assert!(exact > 0, "{rel}: CPU time decoded");
        for p in &s.processes {
            assert!(p.cpu_time_s.value.unwrap_or(0.0) >= 0.0);
            // fixtures recorded before the probe existed claim nothing about it
            assert_eq!(p.exe_change, None, "{rel}: {}", p.name);
            assert_ne!(p.cwd_missing, Some(true), "{rel}: {}", p.name);
            assert!(p.transcript_mtime_ms.value.is_none());
        }
    }
}

#[test]
fn macos_cpu_time_in_seconds_and_probe() {
    let raw = RawSample {
        source: "macos.procs".into(),
        taken_at_ms: 1_000_000,
        read_us: 0,
        payload: RawPayload::MacProcs(MacProcsRaw {
            timebase_numer: 125,
            timebase_denom: 3,
            procs: vec![MacProcRaw {
                pid: 7,
                start_tvsec: 100,
                comm: "gradle".into(),
                path: "/opt/gradle/bin/java".into(),
                rusage: Some(MacRusage {
                    // 24e6 ticks × 125/3 ns = 1 s user + 1 s system
                    user_time: 24_000_000,
                    system_time: 24_000_000,
                    phys_footprint: 1,
                    ..Default::default()
                }),
                probe: Some(ProcProbeRaw {
                    cwd: Some("/w/app/sub".into()),
                    cwd_exists: Some(true),
                    exe_exists: Some(true),
                    exe_mtime_ms: Some(500_000),
                    git_root: Some("/w/app".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }),
    };
    let part = decode(&raw, None);
    let p = &part.processes.unwrap()[0];
    assert!((p.cpu_time_s.value.unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(p.cpu_time_s.quality, Quality::Exact);
    assert_eq!(p.cwd.as_deref(), Some("/w/app/sub"));
    assert_eq!(p.project.as_deref(), Some("/w/app"));
    assert_eq!(
        p.exe_change,
        Some(ExeChange::Replaced),
        "exe mtime 500 s > start 100 s"
    );
}

#[test]
fn linux_deleted_links_and_cpu_time() {
    let mut f = LinuxFilesRaw {
        clk_tck: 100,
        page_size: 4096,
        ..Default::default()
    };
    // pid 42: utime 150 + stime 50 ticks = 2 s; starttime 1000 ticks
    let stat = "42 (node) S 1 42 42 0 -1 4194304 0 0 0 0 150 50 0 0 20 0 3 0 1000 0 0";
    f.files.insert(
        "42/stat".into(),
        format!("{stat} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n"),
    );
    f.files.insert("42/exe".into(), "/usr/bin/node (deleted)".into());
    f.files.insert("42/cwd".into(), "/home/u/proj (deleted)".into());
    f.files.insert("@btime".into(), "1700000000\n".into());
    f.probes.insert(
        42,
        ProcProbeRaw {
            exe_exists: Some(true),
            ..Default::default()
        },
    );
    let raw = RawSample {
        source: "linux.procs".into(),
        taken_at_ms: 1_700_000_100_000,
        read_us: 0,
        payload: RawPayload::LinuxFiles(f),
    };
    let part = decode(&raw, None);
    let procs = part.processes.unwrap();
    let p = procs.iter().find(|p| p.id.pid == 42).unwrap();
    assert!((p.cpu_time_s.value.unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(p.exe, "/usr/bin/node", "suffix stripped");
    assert_eq!(p.cwd.as_deref(), Some("/home/u/proj"));
    assert_eq!(p.cwd_missing, Some(true));
    assert_eq!(
        p.exe_change,
        Some(ExeChange::Replaced),
        "a new file sits at the path"
    );
    assert_eq!(p.project, None, "a deleted directory is nobody's project");
}
