//! Native Windows collectors (`windows.host`, `windows.procs`, `windows.net`) and TOCTOU-free process
//! actuation (`x86_64` and `aarch64`).
//!
//! Zero external crate dependencies: uses direct `extern "system"` FFI against standard Windows system
//! DLLs (`kernel32.dll`, `ntdll.dll`, `psapi.dll`, `advapi32.dll`, `iphlpapi.dll`, `user32.dll`), plus
//! runtime `LoadLibraryExW` for `dxgi.dll` (vendor-neutral VRAM & shared GPU budget across NVIDIA, AMD,
//! Intel, and Qualcomm Snapdragon X Adreno) and `nvml.dll` (NVIDIA GPU utilization, power, clocks, thermals,
//! and per-process VRAM).

use crate::probe::{agent_kind, FsProbe, ProbeInput};
use crate::raw::{
    names, RawPayload, RawSample, WindowsGpuRaw, WindowsHostRaw, WindowsNetRaw, WindowsProcRaw,
    WindowsProcsRaw, WindowsSocketRaw,
};
use crate::signal::{Signal, SignalError};
use crate::{now_ms, Source, SourceError};
use oomtop_core::redact::markers_from_env;
use oomtop_core::ProcId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

// Windows epoch (1601-01-01) → Unix epoch (1970-01-01) in 100-ns ticks.
const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

type Handle = *mut c_void;
type Bool = i32;
type NtStatus = i32;

const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_SUSPEND_RESUME: u32 = 0x0800;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x0008;

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const STATUS_INFO_LENGTH_MISMATCH: NtStatus = -1073741820; // 0xC0000004

const SYSTEM_PROCESS_INFORMATION_CLASS: u32 = 5;
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION_CLASS: u32 = 8;
const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;

const AF_INET: u32 = 2;
const AF_INET6: u32 = 23;
const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
const UDP_TABLE_OWNER_PID: u32 = 1;
const WM_CLOSE: u32 = 0x0010;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn to_u64(self) -> u64 {
        ((self.high as u64) << 32) | (self.low as u64)
    }
}

fn filetime_100ns_to_unix_ms(ft_100ns: u64) -> Option<u64> {
    (ft_100ns > EPOCH_DIFF_100NS).then(|| (ft_100ns - EPOCH_DIFF_100NS) / 10_000)
}

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

