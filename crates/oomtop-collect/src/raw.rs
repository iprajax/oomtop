//! `RawSample`: the serde-serializable output of a [`crate::Source`] (SPEC §6.1). File contents on Linux,
//! syscall result structs on macOS. Recorded by `tools/capture` into `fixtures/`, replayed through
//! [`crate::decode::decode`] on any OS.
//!
//! Privacy: environments never appear here. Sources convert allowlisted environment keys into
//! [`oomtop_core::Markers`] (hashed session ids) before building a `RawSample`.

use oomtop_core::Markers;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Source names used as `RawSample::source` and `Snapshot::source_status` keys.
pub mod names {
    pub const MACOS_HOST: &str = "macos.host";
    pub const MACOS_PROCS: &str = "macos.procs";
    pub const LINUX_HOST: &str = "linux.host";
    pub const LINUX_PROCS: &str = "linux.procs";
    /// Sockets per process (macOS): `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`.
    pub const MACOS_NET: &str = "macos.net";
    /// Sockets per process: `/proc/<pid>/fd` + `/proc/net/{tcp,tcp6,udp,udp6,unix}`.
    pub const LINUX_NET: &str = "linux.net";
    /// Windows host counters (RAM, Commit Charge, CPU, GPU via DXGI/NVML, power, WSL2 config).
    pub const WINDOWS_HOST: &str = "windows.host";
    /// Windows process listing (`NtQuerySystemInformation(SystemProcessInformation)` + PEB).
    pub const WINDOWS_PROCS: &str = "windows.procs";
    /// Windows IPv4/IPv6 TCP/UDP socket ownership (`GetExtendedTcpTable` / `GetExtendedUdpTable`).
    pub const WINDOWS_NET: &str = "windows.net";
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawSample {
    /// Source name, e.g. "macos.host".
    pub source: String,
    /// Wall clock, ms since the Unix epoch.
    pub taken_at_ms: u64,
    /// Time the read took, µs (for the ≤ 50 ms budget, SPEC §14).
    #[serde(default)]
    pub read_us: u64,
    pub payload: RawPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RawPayload {
    MacHost(MacHostRaw),
    MacProcs(MacProcsRaw),
    LinuxFiles(LinuxFilesRaw),
    /// Sockets per process (macOS), see [`MacNetRaw`].
    MacNet(MacNetRaw),
    /// Sockets per process (Linux), see [`LinuxNetRaw`].
    LinuxNet(LinuxNetRaw),
    /// Windows host-level data, see [`WindowsHostRaw`].
    WindowsHost(WindowsHostRaw),
    /// Windows process listing, see [`WindowsProcsRaw`].
    WindowsProcs(WindowsProcsRaw),
    /// Windows TCP/UDP socket tables, see [`WindowsNetRaw`].
    WindowsNet(WindowsNetRaw),
    /// The source could not read anything; decoders turn this into `SourceStatus::Unavailable`.
    Unavailable {
        reason: String,
    },
}

/// `xsw_usage` from `sysctl vm.swapusage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacSwap {
    pub total: u64,
    pub avail: u64,
    pub used: u64,
    pub encrypted: bool,
}

/// macOS host-level data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacHostRaw {
    /// Integer sysctls by name (hw.memsize, vm.pagesize, kern.memorystatus_level,
    /// kern.memorystatus_vm_pressure_level, iogpu.wired_limit_mb, hw.ncpu, hw.perflevel{0,1}.logicalcpu).
    pub sysctl: BTreeMap<String, i64>,
    /// String sysctls (hw.model, machdep.cpu.brand_string, kern.osproductversion, kern.hostname).
    pub sysctl_str: BTreeMap<String, String>,
    /// `host_statistics64(HOST_VM_INFO64)` fields by name (page counts / counters).
    pub vm: BTreeMap<String, u64>,
    pub swap: Option<MacSwap>,
    /// Free bytes on the swap volume (`statfs("/System/Volumes/VM")`, else `/`): how much further swap can
    /// grow (macOS adds swap files on demand). `None` in fixtures captured before it existed.
    pub swap_volume_free: Option<u64>,
    /// `host_statistics(HOST_CPU_LOAD_INFO)`: user, system, idle, nice ticks.
    pub cpu_ticks: Option<[u64; 4]>,
    /// `host_processor_info(PROCESSOR_CPU_LOAD_INFO)`: user, system, idle, nice ticks per logical CPU, in
    /// CPU-number order. Empty when unreadable or in older fixtures.
    pub per_cpu_ticks: Vec<[u64; 4]>,
    /// IOKit `cluster-type` per logical CPU ("E" / "P"; empty = unknown), parallel to `per_cpu_ticks`.
    pub core_clusters: Vec<String>,
    pub load_avg: Option<[f64; 3]>,
    /// `kern.boottime`, ms since epoch.
    pub boot_time_ms: Option<u64>,
    /// Per-field read errors (name → reason).
    pub errors: BTreeMap<String, String>,
}

