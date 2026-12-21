//! Pure decoders for Windows raw samples (`WindowsHostRaw`, `WindowsProcsRaw`, `WindowsNetRaw`) →
//! [`PartialSnapshot`]. Compiled on every OS so Windows fixtures replay identically on macOS and Linux.

use super::stale::apply_probe;
use super::PartialSnapshot;
use crate::raw::{WindowsHostRaw, WindowsNetRaw, WindowsProcRaw, WindowsProcsRaw};
use oomtop_core::net::{classify_ip, Endpoint, Family, Net, Peer, Proto, SockState, Socket};
use oomtop_core::{
    Accelerator, CoreKind, DiskIo, GpuVendor, HostCpu, HostInfo, HostMemory, Measured, MemBreakdown, Oom,
    OomKiller, OomThreshold, OsKind, PressureLevel, ProcId, ProcState, Process, SourceStatus, Thermal,
    ThresholdMetric,
};
use std::collections::HashMap;
use std::net::IpAddr;

pub const WIN_HOST_SRC: &str = "GetPerformanceInfo + GlobalMemoryStatusEx";
pub const WIN_PROC_SRC: &str = "NtQuerySystemInformation(SystemProcessInformation)";
pub const WIN_CPU_SRC: &str = "NtQuerySystemInformation(SystemProcessorPerformanceInformation)";
pub const WIN_NET_SRC: &str = "GetExtendedTcpTable + GetExtendedUdpTable";

fn vendor_of(s: &str) -> GpuVendor {
    match s.to_ascii_lowercase().as_str() {
        "nvidia" => GpuVendor::Nvidia,
        "amd" => GpuVendor::Amd,
        "intel" => GpuVendor::Intel,
        "apple" => GpuVendor::Apple,
        _ => GpuVendor::Other,
    }
}

fn core_kind_of(s: &str) -> CoreKind {
    match s {
        "P" | "p" => CoreKind::Performance,
        "E" | "e" => CoreKind::Efficiency,
        _ => CoreKind::Unknown,
    }
}