#[repr(C)]
struct PerformanceInformation {
    cb: u32,
    commit_total: usize,
    commit_limit: usize,
    commit_peak: usize,
    physical_total: usize,
    physical_available: usize,
    system_cache: usize,
    kernel_total: usize,
    kernel_paged: usize,
    kernel_nonpaged: usize,
    page_size: usize,
    handle_count: u32,
    process_count: u32,
    thread_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SystemProcessorPerformanceInformation {
    idle_time: i64,
    kernel_time: i64,
    user_time: i64,
    dpc_time: i64,
    interrupt_time: i64,
    interrupt_count: u32,
}

#[repr(C)]
struct SystemPowerStatus {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

#[repr(C)]
struct SystemInfo {
    processor_architecture: u16,
    reserved: u16,
    page_size: u32,
    min_app_addr: *mut c_void,
    max_app_addr: *mut c_void,
    active_processor_mask: usize,
    number_of_processors: u32,
    processor_type: u32,
    allocation_granularity: u32,
    processor_level: u16,
    processor_revision: u16,
}

#[repr(C)]
struct OsVersionInfoW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct SystemProcessInformation {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

#[repr(C)]
struct SystemThreadInformation {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: *mut c_void,
    client_id_unique_process: usize,
    client_id_unique_thread: usize,
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    thread_state: u32,
    wait_reason: u32,
}

#[repr(C)]
struct ProcessBasicInformation {
    reserved1: *mut c_void,
    peb_base_address: *mut c_void,
    reserved2: [*mut c_void; 2],
    unique_process_id: usize,
    reserved3: *mut c_void,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(desired_access: u32, inherit_handle: Bool, process_id: u32) -> Handle;
    fn CloseHandle(object: Handle) -> Bool;
    fn GetCurrentProcess() -> Handle;
    fn GetProcessTimes(
        process: Handle,
        creation_time: *mut FileTime,
        exit_time: *mut FileTime,
        kernel_time: *mut FileTime,
        user_time: *mut FileTime,
    ) -> Bool;
    fn TerminateProcess(process: Handle, exit_code: u32) -> Bool;
    fn QueryFullProcessImageNameW(process: Handle, flags: u32, exe_name: *mut u16, size: *mut u32) -> Bool;
    fn ReadProcessMemory(
        process: Handle,
        base_address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        bytes_read: *mut usize,
    ) -> Bool;
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> Bool;
    fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> Bool;
    fn GetNativeSystemInfo(info: *mut SystemInfo);
    fn GetTickCount64() -> u64;
    fn GetComputerNameExW(name_type: u32, buffer: *mut u16, size: *mut u32) -> Bool;
    fn LoadLibraryExW(file_name: *const u16, file: Handle, flags: u32) -> Handle;
    fn GetProcAddress(module: Handle, proc_name: *const u8) -> *mut c_void;
    fn GetPackageFamilyName(
        process: Handle,
        package_family_name_length: *mut u32,
        package_family_name: *mut u16,
    ) -> i32;
}

#[link(name = "psapi")]
extern "system" {
    fn GetPerformanceInfo(info: *mut PerformanceInformation, cb: u32) -> Bool;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(
        info_class: u32,
        system_info: *mut c_void,
        system_info_length: u32,
        return_length: *mut u32,
    ) -> NtStatus;
    fn NtQueryInformationProcess(
        process_handle: Handle,
        process_info_class: u32,
        process_info: *mut c_void,
        process_info_length: u32,
        return_length: *mut u32,
    ) -> NtStatus;
    fn RtlGetVersion(version_info: *mut OsVersionInfoW) -> NtStatus;
    fn NtSuspendProcess(process_handle: Handle) -> NtStatus;
    fn NtResumeProcess(process_handle: Handle) -> NtStatus;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, desired_access: u32, token: *mut Handle) -> Bool;
    fn GetTokenInformation(
        token: Handle,
        token_info_class: u32,
        token_info: *mut c_void,
        token_info_length: u32,
        return_length: *mut u32,
    ) -> Bool;
    fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
    fn GetSidSubAuthority(sid: *mut c_void, sub_authority: u32) -> *mut u32;
    fn IsValidSid(sid: *mut c_void) -> Bool;
    fn RegOpenKeyExW(
        hkey: usize,
        sub_key: *const u16,
        options: u32,
        sam_desired: u32,
        result: *mut usize,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: usize,
        value_name: *const u16,
        reserved: *mut u32,
        reg_type: *mut u32,
        data: *mut u8,
        cb_data: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: usize) -> i32;
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        tcp_table: *mut c_void,
        size: *mut u32,
        order: Bool,
        ul_af: u32,
        table_class: u32,
        reserved: u32,
    ) -> u32;
    fn GetExtendedUdpTable(
        udp_table: *mut c_void,
        size: *mut u32,
        order: Bool,
        ul_af: u32,
        table_class: u32,
        reserved: u32,
    ) -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(enum_func: unsafe extern "system" fn(Handle, isize) -> Bool, lparam: isize) -> Bool;
    fn GetWindowThreadProcessId(hwnd: Handle, process_id: *mut u32) -> u32;
    fn PostMessageW(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> Bool;
}

struct OwnedHandle(Handle);

impl OwnedHandle {
    fn new(h: Handle) -> Option<Self> {
        (!h.is_null()).then_some(OwnedHandle(h))
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Returns the current user's stable RID from our own process token SID.
pub fn current_user_rid() -> Option<u32> {
    token_user_rid(unsafe { GetCurrentProcess() })
}

fn token_user_rid(proc_handle: Handle) -> Option<u32> {
    let mut tok: Handle = null_mut();
    if unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut tok) } == 0 {
        return None;
    }
    let tok = OwnedHandle::new(tok)?;
    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(tok.0, 1, null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 4096 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    if unsafe {
        GetTokenInformation(
            tok.0,
            1, // TokenUser
            buf.as_mut_ptr() as *mut c_void,
            needed,
            &mut needed,
        )
    } == 0
    {
        return None;
    }
    let user = unsafe { &*(buf.as_ptr() as *const SidAndAttributes) };
    if user.sid.is_null() || unsafe { IsValidSid(user.sid) } == 0 {
        return None;
    }
    let count_ptr = unsafe { GetSidSubAuthorityCount(user.sid) };
    if count_ptr.is_null() {
        return None;
    }
    let count = unsafe { *count_ptr } as u32;
    if count == 0 {
        return None;
    }
    let sub_ptr = unsafe { GetSidSubAuthority(user.sid, count - 1) };
    (!sub_ptr.is_null()).then(|| unsafe { *sub_ptr })
}

fn handle_start_time_ms(h: Handle) -> Option<u64> {
    let mut create = FileTime::default();
    let mut exit = FileTime::default();
    let mut kern = FileTime::default();
    let mut user = FileTime::default();
    if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kern, &mut user) } == 0 {
        return None;
    }
    filetime_100ns_to_unix_ms(create.to_u64())
}

/// Start time in ms since Unix epoch for `pid`, using `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`.
pub fn process_start_time_ms(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let h = OwnedHandle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    handle_start_time_ms(h.0)
}

struct CloseWindowCtx {
    target_pid: u32,
    posted: u32,
}

unsafe extern "system" fn close_windows_cb(hwnd: Handle, lparam: isize) -> Bool {
    let ctx = &mut *(lparam as *mut CloseWindowCtx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.target_pid && PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
        ctx.posted += 1;
    }
    1
}

/// TOCTOU-free Windows process signalling: pins the kernel process object with `OpenProcess`, verifies its
/// exact `CreationTime` against `id.start_time`, and then acts on that pinned `HANDLE`.
pub fn send_signal(id: ProcId, sig: Signal) -> Result<(), SignalError> {
    let access = match sig {
        Signal::Term | Signal::Kill => PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
        Signal::Stop | Signal::Cont => PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SUSPEND_RESUME,
    };
    let h = unsafe { OpenProcess(access, 0, id.pid) };
    let Some(h) = OwnedHandle::new(h) else {
        let err = std::io::Error::last_os_error();
        return Err(match err.raw_os_error() {
            Some(ERROR_ACCESS_DENIED) => SignalError::Permission(id.pid),
            Some(ERROR_INVALID_PARAMETER) => SignalError::Gone(id.pid),
            _ => SignalError::Os(err.to_string()),
        });
    };
    let Some(found) = handle_start_time_ms(h.0) else {
        return Err(SignalError::Gone(id.pid));
    };
    if found != id.start_time {
        return Err(SignalError::IdentityMismatch {
            pid: id.pid,
            expected: id.start_time,
            found,
        });
    }
    match sig {
        Signal::Term => {
            let mut ctx = CloseWindowCtx {
                target_pid: id.pid,
                posted: 0,
            };
            unsafe {
                EnumWindows(close_windows_cb, &mut ctx as *mut CloseWindowCtx as isize);
            }
            if ctx.posted > 0 {
                return Ok(());
            }
            // Headless background daemons / console servers have no top-level HWND; terminate via the
            // verified HANDLE so reclaim frees their memory cleanly.
            if unsafe { TerminateProcess(h.0, 1) } != 0 {
                Ok(())
            } else {
                Err(SignalError::Os(std::io::Error::last_os_error().to_string()))
            }
        }
        Signal::Kill => {
            if unsafe { TerminateProcess(h.0, 1) } != 0 {
                Ok(())
            } else {
                Err(SignalError::Os(std::io::Error::last_os_error().to_string()))
            }
        }
        Signal::Stop => {
            let st = unsafe { NtSuspendProcess(h.0) };
            if st >= 0 {
                Ok(())
            } else {
                Err(SignalError::Os(format!("NtSuspendProcess status 0x{st:08x}")))
            }
        }
        Signal::Cont => {
            let st = unsafe { NtResumeProcess(h.0) };
            if st >= 0 {
                Ok(())
            } else {
                Err(SignalError::Os(format!("NtResumeProcess status 0x{st:08x}")))
            }
        }
    }
}

fn nt_query_buffer(class: u32, init_cap: usize) -> Result<Vec<u8>, String> {
    let mut cap = init_cap.max(16 * 1024);
    for _ in 0..8 {
        let mut buf = vec![0u8; cap];
        let mut ret_len: u32 = 0;
        let st = unsafe {
            NtQuerySystemInformation(class, buf.as_mut_ptr() as *mut c_void, cap as u32, &mut ret_len)
        };
        if st >= 0 {
            if (ret_len as usize) <= buf.len() && ret_len > 0 {
                buf.truncate(ret_len as usize);
            }
            return Ok(buf);
        }
        if st == STATUS_INFO_LENGTH_MISMATCH {
            cap = (ret_len as usize).max(cap * 2) + 64 * 1024;
            continue;
        }
        return Err(format!("NtQuerySystemInformation({class}) status 0x{st:08x}"));
    }
    Err(format!("NtQuerySystemInformation({class}) buffer kept growing"))
}

fn query_hostname() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // ComputerNameDnsHostname = 1
    if unsafe { GetComputerNameExW(1, buf.as_mut_ptr(), &mut len) } != 0 && len > 0 {
        return String::from_utf16_lossy(&buf[..len as usize]);
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows".into())
}

fn query_os_version() -> String {
    let mut vi: OsVersionInfoW = unsafe { zeroed() };
    vi.os_version_info_size = size_of::<OsVersionInfoW>() as u32;
    if unsafe { RtlGetVersion(&mut vi) } >= 0 && vi.major_version > 0 {
        let name = if vi.major_version == 10 && vi.build_number >= 22000 {
            "Windows 11"
        } else {
            "Windows 10"
        };
        format!(
            "{name} ({}.{}.{})",
            vi.major_version, vi.minor_version, vi.build_number
        )
    } else {
        "Windows".into()
    }
}

fn reg_string(subkey: &str, value: &str) -> Option<String> {
    const HKEY_LOCAL_MACHINE: usize = 0x8000_0002;
    const KEY_READ: u32 = 0x20019;
    let mut hk: usize = 0;
    let sk = wide_nul(subkey);
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, sk.as_ptr(), 0, KEY_READ, &mut hk) } != 0 {
        return None;
    }
    let vn = wide_nul(value);
    let mut ty: u32 = 0;
    let mut buf = vec![0u8; 512];
    let mut cb = buf.len() as u32;
    let rc = unsafe { RegQueryValueExW(hk, vn.as_ptr(), null_mut(), &mut ty, buf.as_mut_ptr(), &mut cb) };
    unsafe {
        RegCloseKey(hk);
    }
    if rc != 0 || cb < 2 {
        return None;
    }
    let words = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u16, (cb as usize) / 2) };
    let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
    let s = String::from_utf16_lossy(&words[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn parse_wslconfig_memory() -> Option<u64> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let text = std::fs::read_to_string(PathBuf::from(home).join(".wslconfig")).ok()?;
    for line in text.lines() {
        let l = line.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("memory") {
            if let Ok(b) = oomtop_core::units::parse_bytes(v.trim()) {
                return Some(b);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------------------
// Runtime NVML (`nvml.dll`) + DXGI (`dxgi.dll`) GPU Enumeration
// ---------------------------------------------------------------------------------------------------------

struct NvmlWin {
    device_get_count: unsafe extern "C" fn(*mut u32) -> i32,
    device_get_handle: unsafe extern "C" fn(u32, *mut *mut c_void) -> i32,
    device_get_name: unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32,
    device_get_memory: unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32,
    device_get_util: unsafe extern "C" fn(*mut c_void, *mut NvmlUtil) -> i32,
    device_get_power: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> i32>,
    device_get_temp: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    device_get_clock: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    device_get_max_clock: Option<unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32>,
    device_get_compute_procs: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut NvmlProcInfo) -> i32>,
    device_get_graphics_procs: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut NvmlProcInfo) -> i32>,
}

unsafe impl Send for NvmlWin {}
unsafe impl Sync for NvmlWin {}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtil {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmlProcInfo {
    pid: u32,
    used_gpu_memory: u64,
    gpu_instance_id: u32,
    compute_instance_id: u32,
}

#[allow(clippy::missing_transmute_annotations)]
fn nvml_win() -> Option<&'static NvmlWin> {
    static LIB: std::sync::OnceLock<Option<NvmlWin>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| unsafe {
        let name = wide_nul("nvml.dll");
        let mut h = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if h.is_null() {
            let fallback = wide_nul(r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll");
            h = LoadLibraryExW(fallback.as_ptr(), null_mut(), 0);
        }
        if h.is_null() {
            return None;
        }
        let sym = |s: &std::ffi::CStr| -> Option<*mut c_void> {
            let p = GetProcAddress(h, s.as_ptr().cast::<u8>());
            (!p.is_null()).then_some(p)
        };
        let init: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym(c"nvmlInit_v2")?);
        if init() != 0 {
            return None;
        }
        Some(NvmlWin {
            device_get_count: std::mem::transmute(sym(c"nvmlDeviceGetCount_v2")?),
            device_get_handle: std::mem::transmute(sym(c"nvmlDeviceGetHandleByIndex_v2")?),
            device_get_name: std::mem::transmute(sym(c"nvmlDeviceGetName")?),
            device_get_memory: std::mem::transmute(sym(c"nvmlDeviceGetMemoryInfo")?),
            device_get_util: std::mem::transmute(sym(c"nvmlDeviceGetUtilizationRates")?),
            device_get_power: sym(c"nvmlDeviceGetPowerUsage").map(|p| std::mem::transmute(p)),
            device_get_temp: sym(c"nvmlDeviceGetTemperature").map(|p| std::mem::transmute(p)),
            device_get_clock: sym(c"nvmlDeviceGetClockInfo").map(|p| std::mem::transmute(p)),
            device_get_max_clock: sym(c"nvmlDeviceGetMaxClockInfo").map(|p| std::mem::transmute(p)),
            device_get_compute_procs: sym(c"nvmlDeviceGetComputeRunningProcesses_v3")
                .or_else(|| sym(c"nvmlDeviceGetComputeRunningProcesses"))
                .map(|p| std::mem::transmute(p)),
            device_get_graphics_procs: sym(c"nvmlDeviceGetGraphicsRunningProcesses_v3")
                .or_else(|| sym(c"nvmlDeviceGetGraphicsRunningProcesses"))
                .map(|p| std::mem::transmute(p)),
        })
    })
    .as_ref()
}

fn query_nvml_gpus() -> (Vec<WindowsGpuRaw>, HashMap<u32, u64>) {
    let mut gpus = Vec::new();
    let mut proc_vram: HashMap<u32, u64> = HashMap::new();
    let Some(nv) = nvml_win() else {
        return (gpus, proc_vram);
    };
    unsafe {
        let mut count: u32 = 0;
        if (nv.device_get_count)(&mut count) != 0 {
            return (gpus, proc_vram);
        }
        for idx in 0..count.min(16) {
            let mut dev: *mut c_void = null_mut();
            if (nv.device_get_handle)(idx, &mut dev) != 0 || dev.is_null() {
                continue;
            }
            let mut name_buf = [0u8; 96];
            let name = if (nv.device_get_name)(dev, name_buf.as_mut_ptr(), name_buf.len() as u32) == 0 {
                let end = name_buf.iter().position(|&b| b == 0).unwrap_or(name_buf.len());
                String::from_utf8_lossy(&name_buf[..end]).into_owned()
            } else {
                format!("NVIDIA GPU {idx}")
            };
            let mut mem = NvmlMemory::default();
            let has_mem = (nv.device_get_memory)(dev, &mut mem) == 0;
            let mut util = NvmlUtil::default();
            let has_util = (nv.device_get_util)(dev, &mut util) == 0;
            let mut mw: u32 = 0;
            let power_w = nv
                .device_get_power
                .filter(|f| f(dev, &mut mw) == 0)
                .map(|_| mw as f64 / 1000.0);
            let mut tc: u32 = 0;
            let temp_c = nv
                .device_get_temp
                .filter(|f| f(dev, 0, &mut tc) == 0)
                .map(|_| tc as f64);
            let mut clk: u32 = 0;
            let clock_mhz = nv
                .device_get_clock
                .filter(|f| f(dev, 1, &mut clk) == 0)
                .map(|_| clk as f64);
            let mut mclk: u32 = 0;
            let max_clock_mhz = nv
                .device_get_max_clock
                .filter(|f| f(dev, 1, &mut mclk) == 0)
                .map(|_| mclk as f64);
            for getter in [nv.device_get_compute_procs, nv.device_get_graphics_procs]
                .into_iter()
                .flatten()
            {
                let mut n: u32 = 64;
                let mut arr = vec![NvmlProcInfo::default(); n as usize];
                let rc = getter(dev, &mut n, arr.as_mut_ptr());
                if rc == 0 {
                    for p in &arr[..(n as usize).min(arr.len())] {
                        if p.pid > 0 && p.used_gpu_memory < (1u64 << 50) {
                            let e = proc_vram.entry(p.pid).or_insert(0);
                            *e = (*e).max(p.used_gpu_memory);
                        }
                    }
                }
            }
            gpus.push(WindowsGpuRaw {
                id: format!("gpu{idx}"),
                vendor: "nvidia".into(),
                name,
                unified: false,
                dedicated_total: has_mem.then_some(mem.total),
                dedicated_used: has_mem.then_some(mem.used),
                util_pct: has_util.then_some(util.gpu as f64),
                power_w,
                temp_c,
                clock_mhz,
                max_clock_mhz,
                ..Default::default()
            });
        }
    }
    (gpus, proc_vram)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

#[repr(C)]
struct DxgiAdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    adapter_luid_low: u32,
    adapter_luid_high: i32,
    flags: u32,
}

#[repr(C)]
#[derive(Default)]
struct DxgiQueryVideoMemoryInfo {
    budget: u64,
    current_usage: u64,
    available_for_reservation: u64,
    current_reservation: u64,
}

// IDXGIFactory1: {770aae78-f26f-4dba-a829-253c83d1b387}
const IID_IDXGI_FACTORY1: Guid = Guid {
    d1: 0x770a_ae78,
    d2: 0xf26f,
    d3: 0x4dba,
    d4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
};
// IDXGIAdapter3: {645967A4-1392-4310-A798-8053CE3E93FD}
const IID_IDXGI_ADAPTER3: Guid = Guid {
    d1: 0x6459_67a4,
    d2: 0x1392,
    d3: 0x4310,
    d4: [0xa7, 0x98, 0x80, 0x53, 0xce, 0x3e, 0x93, 0xfd],
};

/// Vendor-neutral DXGI GPU enumeration (`dxgi.dll`): works on AMD, Intel, NVIDIA, and Qualcomm Snapdragon X
/// Adreno GPUs without elevation.
#[allow(clippy::missing_transmute_annotations)]
fn query_dxgi_gpus() -> Vec<WindowsGpuRaw> {
    let mut out = Vec::new();
    unsafe {
        let dll = wide_nul("dxgi.dll");
        let h = LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if h.is_null() {
            return out;
        }
        let fp = GetProcAddress(h, c"CreateDXGIFactory1".as_ptr().cast::<u8>());
        if fp.is_null() {
            return out;
        }
        type CreateFactory1 = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
        let create: CreateFactory1 = std::mem::transmute(fp);
        let mut factory: *mut c_void = null_mut();
        if create(&IID_IDXGI_FACTORY1, &mut factory) < 0 || factory.is_null() {
            return out;
        }
        // IUnknown::Release is vtable[2]; IDXGIFactory1::EnumAdapters1 is vtable[12].
        let f_vtbl = *(factory as *const *const usize);
        let release_factory: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*f_vtbl.add(2));
        let enum_adapters1: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(*f_vtbl.add(12));

        for idx in 0..8u32 {
            let mut adapter1: *mut c_void = null_mut();
            if enum_adapters1(factory, idx, &mut adapter1) < 0 || adapter1.is_null() {
                break;
            }
            let a_vtbl = *(adapter1 as *const *const usize);
            let qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 =
                std::mem::transmute(*a_vtbl.add(0));
            let rel_a1: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*a_vtbl.add(2));
            // IDXGIAdapter1::GetDesc1 is vtable[10].
            let get_desc1: unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32 =
                std::mem::transmute(*a_vtbl.add(10));

            let mut desc: DxgiAdapterDesc1 = zeroed();
            if get_desc1(adapter1, &mut desc) >= 0 && (desc.flags & 2) == 0 {
                // (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE == 0): real hardware adapter.
                let end = desc
                    .description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.description.len());
                let name = String::from_utf16_lossy(&desc.description[..end])
                    .trim()
                    .to_string();
                let vendor = match desc.vendor_id {
                    0x10DE => "nvidia",
                    0x1002 | 0x1022 => "amd",
                    0x8086 => "intel",
                    0x5143 | 0x4D4F4351 => "qualcomm",
                    _ => "other",
                };
                let dedicated = desc.dedicated_video_memory as u64;
                let shared = desc.shared_system_memory as u64;
                let unified = dedicated < 512 * 1024 * 1024 && shared > 0;
                let mut local_info = DxgiQueryVideoMemoryInfo::default();
                let mut nonlocal_info = DxgiQueryVideoMemoryInfo::default();
                let mut has_q = false;
                let mut adapter3: *mut c_void = null_mut();
                if qi(adapter1, &IID_IDXGI_ADAPTER3, &mut adapter3) >= 0 && !adapter3.is_null() {
                    let a3_vtbl = *(adapter3 as *const *const usize);
                    let rel_a3: unsafe extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(*a3_vtbl.add(2));
                    // IDXGIAdapter3::QueryVideoMemoryInfo is vtable[14].
                    let qvmi: unsafe extern "system" fn(
                        *mut c_void,
                        u32,
                        u32,
                        *mut DxgiQueryVideoMemoryInfo,
                    ) -> i32 = std::mem::transmute(*a3_vtbl.add(14));
                    let ok0 = qvmi(adapter3, 0, 0, &mut local_info) >= 0;
                    let ok1 = qvmi(adapter3, 0, 1, &mut nonlocal_info) >= 0;
                    has_q = ok0 || ok1;
                    rel_a3(adapter3);
                }
                out.push(WindowsGpuRaw {
                    id: format!("gpu{}", out.len()),
                    vendor: vendor.into(),
                    name,
                    unified,
                    dedicated_total: (dedicated > 0).then_some(dedicated),
                    dedicated_used: has_q.then_some(local_info.current_usage),
                    shared_budget: if has_q && nonlocal_info.budget > 0 {
                        Some(nonlocal_info.budget)
                    } else if has_q && unified && local_info.budget > 0 {
                        Some(local_info.budget)
                    } else {
                        (shared > 0).then_some(shared)
                    },
                    shared_used: has_q.then_some(if unified && local_info.current_usage > 0 {
                        local_info.current_usage
                    } else {
                        nonlocal_info.current_usage
                    }),
                    ..Default::default()
                });
            }
            rel_a1(adapter1);
        }
        release_factory(factory);
    }
    out
}