/// `proc_pid_rusage(RUSAGE_INFO_V4)` subset. Times are Mach absolute units (see `MacProcsRaw::timebase`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacRusage {
    pub user_time: u64,
    pub system_time: u64,
    pub resident_size: u64,
    pub phys_footprint: u64,
    pub wired_size: u64,
    pub lifetime_max_phys_footprint: u64,
    pub diskio_bytesread: u64,
    pub diskio_byteswritten: u64,
    /// When this rusage was read (ms since epoch). The source re-reads an idle process only every few
    /// refreshes and repeats its last rusage in between; the decoder then takes CPU deltas over the real
    /// interval between reads. `None` in older fixtures (the sample interval is used).
    pub read_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacProcRaw {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub start_tvsec: u64,
    pub start_tvusec: u64,
    /// `pbi_status`: 1 idle, 2 run, 3 sleep, 4 stop, 5 zombie.
    pub status: u32,
    pub comm: String,
    pub name: String,
    pub path: String,
    pub threads: Option<u32>,
    /// `pti_numrunning` (threads currently runnable); `Some(0)` for a process idle since its last read,
    /// `None` when unreadable (other user) or in older fixtures.
    pub running_threads: Option<u32>,
    /// `None` when the process belongs to another user (EPERM) or exited mid-read.
    pub rusage: Option<MacRusage>,
    pub rusage_error: Option<String>,
    /// argv from `KERN_PROCARGS2` (same-user only). Redacted by `tools/capture` before storing fixtures.
    pub argv: Option<Vec<String>>,
    /// Allowlisted marker keys from the process environment (values hashed).
    pub markers: Option<Markers>,
    pub responsible_pid: Option<u32>,
    /// Staleness inputs (cwd, executable and transcript checks); `None` until first checked and in older
    /// fixtures.
    pub probe: Option<ProcProbeRaw>,
}

/// Staleness inputs for one process (SPEC §5 "Time and staleness"), from cached filesystem checks that the
/// procs source rotates through within its time budget (`crate::probe`). Every field is optional: `None`
/// means not checked (yet), never "fine". No file content is ever read, only metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProcProbeRaw {
    /// macOS only: the working directory (`PROC_PIDVNODEPATHINFO`, same user). Linux keeps the
    /// `<pid>/cwd` link in `LinuxFilesRaw::files`.
    pub cwd: Option<String>,
    /// The working directory path still exists.
    pub cwd_exists: Option<bool>,
    /// The executable path still exists (Linux: checked only when the `exe` link says " (deleted)").
    pub exe_exists: Option<bool>,
    /// Modification time of the file now at the executable path, ms since the epoch (macOS).
    pub exe_mtime_ms: Option<u64>,
    /// Git root of the working directory (nearest ancestor with a `.git` entry), when there is one.
    pub git_root: Option<String>,
    /// Agent session roots: modification time of the session's transcript file, ms since the epoch.
    pub transcript_mtime_ms: Option<u64>,
    /// How the transcript was found: "session" (file named after the session id) or "newest" (the most
    /// recently modified transcript of the session's project directory).
    pub transcript_match: Option<String>,
    /// Why there is no transcript time for an agent session root.
    pub transcript_error: Option<String>,
    /// When these checks ran, ms since the epoch (they are repeated every ~30 s, not every sample).
    pub checked_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacProcsRaw {
    pub procs: Vec<MacProcRaw>,
    /// `mach_timebase_info` numer/denom (Mach units → ns). Apple Silicon: 125/3.
    pub timebase_numer: u32,
    pub timebase_denom: u32,
    pub ncpu: u32,
    /// true if the time budget cut the listing short (→ `SourceStatus::Partial`).
    pub truncated: bool,
}