/// Per-core busy % from Windows `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` `[idle, kernel_incl_idle, user]`
/// 100ns counters (`kernel_incl_idle` includes `idle` on NT).
pub fn per_core_pct(now: &[[u64; 3]], prev: Option<&[[u64; 3]]>) -> Vec<f64> {
    let Some(prev) = prev.filter(|p| p.len() == now.len() && !now.is_empty()) else {
        return Vec::new();
    };
    now.iter()
        .zip(prev)
        .map(|(a, b)| {
            let d_idle = a[0].saturating_sub(b[0]);
            let d_kern = a[1].saturating_sub(b[1]);
            let d_user = a[2].saturating_sub(b[2]);
            let total = d_kern.saturating_add(d_user);
            let busy = d_kern.saturating_sub(d_idle).saturating_add(d_user);
            if total == 0 {
                0.0
            } else {
                (busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
            }
        })
        .collect()
}

pub fn decode_host(source: &str, h: &WindowsHostRaw, prev: Option<&WindowsHostRaw>) -> PartialSnapshot {
    if h.mem_total == 0 {
        let reason = h
            .errors
            .values()
            .next()
            .cloned()
            .unwrap_or_else(|| "Windows memory info unavailable".into());
        return PartialSnapshot::unavailable(source, reason);
    }

    let unified = !h.gpus.is_empty() && h.gpus.iter().all(|g| g.unified);
    let host = HostInfo {
        hostname: h.hostname.clone(),
        os: OsKind::Windows,
        os_version: h.os_version.clone(),
        arch: h.arch.clone(),
        model: h.model.clone(),
        cpu_brand: h.cpu_brand.clone(),
        cores_logical: h.cores_logical,
        cores_performance: h.cores_performance,
        cores_efficiency: h.cores_efficiency,
        mem_total: h.mem_total,
        unified_memory: unified,
        fanless: None,
        page_size: h.page_size.max(4096),
        boot_time_ms: h.boot_time_ms,
    };

    let wired = match (h.kernel_nonpaged, h.kernel_paged) {
        (Some(np), Some(pg)) => Measured::exact(np.saturating_add(pg), "GetPerformanceInfo:KernelTotal"),
        (Some(np), None) => Measured::exact(np, "GetPerformanceInfo:KernelNonpaged"),
        _ => Measured::unavailable(WIN_HOST_SRC, "kernel pool counters unavailable"),
    };
    let cached = match h.system_cache {
        Some(c) => Measured::exact(c, "GetPerformanceInfo:SystemCache"),
        None => Measured::unavailable(WIN_HOST_SRC, "SystemCache unavailable"),
    };
    let compressed = match h.compressed_bytes {
        Some(c) => Measured::exact(c, "MemCompression WorkingSet"),
        None => Measured::unavailable("MemCompression", "MemCompression process not readable"),
    };

    // Windows virtual memory ceiling: CommitLimit = Physical RAM + Pagefiles. Swap/pagefile usage is
    // tracked via explicit pagefile counters or Commit overflow above physical RAM.
    let (swap_total, swap_used) = match (h.pagefile_total, h.pagefile_used) {
        (Some(t), Some(u)) => (
            Measured::exact(t, "Windows pagefile total"),
            Measured::exact(u, "Windows pagefile in use"),
        ),
        _ => match (h.commit_limit, h.commit_total) {
            (Some(lim), Some(cur)) => {
                let pf_tot = lim.saturating_sub(h.mem_total);
                let pf_used = cur.saturating_sub(h.mem_total.saturating_sub(h.mem_avail));
                (
                    Measured::estimate(pf_tot, "CommitLimit − PhysicalTotal"),
                    Measured::estimate(pf_used.min(pf_tot), "CommitTotal − PhysicalUsed"),
                )
            }
            _ => (
                Measured::unavailable(WIN_HOST_SRC, "pagefile counters unavailable"),
                Measured::unavailable(WIN_HOST_SRC, "pagefile counters unavailable"),
            ),
        },
    };

    let used_phys = h.mem_total.saturating_sub(h.mem_avail);
    let app_est = used_phys
        .saturating_sub(wired.value.unwrap_or(0))
        .saturating_sub(compressed.value.unwrap_or(0));

    // Windows OOM occurs when CommitTotal approaches CommitLimit OR available physical RAM collapses.
    let avail_ratio = h.mem_avail as f64 / h.mem_total as f64;
    let commit_ratio = match (h.commit_total, h.commit_limit.filter(|&l| l > 0)) {
        (Some(c), Some(l)) => Some(c as f64 / l as f64),
        _ => None,
    };
    let pressure_lvl = if avail_ratio < 0.05 || commit_ratio.is_some_and(|r| r >= 0.94) {
        PressureLevel::Critical
    } else if avail_ratio < 0.12 || commit_ratio.is_some_and(|r| r >= 0.85) {
        PressureLevel::Warn
    } else {
        PressureLevel::Normal
    };

    let mem = HostMemory {
        total: Measured::exact(h.mem_total, "GlobalMemoryStatusEx:ullTotalPhys"),
        available: Measured::exact(h.mem_avail, "GlobalMemoryStatusEx:ullAvailPhys"),
        free: Measured::exact(h.mem_avail, "GetPerformanceInfo:PhysicalAvailable"),
        cached,
        wired,
        compressed,
        compressed_logical: Measured::unavailable("MemCompression", "logical size not exposed without ETW"),
        app: Measured::estimate(app_est, "PhysicalUsed − Kernel − MemCompression"),
        swap_used,
        swap_total,
        swap_in_per_min: Measured::unavailable("PDH", "pagefile I/O rate not sampled"),
        swap_out_per_min: Measured::unavailable("PDH", "pagefile I/O rate not sampled"),
        pressure: Measured::estimate(
            pressure_lvl,
            "derived from PhysicalAvailable and CommitTotal/CommitLimit",
        ),
        memorystatus_level: Measured::unavailable("memorystatus", "macOS only"),
        psi: Measured::unavailable("PSI", "Linux only"),
        own_cgroup_limit: Measured::unavailable("JobObject", "no process memory job limit"),
        swap_limit: match h.commit_limit {
            Some(lim) => Measured::exact(
                lim.saturating_sub(h.mem_total),
                "GetPerformanceInfo:CommitLimit−RAM",
            ),
            None => Measured::unavailable(WIN_HOST_SRC, "CommitLimit unavailable"),
        },
    };

    let per_core = per_core_pct(&h.per_cpu_ticks, prev.map(|p| p.per_cpu_ticks.as_slice()));
    let total_pct = if per_core.is_empty() {
        Measured::unavailable(WIN_CPU_SRC, "needs two samples")
    } else {
        let avg = per_core.iter().sum::<f64>() / per_core.len() as f64;
        Measured::exact(avg, WIN_CPU_SRC)
    };
    let core_kinds: Vec<CoreKind> = if h.core_kinds.iter().any(|k| !k.is_empty()) {
        h.core_kinds.iter().map(|k| core_kind_of(k)).collect()
    } else {
        Vec::new()
    };
    let cpu = HostCpu {
        total_pct,
        per_core_pct: per_core,
        core_kinds,
        load_avg_1: Measured::unavailable("Windows", "load average is Unix-only"),
        load_avg_5: Measured::unavailable("Windows", "load average is Unix-only"),
        load_avg_15: Measured::unavailable("Windows", "load average is Unix-only"),
        ..Default::default()
    };

    let mut thresholds = Vec::new();
    if mem.swap_total.value.is_some_and(|t| t > 0) {
        thresholds.push(OomThreshold {
            killer: OomKiller::Kernel,
            metric: ThresholdMetric::SwapUsedPct,
            value: 95.0,
            duration_s: None,
            source: "Windows CommitLimit (95% pagefile saturation)".into(),
        });
    }
    let oom = Oom {
        killer: OomKiller::Kernel,
        killers: vec![OomKiller::Kernel],
        thresholds,
        ..Default::default()
    };

    let accelerators: Vec<Accelerator> = h
        .gpus
        .iter()
        .map(|g| {
            let vendor = vendor_of(&g.vendor);
            let mem_total = if g.unified {
                Measured::unavailable("DXGI", "unified/shared GPU memory; see gpu_budget")
            } else {
                match g.dedicated_total {
                    Some(b) if b > 0 => Measured::exact(b, "DXGI DedicatedVideoMemory"),
                    _ => Measured::unavailable("DXGI", "DedicatedVideoMemory unavailable"),
                }
            };
            let mem_used = if g.unified {
                match g.shared_used.or(g.dedicated_used) {
                    Some(u) => Measured::exact(u, "DXGI QueryVideoMemoryInfo:CurrentUsage"),
                    None => Measured::unavailable("DXGI", "CurrentUsage unavailable"),
                }
            } else {
                match g.dedicated_used {
                    Some(u) => Measured::exact(u, "DXGI/NVML DedicatedUsage"),
                    None => Measured::unavailable("DXGI", "CurrentUsage unavailable"),
                }
            };
            let gpu_budget = if g.unified {
                match g.shared_budget {
                    Some(b) if b > 0 => Measured::exact(b, "DXGI NonLocal.Budget"),
                    _ => Measured::estimate(h.mem_total / 2, "Windows default shared GPU budget (50% RAM)"),
                }
            } else {
                match g.dedicated_total {
                    Some(b) if b > 0 => Measured::exact(b, "DXGI Local.Budget"),
                    _ => Measured::unavailable("DXGI", "GPU budget unavailable"),
                }
            };
            Accelerator {
                id: g.id.clone(),
                vendor,
                name: g.name.clone(),
                unified: g.unified,
                mem_total,
                mem_used,
                gpu_budget,
                util_pct: match g.util_pct {
                    Some(u) => Measured::exact(u, "NVML/D3DKMT GPU utilization"),
                    None => Measured::unavailable("windows.gpu", "GPU utilization unavailable"),
                },
                power_w: match g.power_w {
                    Some(w) => Measured::exact(w, "NVML power"),
                    None => Measured::unavailable("windows.gpu", "GPU power unavailable"),
                },
                temp_c: match g.temp_c {
                    Some(t) => Measured::exact(t, "NVML temperature"),
                    None => Measured::unavailable("windows.gpu", "GPU temperature unavailable"),
                },
                clock_mhz: match g.clock_mhz {
                    Some(c) => Measured::exact(c, "NVML SM clock"),
                    None => Measured::unavailable("windows.gpu", "GPU clock unavailable"),
                },
                max_clock_mhz: match g.max_clock_mhz {
                    Some(c) => Measured::exact(c, "NVML max SM clock"),
                    None => Measured::unavailable("windows.gpu", "max GPU clock unavailable"),
                },
                throttle_reasons: Vec::new(),
            }
        })
        .collect();

    let thermal = Thermal {
        on_battery: match h.on_battery {
            Some(b) => Measured::exact(b, "GetSystemPowerStatus:ACLineStatus"),
            None => Measured::unavailable("GetSystemPowerStatus", "power status unavailable"),
        },
        battery_pct: match h.battery_pct {
            Some(p) => Measured::exact(p, "GetSystemPowerStatus:BatteryLifePercent"),
            None => Measured::unavailable("GetSystemPowerStatus", "no battery"),
        },
        low_power_mode: match h.battery_saver {
            Some(s) => Measured::exact(s, "GetSystemPowerStatus:SystemStatusFlag (Battery Saver)"),
            None => Measured::unavailable("GetSystemPowerStatus", "Battery Saver state unavailable"),
        },
        ..Default::default()
    };

    let mut status = std::collections::BTreeMap::new();
    status.insert(
        source.to_string(),
        if h.errors.is_empty() {
            SourceStatus::Available
        } else {
            SourceStatus::Partial(
                h.errors
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        },
    );
    status.insert(
        "windows.gpu".into(),
        if !accelerators.is_empty() {
            SourceStatus::Available
        } else {
            SourceStatus::Unavailable(
                h.errors
                    .get("gpu")
                    .cloned()
                    .unwrap_or_else(|| "no DXGI/NVML adapter detected".into()),
            )
        },
    );
    status.insert(
        "windows.power".into(),
        if h.on_battery.is_some() {
            SourceStatus::Available
        } else {
            SourceStatus::Unavailable("GetSystemPowerStatus unavailable".into())
        },
    );

    PartialSnapshot {
        host: Some(host),
        memory: Some(mem),
        cpu: Some(cpu),
        oom: Some(oom),
        accelerators: Some(accelerators),
        thermal: Some(thermal),
        status,
        ..Default::default()
    }
}

pub fn decode_procs(
    source: &str,
    ps: &WindowsProcsRaw,
    prev: Option<&WindowsProcsRaw>,
    dt_ms: Option<u64>,
) -> PartialSnapshot {
    let prev_map: HashMap<ProcId, &WindowsProcRaw> = prev
        .map(|p| {
            p.procs
                .iter()
                .map(|x| (ProcId::new(x.pid, x.start_time_ms), x))
                .collect()
        })
        .unwrap_or_default();

    let mut out = Vec::with_capacity(ps.procs.len());
    for r in &ps.procs {
        let id = ProcId::new(r.pid, r.start_time_ms);
        let prev_proc = prev_map.get(&id).copied();
        let cpu_total_ns = r.user_100ns.saturating_add(r.kernel_100ns).saturating_mul(100);
        let cpu_pct = match (prev_proc, dt_ms.filter(|&d| d > 0)) {
            (Some(old), Some(dt)) => {
                let cur_100ns = r.user_100ns.saturating_add(r.kernel_100ns);
                let old_100ns = old.user_100ns.saturating_add(old.kernel_100ns);
                let d_ms = cur_100ns.saturating_sub(old_100ns) as f64 / 10_000.0;
                Measured::exact(
                    (d_ms / dt as f64 * 100.0).max(0.0),
                    "Δ SystemProcessInformation CPU",
                )
            }
            _ => Measured::unavailable(WIN_PROC_SRC, "needs two samples"),
        };
        let disk_io = match (prev_proc, dt_ms.filter(|&d| d > 0)) {
            (Some(old), Some(dt)) => DiskIo {
                read_bytes: Measured::exact(r.read_bytes, "SystemProcessInformation:ReadTransferCount"),
                write_bytes: Measured::exact(r.write_bytes, "SystemProcessInformation:WriteTransferCount"),
                read_rate: Measured::exact(
                    r.read_bytes.saturating_sub(old.read_bytes) as f64 * 1000.0 / dt as f64,
                    "Δ SystemProcessInformation:ReadTransferCount",
                ),
                write_rate: Measured::exact(
                    r.write_bytes.saturating_sub(old.write_bytes) as f64 * 1000.0 / dt as f64,
                    "Δ SystemProcessInformation:WriteTransferCount",
                ),
            },
            _ => DiskIo {
                read_bytes: Measured::exact(r.read_bytes, "SystemProcessInformation:ReadTransferCount"),
                write_bytes: Measured::exact(r.write_bytes, "SystemProcessInformation:WriteTransferCount"),
                ..Default::default()
            },
        };
        let swapped = if r.private_bytes > r.private_working_set {
            Measured::estimate(
                r.private_bytes - r.private_working_set,
                "PrivatePageCount − WorkingSetPrivateSize",
            )
        } else {
            Measured::exact(0, "PrivatePageCount − WorkingSetPrivateSize")
        };
        let gpu = match r.gpu_bytes {
            Some(g) => Measured::exact(g, "NVML/D3DKMT per-process VRAM"),
            None => Measured::unavailable("windows.gpu", "per-process GPU memory unavailable"),
        };
        let cmdline = r.argv.clone().unwrap_or_else(|| {
            if !r.exe.is_empty() {
                vec![r.exe.clone()]
            } else if !r.name.is_empty() {
                vec![r.name.clone()]
            } else {
                Vec::new()
            }
        });
        let mut p = Process {
            id,
            ppid: (r.ppid > 0).then_some(r.ppid),
            name: r.name.clone(),
            exe: r.exe.clone(),
            cmdline,
            cwd: r.cwd.clone(),
            uid: r.uid,
            user: None,
            state: if r.running_threads > 0 {
                ProcState::Running
            } else {
                ProcState::Sleeping
            },
            threads: Some(r.threads),
            cpu_pct,
            cpu_time_s: Measured::exact(cpu_total_ns as f64 / 1e9, "SystemProcessInformation CPU time"),
            mem: MemBreakdown {
                resident: Measured::exact(r.working_set, "SystemProcessInformation:WorkingSetSize"),
                footprint_or_pss: Measured::exact(
                    r.private_working_set,
                    "SystemProcessInformation:WorkingSetPrivateSize",
                ),
                gpu,
                compressed: Measured::unavailable(
                    "MemCompression",
                    "aggregated in MemCompression system process",
                ),
                swapped: swapped.clone(),
                non_resident_est: swapped,
            },
            disk_io,
            oom_score: None,
            cgroup: None,
            bundle_id: r.package_family.clone(),
            responsible_pid: None,
            markers: r.markers.clone().unwrap_or_default(),
            model_files: Vec::new(),
            ..Default::default()
        };
        apply_probe(&mut p, r.probe.as_ref(), None);
        out.push(p);
    }

    let mut status = std::collections::BTreeMap::new();
    status.insert(
        source.to_string(),
        if ps.truncated {
            SourceStatus::Partial("time budget cut process enrichment short".into())
        } else {
            SourceStatus::Available
        },
    );
    PartialSnapshot {
        processes: Some(out),
        status,
        ..Default::default()
    }
}

fn win_tcp_state(state: Option<u32>) -> SockState {
    match state.unwrap_or(0) {
        1 | 12 => SockState::Closed,
        2 => SockState::Listen,
        3 | 4 => SockState::Opening,
        5 => SockState::Established,
        6..=11 => SockState::Closing,
        _ => SockState::Unknown,
    }
}

pub fn decode_net(source: &str, raw: &WindowsNetRaw) -> PartialSnapshot {
    let mut sockets = Vec::with_capacity(raw.sockets.len());
    for s in &raw.sockets {
        let Ok(lip) = s.laddr.parse::<IpAddr>() else {
            continue;
        };
        let proto = if s.proto.eq_ignore_ascii_case("udp") {
            Proto::Udp
        } else {
            Proto::Tcp
        };
        let state = if proto == Proto::Udp {
            SockState::Listen
        } else {
            win_tcp_state(s.tcp_state)
        };
        let peer = s
            .faddr
            .parse::<IpAddr>()
            .ok()
            .filter(|ip| !(ip.is_unspecified() && s.fport == 0))
            .map(|ip| Peer {
                port: s.fport,
                class: classify_ip(ip),
            });
        sockets.push(Socket {
            owner: ProcId::new(s.pid, s.start_time_ms),
            proto,
            family: if s.ipv6 { Family::Ipv6 } else { Family::Ipv4 },
            state,
            local: Some(Endpoint {
                addr: s.laddr.clone(),
                port: s.lport,
                class: classify_ip(lip),
            }),
            remote: peer,
            ..Default::default()
        });
    }
    let st = if raw.errors.is_empty() {
        SourceStatus::Available
    } else if !sockets.is_empty() {
        SourceStatus::Partial(
            raw.errors
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    } else {
        SourceStatus::Unavailable(
            raw.errors
                .values()
                .next()
                .cloned()
                .unwrap_or_else(|| "Windows socket tables unavailable".into()),
        )
    };
    let mut status = std::collections::BTreeMap::new();
    status.insert(source.to_string(), st);
    PartialSnapshot {
        net: Some(Net {
            sockets,
            source: WIN_NET_SRC.into(),
            ..Default::default()
        }),
        status,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{WindowsGpuRaw, WindowsSocketRaw};

    #[test]
    fn decodes_windows_host_procs_and_sockets_on_any_os() {
        let h0 = WindowsHostRaw {
            hostname: "DEVBOX-WIN11".into(),
            os_version: "Windows 11 (Build 26100)".into(),
            arch: "x86_64".into(),
            cpu_brand: Some("AMD Ryzen AI 9 HX 370".into()),
            cores_logical: 2,
            page_size: 4096,
            mem_total: 32 * 1024 * 1024 * 1024,
            mem_avail: 6 * 1024 * 1024 * 1024,
            system_cache: Some(4 * 1024 * 1024 * 1024),
            kernel_nonpaged: Some(512 * 1024 * 1024),
            kernel_paged: Some(512 * 1024 * 1024),
            compressed_bytes: Some(2 * 1024 * 1024 * 1024),
            commit_total: Some(38 * 1024 * 1024 * 1024),
            commit_limit: Some(48 * 1024 * 1024 * 1024),
            pagefile_total: Some(16 * 1024 * 1024 * 1024),
            pagefile_used: Some(12 * 1024 * 1024 * 1024),
            per_cpu_ticks: vec![[1_000, 2_000, 1_000], [2_000, 2_500, 500]],
            on_battery: Some(false),
            battery_saver: Some(false),
            gpus: vec![WindowsGpuRaw {
                id: "gpu0".into(),
                vendor: "nvidia".into(),
                name: "NVIDIA GeForce RTX 4090".into(),
                unified: false,
                dedicated_total: Some(24 * 1024 * 1024 * 1024),
                dedicated_used: Some(18 * 1024 * 1024 * 1024),
                util_pct: Some(74.0),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut h1 = h0.clone();
        h1.per_cpu_ticks = vec![[1_200, 3_000, 2_000], [2_500, 3_500, 1_000]];
        let hp = decode_host("windows.host", &h1, Some(&h0));
        assert_eq!(hp.host.as_ref().unwrap().os, OsKind::Windows);
        assert!(hp.cpu.as_ref().unwrap().total_pct.value.unwrap() > 50.0);
        assert_eq!(hp.accelerators.as_ref().unwrap()[0].vendor, GpuVendor::Nvidia);

        let p0 = WindowsProcsRaw {
            ncpu: 2,
            procs: vec![WindowsProcRaw {
                pid: 4242,
                ppid: 1000,
                uid: Some(1001),
                start_time_ms: 1_700_000_000_000,
                name: "ollama.exe".into(),
                exe: r"C:\Users\alice\AppData\Local\Programs\Ollama\ollama.exe".into(),
                threads: 16,
                running_threads: 2,
                working_set: 10 * 1024 * 1024 * 1024,
                private_working_set: 9 * 1024 * 1024 * 1024,
                private_bytes: 11 * 1024 * 1024 * 1024,
                gpu_bytes: Some(14 * 1024 * 1024 * 1024),
                user_100ns: 10_000_000,
                kernel_100ns: 5_000_000,
                ..Default::default()
            }],
            truncated: false,
        };
        let mut p1 = p0.clone();
        p1.procs[0].user_100ns = 20_000_000; // +1.0 s over 2 s = 50%
        let pp = decode_procs("windows.procs", &p1, Some(&p0), Some(2000));
        let proc0 = &pp.processes.unwrap()[0];
        assert_eq!(proc0.mem.footprint_or_pss.value, Some(9 * 1024 * 1024 * 1024));
        assert_eq!(proc0.mem.gpu.value, Some(14 * 1024 * 1024 * 1024));
        assert!((proc0.cpu_pct.value.unwrap() - 50.0).abs() < 1e-6);

        let net = WindowsNetRaw {
            sockets: vec![WindowsSocketRaw {
                pid: 4242,
                start_time_ms: 1_700_000_000_000,
                proto: "tcp".into(),
                ipv6: false,
                laddr: "127.0.0.1".into(),
                lport: 11434,
                faddr: "0.0.0.0".into(),
                fport: 0,
                tcp_state: Some(2),
            }],
            ..Default::default()
        };
        let np = decode_net("windows.net", &net);
        let sk = &np.net.unwrap().sockets[0];
        assert_eq!(sk.state, SockState::Listen);
        assert_eq!(sk.local.as_ref().unwrap().port, 11434);
    }
}