fn find_mem_compression_bytes() -> Option<u64> {
    let buf = nt_query_buffer(SYSTEM_PROCESS_INFORMATION_CLASS, 256 * 1024).ok()?;
    let mut off = 0usize;
    while off + size_of::<SystemProcessInformation>() <= buf.len() {
        let spi = unsafe { &*(buf.as_ptr().add(off) as *const SystemProcessInformation) };
        if !spi.image_name.buffer.is_null() && spi.image_name.length >= 2 {
            let slice = unsafe {
                std::slice::from_raw_parts(spi.image_name.buffer, (spi.image_name.length as usize) / 2)
            };
            let name = String::from_utf16_lossy(slice);
            if name.eq_ignore_ascii_case("MemCompression") || name.eq_ignore_ascii_case("Memory Compression")
            {
                return Some(spi.working_set_size as u64);
            }
        }
        if spi.next_entry_offset == 0 {
            break;
        }
        off = off.saturating_add(spi.next_entry_offset as usize);
    }
    None
}

// ---------------------------------------------------------------------------------------------------------
// WindowsHostSource
// ---------------------------------------------------------------------------------------------------------

pub struct WindowsHostSource {
    hostname: String,
    os_version: String,
    cpu_brand: Option<String>,
    model: Option<String>,
}