/// Linux: file contents keyed by path relative to `/proc` ("meminfo", "1234/stat", "1234/exe" = readlink).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LinuxFilesRaw {
    pub files: BTreeMap<String, String>,
    /// Files that could not be read (path → reason).
    pub missing: BTreeMap<String, String>,
    /// Allowlisted markers per pid (environ is never stored).
    pub markers: BTreeMap<u32, Markers>,
    pub clk_tck: u64,
    pub page_size: u64,
    /// true if the time budget cut the listing short.
    pub truncated: bool,
    /// Staleness inputs per pid (`ProcProbeRaw`); empty in older fixtures.
    pub probes: BTreeMap<u32, ProcProbeRaw>,
}

/// One socket from `proc_pidfdinfo(pid, fd, PROC_PIDFDSOCKETINFO)` (`struct socket_fdinfo`,
/// `<sys/proc_info.h>`). Ports are in host order. Foreign addresses are redacted by `tools/capture`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacSocketRaw {
    pub fd: i32,
    /// `soi_family` (AF_INET 2, AF_INET6 30, AF_UNIX 1).
    pub family: i32,
    /// `soi_type` (SOCK_STREAM 1, SOCK_DGRAM 2).
    pub sock_type: i32,
    pub protocol: i32,
    /// `soi_kind` (SOCKINFO_IN 1, SOCKINFO_TCP 2, SOCKINFO_UN 3).
    pub kind: i32,
    /// `soi_options` (SO_ACCEPTCONN 0x2 = listening).
    pub options: i32,
    /// `soi_state` (SOI_S_ISCONNECTED 0x2).
    pub state: i32,
    /// `soi_pcb`: opaque handle of the protocol control block.
    pub pcb: u64,
    /// `tcpsi_state` (TSI_S_*), TCP only.
    pub tcp_state: Option<i32>,
    /// `insi_vflag` (INI_IPV4 1, INI_IPV6 2).
    pub vflag: u8,
    pub lport: u16,
    pub fport: u16,
    pub laddr: String,
    pub faddr: String,
    /// `unsi_addr` path (bound name), unix only.
    pub unix_path: Option<String>,
    /// `unsi_caddr` path (name of the socket connected to), unix only.
    pub unix_peer_path: Option<String>,
    /// `unsi_conn_pcb`: the peer's `soi_pcb`, unix only (0 = not connected).
    pub unix_conn_pcb: u64,
}

/// Sockets of one process. `read_ms` is when they were read: the source rotates through processes within
/// its budget (SPEC §6.2) and repeats the last read of the others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacProcSocketsRaw {
    pub pid: u32,
    pub start_tvsec: u64,
    pub start_tvusec: u64,
    pub read_ms: u64,
    pub sockets: Vec<MacSocketRaw>,
    /// Why the sockets could not be read (EPERM, exited).
    pub error: Option<String>,
}

/// macOS socket source output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MacNetRaw {
    pub procs: Vec<MacProcSocketsRaw>,
    /// Current-user processes listed this sample.
    pub procs_total: u32,
    /// Other users' processes (not readable without root).
    pub other_users: u32,
    /// The budget cut this read short; the rest carries earlier reads.
    pub truncated: bool,
}

/// Socket inodes of one Linux process (`/proc/<pid>/fd/*` → `socket:[inode]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LinuxProcSocketsRaw {
    pub pid: u32,
    /// Field 22 of `/proc/<pid>/stat` (clock ticks after boot).
    pub start_ticks: u64,
    pub read_ms: u64,
    pub inodes: Vec<u64>,
    /// Why the sockets could not be read ("permission denied", "other network namespace").
    pub error: Option<String>,
}

/// Linux socket source output. Tables are those of oomtop's own network namespace; processes in another
/// namespace are reported with an error instead of being joined against the wrong tables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LinuxNetRaw {
    /// `tcp`, `tcp6`, `udp`, `udp6`, `unix` → contents of `/proc/net/<name>`.
    pub tables: BTreeMap<String, String>,
    /// Tables that could not be read (name → reason).
    pub missing: BTreeMap<String, String>,
    pub procs: Vec<LinuxProcSocketsRaw>,
    /// Pinned boot time (s), for process identity.
    pub btime_s: Option<u64>,
    pub clk_tck: u64,
    /// Addresses in the tables are printed in host byte order: record it (all common targets are little).
    pub big_endian: bool,
    pub procs_total: u32,
    pub truncated: bool,
}