impl WindowsHostSource {
    pub fn new() -> Self {
        WindowsHostSource {
            hostname: query_hostname(),
            os_version: query_os_version(),
            cpu_brand: reg_string(
                r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
                "ProcessorNameString",
            ),
            model: reg_string(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemProductName"),
        }
    }
}

impl Default for WindowsHostSource {
    fn default() -> Self {
        Self::new()
    }
}

impl Source for WindowsHostSource {
    fn name(&self) -> &'static str {
        names::WINDOWS_HOST
    }

    fn read(&mut self, _budget: Duration) -> Result<RawSample, SourceError> {
        let started = Instant::now();
        let taken_at_ms = now_ms();
        let mut errors = BTreeMap::new();

        let mut sys: SystemInfo = unsafe { zeroed() };
        unsafe {
            GetNativeSystemInfo(&mut sys);
        }
        let ncpu = sys.number_of_processors.max(1);
        let page_size = (sys.page_size as u64).max(4096);

        let mut ms: MemoryStatusEx = unsafe { zeroed() };
        ms.length = size_of::<MemoryStatusEx>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut ms) } == 0 {
            return Err(SourceError::Io(format!(
                "GlobalMemoryStatusEx: {}",
                std::io::Error::last_os_error()
            )));
        }

        let mut pi: PerformanceInformation = unsafe { zeroed() };
        pi.cb = size_of::<PerformanceInformation>() as u32;
        let has_pi = unsafe { GetPerformanceInfo(&mut pi, pi.cb) } != 0;
        if !has_pi {
            errors.insert(
                "GetPerformanceInfo".into(),
                std::io::Error::last_os_error().to_string(),
            );
        }
        let ps = if has_pi && pi.page_size > 0 {
            pi.page_size as u64
        } else {
            page_size
        };

        let commit_total = has_pi.then(|| (pi.commit_total as u64).saturating_mul(ps));
        let commit_limit = has_pi.then(|| (pi.commit_limit as u64).saturating_mul(ps));
        let pagefile_total = Some(ms.total_page_file.saturating_sub(ms.total_phys));
        let pagefile_used = pagefile_total.map(|tot| {
            let avail_pf = ms.avail_page_file.saturating_sub(ms.avail_phys);
            tot.saturating_sub(avail_pf)
        });

        // Per-CPU performance ticks.
        let mut per_cpu_ticks = Vec::new();
        let mut perf_buf = vec![SystemProcessorPerformanceInformation::default(); ncpu as usize];
        let mut ret: u32 = 0;
        let st = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION_CLASS,
                perf_buf.as_mut_ptr() as *mut c_void,
                (perf_buf.len() * size_of::<SystemProcessorPerformanceInformation>()) as u32,
                &mut ret,
            )
        };
        if st >= 0 {
            let got = (ret as usize / size_of::<SystemProcessorPerformanceInformation>()).min(perf_buf.len());
            for c in &perf_buf[..got] {
                per_cpu_ticks.push([
                    c.idle_time.max(0) as u64,
                    c.kernel_time.max(0) as u64,
                    c.user_time.max(0) as u64,
                ]);
            }
        } else {
            errors.insert("cpu_ticks".into(), format!("status 0x{st:08x}"));
        }

        let mut pwr: SystemPowerStatus = unsafe { zeroed() };
        let (on_battery, battery_pct, battery_saver) = if unsafe { GetSystemPowerStatus(&mut pwr) } != 0 {
            let on_batt = match pwr.ac_line_status {
                0 => Some(true),
                1 => Some(false),
                _ => None,
            };
            let pct = (pwr.battery_life_percent <= 100 && (pwr.battery_flag & 128) == 0)
                .then_some(pwr.battery_life_percent as f64);
            let saver = Some((pwr.system_status_flag & 1) != 0);
            (on_batt, pct, saver)
        } else {
            (None, None, None)
        };

        let (nv_gpus, _) = query_nvml_gpus();
        let dxgi_gpus = query_dxgi_gpus();
        let gpus = if !nv_gpus.is_empty() {
            let mut merged = nv_gpus;
            for dg in dxgi_gpus {
                if dg.vendor != "nvidia" {
                    merged.push(WindowsGpuRaw {
                        id: format!("gpu{}", merged.len()),
                        ..dg
                    });
                }
            }
            merged
        } else {
            dxgi_gpus
        };

        let uptime_ms = unsafe { GetTickCount64() };
        let boot_time_ms = Some(taken_at_ms.saturating_sub(uptime_ms));

        let payload = RawPayload::WindowsHost(WindowsHostRaw {
            hostname: self.hostname.clone(),
            os_version: self.os_version.clone(),
            arch: std::env::consts::ARCH.to_string(),
            model: self.model.clone(),
            cpu_brand: self.cpu_brand.clone(),
            cores_logical: ncpu,
            cores_performance: None,
            cores_efficiency: None,
            core_kinds: Vec::new(),
            page_size: ps,
            boot_time_ms,
            mem_total: ms.total_phys,
            mem_avail: ms.avail_phys,
            system_cache: has_pi.then(|| (pi.system_cache as u64).saturating_mul(ps)),
            kernel_nonpaged: has_pi.then(|| (pi.kernel_nonpaged as u64).saturating_mul(ps)),
            kernel_paged: has_pi.then(|| (pi.kernel_paged as u64).saturating_mul(ps)),
            compressed_bytes: find_mem_compression_bytes(),
            commit_total,
            commit_limit,
            pagefile_total,
            pagefile_used,
            per_cpu_ticks,
            on_battery,
            battery_pct,
            battery_saver,
            gpus,
            wsl_memory_limit: parse_wslconfig_memory(),
            errors,
        });

        Ok(RawSample {
            source: self.name().into(),
            taken_at_ms,
            read_us: started.elapsed().as_micros() as u64,
            payload,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------
// WindowsProcSource
// ---------------------------------------------------------------------------------------------------------

#[derive(Clone)]
struct CachedIdentity {
    exe: String,
    uid: Option<u32>,
    package_family: Option<String>,
    argv: Option<Vec<String>>,
    cwd: Option<String>,
    markers: Option<oomtop_core::Markers>,
}

pub struct WindowsProcSource {
    allowlist: Vec<String>,
    cache: HashMap<ProcId, CachedIdentity>,
    probe: FsProbe,
    my_rid: Option<u32>,
}

impl WindowsProcSource {
    pub fn new(allowlist: Vec<String>) -> Self {
        WindowsProcSource {
            allowlist,
            cache: HashMap::new(),
            probe: FsProbe::new(),
            my_rid: current_user_rid(),
        }
    }
}

/// Splits a Windows command line string into argv tokens following `CommandLineToArgvW` quoting rules.
fn split_windows_cmdline(cmd: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut backslashes = 0usize;
    let mut started = false;

    for ch in cmd.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                started = true;
            }
            '"' => {
                cur.extend(std::iter::repeat_n('\\', backslashes / 2));
                if backslashes.is_multiple_of(2) {
                    in_quotes = !in_quotes;
                } else {
                    cur.push('"');
                }
                backslashes = 0;
                started = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if backslashes > 0 {
                    cur.extend(std::iter::repeat_n('\\', backslashes));
                    backslashes = 0;
                }
                if started {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                if backslashes > 0 {
                    cur.extend(std::iter::repeat_n('\\', backslashes));
                    backslashes = 0;
                }
                cur.push(c);
                started = true;
            }
        }
    }
    if backslashes > 0 {
        cur.extend(std::iter::repeat_n('\\', backslashes));
    }
    if started || !cur.is_empty() {
        args.push(cur);
    }
    args
}

fn read_remote_bytes(h: Handle, addr: usize, buf: &mut [u8]) -> bool {
    if addr == 0 || buf.is_empty() {
        return false;
    }
    let mut read = 0usize;
    unsafe {
        ReadProcessMemory(
            h,
            addr as *const c_void,
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
            &mut read,
        ) != 0
            && read == buf.len()
    }
}

fn read_remote_unicode_string(h: Handle, us_addr: usize) -> Option<String> {
    let mut raw = [0u8; size_of::<UnicodeString>()];
    if !read_remote_bytes(h, us_addr, &mut raw) {
        return None;
    }
    let us: UnicodeString = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const UnicodeString) };
    let words = (us.length as usize) / 2;
    if words == 0 || words > 32_768 || us.buffer.is_null() {
        return None;
    }
    let mut wbuf = vec![0u16; words];
    let byte_slice = unsafe { std::slice::from_raw_parts_mut(wbuf.as_mut_ptr() as *mut u8, words * 2) };
    if !read_remote_bytes(h, us.buffer as usize, byte_slice) {
        return None;
    }
    Some(String::from_utf16_lossy(&wbuf))
}

/// Reads same-user PEB `RTL_USER_PROCESS_PARAMETERS` (`CurrentDirectory`, `CommandLine`, and allowlisted
/// environment markers — environment values are hashed immediately and never stored).
#[cfg(target_pointer_width = "64")]
fn read_peb_params(
    h: Handle,
    allowlist: &[String],
) -> (Option<Vec<String>>, Option<String>, Option<oomtop_core::Markers>) {
    let mut pbi: ProcessBasicInformation = unsafe { zeroed() };
    let mut ret: u32 = 0;
    if unsafe {
        NtQueryInformationProcess(
            h,
            PROCESS_BASIC_INFORMATION_CLASS,
            &mut pbi as *mut _ as *mut c_void,
            size_of::<ProcessBasicInformation>() as u32,
            &mut ret,
        )
    } < 0
        || pbi.peb_base_address.is_null()
    {
        return (None, None, None);
    }
    // 64-bit PEB (x86_64 and ARM64): ProcessParameters pointer is at PEB + 0x20.
    let mut pbuf = [0u8; 8];
    if !read_remote_bytes(h, pbi.peb_base_address as usize + 0x20, &mut pbuf) {
        return (None, None, None);
    }
    let params_ptr = usize::from_ne_bytes(pbuf);
    if params_ptr == 0 {
        return (None, None, None);
    }
    // RTL_USER_PROCESS_PARAMETERS (64-bit): CurrentDirectory.DosPath @ +0x38, CommandLine @ +0x70,
    // Environment @ +0x80, EnvironmentSize @ +0x3F0.
    let cwd = read_remote_unicode_string(h, params_ptr + 0x38)
        .map(|c| c.trim_end_matches(['\\', '/']).to_string())
        .filter(|c| !c.is_empty());
    let argv = read_remote_unicode_string(h, params_ptr + 0x70)
        .map(|c| split_windows_cmdline(&c))
        .filter(|v| !v.is_empty());

    let mut env_ptr_buf = [0u8; 8];
    let mut env_sz_buf = [0u8; 8];
    let markers = if !allowlist.is_empty()
        && read_remote_bytes(h, params_ptr + 0x80, &mut env_ptr_buf)
        && read_remote_bytes(h, params_ptr + 0x3F0, &mut env_sz_buf)
    {
        let env_ptr = usize::from_ne_bytes(env_ptr_buf);
        let env_sz = usize::from_ne_bytes(env_sz_buf).min(256 * 1024);
        if env_ptr != 0 && env_sz >= 4 {
            let mut raw_env = vec![0u16; env_sz / 2];
            let mut got = 0usize;
            let ok = unsafe {
                ReadProcessMemory(
                    h,
                    env_ptr as *const c_void,
                    raw_env.as_mut_ptr() as *mut c_void,
                    raw_env.len() * 2,
                    &mut got,
                ) != 0
            };
            if ok && got >= 4 {
                let words = &raw_env[..got / 2];
                let mut pairs: Vec<(String, String)> = Vec::new();
                for entry in words.split(|&w| w == 0) {
                    if entry.is_empty() {
                        break;
                    }
                    let s = String::from_utf16_lossy(entry);
                    if let Some((k, v)) = s.split_once('=') {
                        if !k.is_empty() && oomtop_core::redact::is_allowlisted(k, allowlist) {
                            pairs.push((k.to_string(), v.to_string()));
                        }
                    }
                }
                let m = markers_from_env(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())), allowlist);
                (!m.keys.is_empty() || m.session_id.is_some()).then_some(m)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    (argv, cwd, markers)
}

#[cfg(not(target_pointer_width = "64"))]
fn read_peb_params(
    _h: Handle,
    _allowlist: &[String],
) -> (Option<Vec<String>>, Option<String>, Option<oomtop_core::Markers>) {
    (None, None, None)
}

fn inspect_process_once(pid: u32, my_rid: Option<u32>, allowlist: &[String]) -> CachedIdentity {
    let mut out = CachedIdentity {
        exe: String::new(),
        uid: None,
        package_family: None,
        argv: None,
        cwd: None,
        markers: None,
    };
    if pid <= 4 {
        return out;
    }
    let Some(hl) = OwnedHandle::new(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) }) else {
        return out;
    };
    let mut path_buf = [0u16; 1024];
    let mut plen = path_buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(hl.0, 0, path_buf.as_mut_ptr(), &mut plen) } != 0 && plen > 0 {
        out.exe = String::from_utf16_lossy(&path_buf[..plen as usize]);
    }
    out.uid = token_user_rid(hl.0);
    let mut pfn_buf = [0u16; 128];
    let mut pfn_len = pfn_buf.len() as u32;
    if unsafe { GetPackageFamilyName(hl.0, &mut pfn_len, pfn_buf.as_mut_ptr()) } == 0 && pfn_len > 1 {
        let s = String::from_utf16_lossy(&pfn_buf[..(pfn_len as usize).saturating_sub(1)]);
        if !s.is_empty() {
            out.package_family = Some(s);
        }
    }
    let same_user = match (out.uid, my_rid) {
        (Some(u), Some(me)) => u == me,
        _ => true,
    };
    if same_user {
        if let Some(hr) =
            OwnedHandle::new(unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) })
        {
            let (argv, cwd, markers) = read_peb_params(hr.0, allowlist);
            out.argv = argv;
            out.cwd = cwd;
            out.markers = markers;
        }
    }
    out
}