/// One GPU / accelerator adapter observed on Windows (DXGI + optional NVML enrichment).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsGpuRaw {
    pub id: String,
    /// `"nvidia"`, `"amd"`, `"intel"`, `"qualcomm"`, or `"other"`.
    pub vendor: String,
    pub name: String,
    /// True for integrated / SoC GPUs (Snapdragon X Adreno, AMD Ryzen APU, Intel Arc iGPU) whose primary
    /// memory pool is shared host RAM (`DedicatedVideoMemory < 512 MiB`).
    pub unified: bool,
    pub dedicated_total: Option<u64>,
    pub dedicated_used: Option<u64>,
    pub shared_budget: Option<u64>,
    pub shared_used: Option<u64>,
    pub util_pct: Option<f64>,
    pub power_w: Option<f64>,
    pub temp_c: Option<f64>,
    pub clock_mhz: Option<f64>,
    pub max_clock_mhz: Option<f64>,
}

/// Windows host-level raw sample (`GetPerformanceInfo`, `GlobalMemoryStatusEx`, per-CPU performance, DXGI/NVML).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsHostRaw {
    pub hostname: String,
    pub os_version: String,
    pub arch: String,
    pub model: Option<String>,
    pub cpu_brand: Option<String>,
    pub cores_logical: u32,
    pub cores_performance: Option<u32>,
    pub cores_efficiency: Option<u32>,
    /// `"P"`, `"E"`, or `""` per logical processor.
    pub core_kinds: Vec<String>,
    pub page_size: u64,
    pub boot_time_ms: Option<u64>,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub system_cache: Option<u64>,
    pub kernel_nonpaged: Option<u64>,
    pub kernel_paged: Option<u64>,
    /// Working set of the `MemCompression` system process, when present.
    pub compressed_bytes: Option<u64>,
    /// System commit charge (`CommitTotal * PageSize`).
    pub commit_total: Option<u64>,
    /// System commit ceiling (`CommitLimit * PageSize` = RAM + pagefiles).
    pub commit_limit: Option<u64>,
    pub pagefile_total: Option<u64>,
    pub pagefile_used: Option<u64>,
    /// `[idle_100ns, kernel_incl_idle_100ns, user_100ns]` per logical CPU.
    pub per_cpu_ticks: Vec<[u64; 3]>,
    pub on_battery: Option<bool>,
    pub battery_pct: Option<f64>,
    pub battery_saver: Option<bool>,
    pub gpus: Vec<WindowsGpuRaw>,
    /// Configured `[wsl2] memory=` ceiling from `%USERPROFILE%\.wslconfig`, if set.
    pub wsl_memory_limit: Option<u64>,
    pub errors: BTreeMap<String, String>,
}

/// One Windows process from `NtQuerySystemInformation(SystemProcessInformation)` + handle/PEB enrichment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsProcRaw {
    pub pid: u32,
    pub ppid: u32,
    /// Stable integer user id derived from the process token user SID RID.
    pub uid: Option<u32>,
    pub start_time_ms: u64,
    pub name: String,
    pub exe: String,
    pub threads: u32,
    pub running_threads: u32,
    pub working_set: u64,
    /// `WorkingSetPrivateSize`: private resident bytes (Windows analog of macOS `phys_footprint` / Linux PSS).
    pub private_working_set: u64,
    /// `PrivatePageCount` / `PagefileUsage`: private committed bytes.
    pub private_bytes: u64,
    pub gpu_bytes: Option<u64>,
    pub user_100ns: u64,
    pub kernel_100ns: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub argv: Option<Vec<String>>,
    pub cwd: Option<String>,
    /// MSIX / AppX `GetPackageFamilyName` when packaged (Windows analog of macOS `.app` bundle id).
    pub package_family: Option<String>,
    pub markers: Option<Markers>,
    pub probe: Option<ProcProbeRaw>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsProcsRaw {
    pub procs: Vec<WindowsProcRaw>,
    pub ncpu: u32,
    pub truncated: bool,
}

/// One IPv4/IPv6 TCP or UDP socket from `GetExtendedTcpTable` / `GetExtendedUdpTable`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsSocketRaw {
    pub pid: u32,
    pub start_time_ms: u64,
    /// `"tcp"` or `"udp"`.
    pub proto: String,
    pub ipv6: bool,
    pub laddr: String,
    pub lport: u16,
    pub faddr: String,
    pub fport: u16,
    /// `MIB_TCP_STATE` (2 = LISTEN, 3/4 = SYN, 5 = ESTAB, 6..11 = CLOSING, 1/12 = CLOSED).
    pub tcp_state: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowsNetRaw {
    pub sockets: Vec<WindowsSocketRaw>,
    pub errors: BTreeMap<String, String>,
}