impl Source for WindowsProcSource {
    fn name(&self) -> &'static str {
        names::WINDOWS_PROCS
    }

    fn read(&mut self, budget: Duration) -> Result<RawSample, SourceError> {
        let started = Instant::now();
        let taken_at_ms = now_ms();
        let buf = nt_query_buffer(SYSTEM_PROCESS_INFORMATION_CLASS, 512 * 1024).map_err(SourceError::Io)?;
        let (_, proc_vram) = query_nvml_gpus();

        let mut sys: SystemInfo = unsafe { zeroed() };
        unsafe {
            GetNativeSystemInfo(&mut sys);
        }
        let ncpu = sys.number_of_processors.max(1);

        let mut procs = Vec::new();
        let mut seen = HashSet::new();
        let mut probe_seen = HashSet::new();
        let mut truncated = false;
        let mut off = 0usize;

        while off + size_of::<SystemProcessInformation>() <= buf.len() {
            let spi = unsafe { &*(buf.as_ptr().add(off) as *const SystemProcessInformation) };
            let pid = spi.unique_process_id as u32;
            if pid > 0 {
                let start_time_ms = filetime_100ns_to_unix_ms(spi.create_time.max(0) as u64).unwrap_or(0);
                let proc_id = ProcId::new(pid, start_time_ms);
                seen.insert(proc_id);
                probe_seen.insert((pid, start_time_ms));

                let name = if !spi.image_name.buffer.is_null() && spi.image_name.length >= 2 {
                    let slice = unsafe {
                        std::slice::from_raw_parts(
                            spi.image_name.buffer,
                            (spi.image_name.length as usize) / 2,
                        )
                    };
                    String::from_utf16_lossy(slice)
                } else if pid == 4 {
                    "System".into()
                } else {
                    format!("pid-{pid}")
                };

                // Count runnable threads (ThreadState == 1 Initialized, 2 Running, 3 Standby).
                let mut running_threads = 0u32;
                let threads_off = off + size_of::<SystemProcessInformation>();
                let n_thr = spi.number_of_threads as usize;
                if threads_off + n_thr * size_of::<SystemThreadInformation>() <= buf.len() {
                    let thrs = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr().add(threads_off) as *const SystemThreadInformation,
                            n_thr,
                        )
                    };
                    running_threads = thrs.iter().filter(|t| matches!(t.thread_state, 1..=3)).count() as u32;
                }

                let ident = if let Some(c) = self.cache.get(&proc_id) {
                    c.clone()
                } else if started.elapsed() < budget.mul_f64(0.80) {
                    let c = inspect_process_once(pid, self.my_rid, &self.allowlist);
                    self.cache.insert(proc_id, c.clone());
                    c
                } else {
                    truncated = true;
                    CachedIdentity {
                        exe: String::new(),
                        uid: None,
                        package_family: None,
                        argv: None,
                        cwd: None,
                        markers: None,
                    }
                };

                let probe = if started.elapsed() < budget.mul_f64(0.95)
                    && self.probe.due(pid, start_time_ms, taken_at_ms)
                {
                    let argv_slice = ident.argv.as_deref().unwrap_or(&[]);
                    let agent = agent_kind(&name, &ident.exe, argv_slice);
                    let mut hashes = Vec::new();
                    if let Some(sid) = ident.markers.as_ref().and_then(|m| m.session_id.clone()) {
                        hashes.push(sid);
                    }
                    Some(self.probe.check(
                        &ProbeInput {
                            pid,
                            start_ms: start_time_ms,
                            exe: &ident.exe,
                            exe_deleted_link: false,
                            cwd: ident.cwd.as_deref(),
                            cwd_deleted_link: false,
                            stat_paths: !ident.exe.is_empty() || ident.cwd.is_some(),
                            agent,
                            session_hashes: hashes,
                        },
                        taken_at_ms,
                    ))
                } else {
                    self.probe.cached(pid, start_time_ms).cloned()
                };

                procs.push(WindowsProcRaw {
                    pid,
                    ppid: spi.inherited_from_unique_process_id as u32,
                    uid: ident.uid,
                    start_time_ms,
                    name,
                    exe: ident.exe,
                    threads: spi.number_of_threads,
                    running_threads,
                    working_set: spi.working_set_size as u64,
                    private_working_set: spi.working_set_private_size.max(0) as u64,
                    private_bytes: spi.private_page_count as u64,
                    gpu_bytes: proc_vram.get(&pid).copied(),
                    user_100ns: spi.user_time.max(0) as u64,
                    kernel_100ns: spi.kernel_time.max(0) as u64,
                    read_bytes: spi.read_transfer_count.max(0) as u64,
                    write_bytes: spi.write_transfer_count.max(0) as u64,
                    argv: ident.argv,
                    cwd: ident.cwd,
                    package_family: ident.package_family,
                    markers: ident.markers,
                    probe,
                });
            }
            if spi.next_entry_offset == 0 {
                break;
            }
            off = off.saturating_add(spi.next_entry_offset as usize);
        }

        self.cache.retain(|k, _| seen.contains(k));
        if !truncated {
            self.probe.retain(&probe_seen, taken_at_ms);
        }

        Ok(RawSample {
            source: self.name().into(),
            taken_at_ms,
            read_us: started.elapsed().as_micros() as u64,
            payload: RawPayload::WindowsProcs(WindowsProcsRaw {
                procs,
                ncpu,
                truncated,
            }),
        })
    }
}

// ---------------------------------------------------------------------------------------------------------
// WindowsNetSource
// ---------------------------------------------------------------------------------------------------------

#[repr(C)]
struct MibTcpRowOwnerPid {
    state: u32,
    local_addr: u32,
    local_port: u32,
    remote_addr: u32,
    remote_port: u32,
    owning_pid: u32,
}

#[repr(C)]
struct MibTcp6RowOwnerPid {
    local_addr: [u8; 16],
    local_scope_id: u32,
    local_port: u32,
    remote_addr: [u8; 16],
    remote_scope_id: u32,
    remote_port: u32,
    state: u32,
    owning_pid: u32,
}

#[repr(C)]
struct MibUdpRowOwnerPid {
    local_addr: u32,
    local_port: u32,
    owning_pid: u32,
}

#[repr(C)]
struct MibUdp6RowOwnerPid {
    local_addr: [u8; 16],
    local_scope_id: u32,
    local_port: u32,
    owning_pid: u32,
}

pub struct WindowsNetSource {
    starts: HashMap<u32, u64>,
}

impl WindowsNetSource {
    pub fn new() -> Self {
        WindowsNetSource {
            starts: HashMap::new(),
        }
    }

    fn start_of(&mut self, pid: u32) -> u64 {
        if let Some(&t) = self.starts.get(&pid) {
            return t;
        }
        let t = process_start_time_ms(pid).unwrap_or(0);
        if t > 0 {
            self.starts.insert(pid, t);
        }
        t
    }
}

impl Default for WindowsNetSource {
    fn default() -> Self {
        Self::new()
    }
}

fn net_port(raw_be: u32) -> u16 {
    u16::from_be((raw_be & 0xFFFF) as u16)
}

fn fetch_ip_table(tcp: bool, af: u32, class: u32) -> Result<Vec<u8>, String> {
    let mut size: u32 = 0;
    unsafe {
        if tcp {
            GetExtendedTcpTable(null_mut(), &mut size, 0, af, class, 0);
        } else {
            GetExtendedUdpTable(null_mut(), &mut size, 0, af, class, 0);
        }
    }
    if size == 0 {
        return Ok(Vec::new());
    }
    for _ in 0..4 {
        let cap = (size as usize) + 4096;
        let mut buf = vec![0u8; cap];
        let mut len = cap as u32;
        let rc = unsafe {
            if tcp {
                GetExtendedTcpTable(buf.as_mut_ptr() as *mut c_void, &mut len, 0, af, class, 0)
            } else {
                GetExtendedUdpTable(buf.as_mut_ptr() as *mut c_void, &mut len, 0, af, class, 0)
            }
        };
        if rc == 0 {
            buf.truncate((len as usize).min(buf.len()));
            return Ok(buf);
        }
        if rc as i32 == ERROR_INSUFFICIENT_BUFFER {
            size = len;
            continue;
        }
        return Err(format!("Win32 error {rc}"));
    }
    Err("table buffer kept growing".into())
}

impl Source for WindowsNetSource {
    fn name(&self) -> &'static str {
        names::WINDOWS_NET
    }

    fn read(&mut self, _budget: Duration) -> Result<RawSample, SourceError> {
        let started = Instant::now();
        let taken_at_ms = now_ms();
        if self.starts.len() > 4096 {
            self.starts.clear();
        }
        let mut sockets = Vec::new();
        let mut errors = BTreeMap::new();

        // TCPv4
        match fetch_ip_table(true, AF_INET, TCP_TABLE_OWNER_PID_ALL) {
            Ok(b) if b.len() >= 4 => {
                let n = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let max_n = (b.len() - 4) / size_of::<MibTcpRowOwnerPid>();
                let rows = unsafe {
                    std::slice::from_raw_parts(b.as_ptr().add(4) as *const MibTcpRowOwnerPid, n.min(max_n))
                };
                for r in rows {
                    if r.owning_pid == 0 {
                        continue;
                    }
                    sockets.push(WindowsSocketRaw {
                        pid: r.owning_pid,
                        start_time_ms: self.start_of(r.owning_pid),
                        proto: "tcp".into(),
                        ipv6: false,
                        laddr: Ipv4Addr::from(u32::from_be(r.local_addr)).to_string(),
                        lport: net_port(r.local_port),
                        faddr: Ipv4Addr::from(u32::from_be(r.remote_addr)).to_string(),
                        fport: net_port(r.remote_port),
                        tcp_state: Some(r.state),
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                errors.insert("tcp4".into(), e);
            }
        }

        // TCPv6
        match fetch_ip_table(true, AF_INET6, TCP_TABLE_OWNER_PID_ALL) {
            Ok(b) if b.len() >= 4 => {
                let n = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let max_n = (b.len() - 4) / size_of::<MibTcp6RowOwnerPid>();
                let rows = unsafe {
                    std::slice::from_raw_parts(b.as_ptr().add(4) as *const MibTcp6RowOwnerPid, n.min(max_n))
                };
                for r in rows {
                    if r.owning_pid == 0 {
                        continue;
                    }
                    sockets.push(WindowsSocketRaw {
                        pid: r.owning_pid,
                        start_time_ms: self.start_of(r.owning_pid),
                        proto: "tcp".into(),
                        ipv6: true,
                        laddr: Ipv6Addr::from(r.local_addr).to_string(),
                        lport: net_port(r.local_port),
                        faddr: Ipv6Addr::from(r.remote_addr).to_string(),
                        fport: net_port(r.remote_port),
                        tcp_state: Some(r.state),
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                errors.insert("tcp6".into(), e);
            }
        }

        // UDPv4
        match fetch_ip_table(false, AF_INET, UDP_TABLE_OWNER_PID) {
            Ok(b) if b.len() >= 4 => {
                let n = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let max_n = (b.len() - 4) / size_of::<MibUdpRowOwnerPid>();
                let rows = unsafe {
                    std::slice::from_raw_parts(b.as_ptr().add(4) as *const MibUdpRowOwnerPid, n.min(max_n))
                };
                for r in rows {
                    if r.owning_pid == 0 {
                        continue;
                    }
                    sockets.push(WindowsSocketRaw {
                        pid: r.owning_pid,
                        start_time_ms: self.start_of(r.owning_pid),
                        proto: "udp".into(),
                        ipv6: false,
                        laddr: Ipv4Addr::from(u32::from_be(r.local_addr)).to_string(),
                        lport: net_port(r.local_port),
                        faddr: "0.0.0.0".into(),
                        fport: 0,
                        tcp_state: None,
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                errors.insert("udp4".into(), e);
            }
        }

        // UDPv6
        match fetch_ip_table(false, AF_INET6, UDP_TABLE_OWNER_PID) {
            Ok(b) if b.len() >= 4 => {
                let n = u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let max_n = (b.len() - 4) / size_of::<MibUdp6RowOwnerPid>();
                let rows = unsafe {
                    std::slice::from_raw_parts(b.as_ptr().add(4) as *const MibUdp6RowOwnerPid, n.min(max_n))
                };
                for r in rows {
                    if r.owning_pid == 0 {
                        continue;
                    }
                    sockets.push(WindowsSocketRaw {
                        pid: r.owning_pid,
                        start_time_ms: self.start_of(r.owning_pid),
                        proto: "udp".into(),
                        ipv6: true,
                        laddr: Ipv6Addr::from(r.local_addr).to_string(),
                        lport: net_port(r.local_port),
                        faddr: "::".into(),
                        fport: 0,
                        tcp_state: None,
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                errors.insert("udp6".into(), e);
            }
        }

        Ok(RawSample {
            source: self.name().into(),
            taken_at_ms,
            read_us: started.elapsed().as_micros() as u64,
            payload: RawPayload::WindowsNet(WindowsNetRaw { sockets, errors }),
        })
    }
}
