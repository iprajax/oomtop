//! Container engines over the Docker Engine API on a unix socket (SPEC §11): Docker (Linux), Docker Desktop,
//! OrbStack, Colima, Rancher Desktop and Podman (compat API). An engine is contacted only when one of its
//! processes exists; nothing but local sockets is used.
//!
//! Per engine: `GET /info` (VM memory on macOS = the VM's configured size), `GET /containers/json` (running
//! containers), and per container, within a time budget and rotating across refreshes,
//! `GET /containers/{id}/stats?stream=false&one-shot=true` (working set = usage − inactive file, like
//! `docker stats`) and `GET /containers/{id}/json` (limits, host pid).
//!
//! The listing is `?all=1`: stopped containers are not sandboxes, but their age, exit code and (when the
//! engine reports it) writable-layer size feed [`oomtop_core::cluster::StaleContainer`]. Every container
//! also gets a [`ContainerInfo`] (state, start/finish times, `State.OOMKilled`, restart count, cumulative CPU
//! from the stats call, allowlisted labels) for the per-limit forecast and the cluster tree (SPEC §8.3, §11).

use crate::env::HostEnv;
use crate::http::unix_get;
use crate::AdapterError;
use oomtop_core::cluster::{keep_label, parse_rfc3339_ms, ContainerInfo};
use oomtop_core::{GroupKind, Measured, ProcId, Sandbox, SandboxKind, SandboxLimits, Snapshot};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// An engine socket worth probing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSocket {
    /// docker | docker-desktop | orbstack | colima | rancher-desktop | podman
    pub runtime: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EngineInfo {
    pub mem_total: Option<u64>,
    pub ncpu: Option<f64>,
    pub operating_system: Option<String>,
    pub name: Option<String>,
    pub server_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerSummary {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub labels: BTreeMap<String, String>,
    /// `Created` (Unix seconds).
    pub created_s: Option<u64>,
    /// `Status` ("Up 3 hours", "Exited (137) 2 days ago").
    pub status: String,
    /// `SizeRw` / `SizeRootFs` (only in `size=1` listings).
    pub size_rw: Option<u64>,
    pub size_root_fs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerStats {
    pub usage: Option<u64>,
    /// `usage − inactive_file` (cgroup v2) / `usage − total_inactive_file|cache` (v1).
    pub working_set: Option<u64>,
    pub limit: Option<u64>,
    /// `cpu_stats.cpu_usage.total_usage` (ns, cumulative).
    pub cpu_total_ns: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContainerInspect {
    /// Host pid of the container's init (meaningful only for native engines).
    pub pid: Option<u32>,
    /// `HostConfig.Memory` (> 0 only).
    pub mem_limit: Option<u64>,
    pub cpus: Option<f64>,
    /// `State.OOMKilled`, `State.StartedAt` / `FinishedAt` (ms), `State.ExitCode`, `RestartCount`.
    pub oom_killed: Option<bool>,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub exit_code: Option<i64>,
    pub restart_count: Option<u32>,
}

fn s(v: &serde_json::Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(str::to_string)
}

pub fn parse_info(v: &serde_json::Value) -> EngineInfo {
    EngineInfo {
        mem_total: v.get("MemTotal").and_then(|x| x.as_u64()).filter(|&m| m > 0),
        ncpu: v.get("NCPU").and_then(|x| x.as_f64()),
        operating_system: s(v, "OperatingSystem"),
        name: s(v, "Name"),
        server_version: s(v, "ServerVersion"),
    }
}

/// Container ids are interpolated into request paths, so only plain ids (hex for Docker / Podman) are used.
pub fn valid_container_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn parse_containers(v: &serde_json::Value) -> Vec<ContainerSummary> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| {
                    let id = s(c, "Id").filter(|id| valid_container_id(id))?;
                    let name = c
                        .get("Names")
                        .and_then(|n| n.as_array())
                        .and_then(|n| n.first())
                        .and_then(|n| n.as_str())
                        .map(|n| n.trim_start_matches('/').to_string())
                        .unwrap_or_else(|| id.chars().take(12).collect());
                    let labels = c
                        .get("Labels")
                        .and_then(|l| l.as_object())
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let labels: BTreeMap<String, String> = labels;
                    Some(ContainerSummary {
                        id,
                        name,
                        image: s(c, "Image").unwrap_or_default(),
                        state: s(c, "State").unwrap_or_default(),
                        labels,
                        created_s: c.get("Created").and_then(|x| x.as_u64()).filter(|t| *t > 0),
                        status: s(c, "Status").unwrap_or_default(),
                        size_rw: c.get("SizeRw").and_then(|x| x.as_u64()),
                        size_root_fs: c.get("SizeRootFs").and_then(|x| x.as_u64()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_stats(v: &serde_json::Value) -> ContainerStats {
    let ms = v.get("memory_stats");
    let usage = ms.and_then(|m| m.get("usage")).and_then(|x| x.as_u64());
    let st = ms.and_then(|m| m.get("stats"));
    let inactive = st.and_then(|st| {
        // cgroup v1 reports both `inactive_file` (this cgroup only) and `total_inactive_file` (with its
        // children); `docker stats` uses the hierarchical one. v2 has `inactive_file` only.
        ["total_inactive_file", "inactive_file", "cache"]
            .iter()
            .find_map(|k| st.get(*k).and_then(|x| x.as_u64()))
    });
    ContainerStats {
        usage,
        working_set: usage.map(|u| u.saturating_sub(inactive.unwrap_or(0))),
        limit: ms.and_then(|m| m.get("limit")).and_then(|x| x.as_u64()),
        cpu_total_ns: v
            .get("cpu_stats")
            .and_then(|c| c.get("cpu_usage"))
            .and_then(|c| c.get("total_usage"))
            .and_then(|x| x.as_u64()),
    }
}

pub fn parse_inspect(v: &serde_json::Value) -> ContainerInspect {
    let hc = v.get("HostConfig");
    let nano = hc
        .and_then(|h| h.get("NanoCpus"))
        .and_then(|x| x.as_u64())
        .filter(|&n| n > 0);
    let quota = hc
        .and_then(|h| h.get("CpuQuota"))
        .and_then(|x| x.as_i64())
        .filter(|&q| q > 0);
    let period = hc
        .and_then(|h| h.get("CpuPeriod"))
        .and_then(|x| x.as_i64())
        .filter(|&p| p > 0);
    ContainerInspect {
        pid: v
            .get("State")
            .and_then(|st| st.get("Pid"))
            .and_then(|x| x.as_u64())
            .filter(|&p| p > 0)
            .map(|p| p as u32),
        mem_limit: hc
            .and_then(|h| h.get("Memory"))
            .and_then(|x| x.as_u64())
            .filter(|&m| m > 0),
        cpus: nano
            .map(|n| n as f64 / 1e9)
            .or_else(|| quota.zip(period).map(|(q, p)| q as f64 / p as f64)),
        oom_killed: v
            .get("State")
            .and_then(|st| st.get("OOMKilled"))
            .and_then(|x| x.as_bool()),
        started_ms: v
            .get("State")
            .and_then(|st| st.get("StartedAt"))
            .and_then(|x| x.as_str())
            .and_then(parse_rfc3339_ms),
        finished_ms: v
            .get("State")
            .and_then(|st| st.get("FinishedAt"))
            .and_then(|x| x.as_str())
            .and_then(parse_rfc3339_ms),
        exit_code: v
            .get("State")
            .and_then(|st| st.get("ExitCode"))
            .and_then(|x| x.as_i64()),
        restart_count: v
            .get("RestartCount")
            .and_then(|x| x.as_u64())
            .map(|n| n.min(u32::MAX as u64) as u32),
    }
}

/// Exit code from a status text ("Exited (137) 2 days ago" → 137).
pub fn exit_code_from_status(status: &str) -> Option<i64> {
    let rest = status.strip_prefix("Exited (")?;
    rest.split(')').next()?.trim().parse().ok()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The engine-independent record of one container.
pub fn container_info(runtime: &str, vm_hosted: bool, c: &ContainerSummary) -> ContainerInfo {
    ContainerInfo {
        sandbox_id: format!("{runtime}:{}", c.id.chars().take(12).collect::<String>()),
        id: c.id.clone(),
        engine: runtime.to_string(),
        vm_hosted,
        name: c.name.clone(),
        image: c.image.clone(),
        state: c.state.clone(),
        status_text: c.status.clone(),
        created_ms: c.created_s.map(|t| t * 1000),
        exit_code: exit_code_from_status(&c.status),
        size_rw: c.size_rw,
        size_root_fs: c.size_root_fs,
        labels: c
            .labels
            .iter()
            .filter(|(k, _)| keep_label(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        ..Default::default()
    }
}

fn exe_contains(s: &Snapshot, needle: &str) -> bool {
    s.processes.iter().any(|p| p.exe.contains(needle))
}

fn strip_exe(x: &str) -> &str {
    if x.len() > 4 && x[x.len() - 4..].eq_ignore_ascii_case(".exe") {
        &x[..x.len() - 4]
    } else {
        x
    }
}

fn name_is(s: &Snapshot, names: &[&str]) -> bool {
    s.processes.iter().any(|p| {
        let base = p.exe.rsplit(['/', '\\']).next().unwrap_or(&p.exe);
        names.contains(&p.name.as_str())
            || names.contains(&strip_exe(&p.name))
            || names.contains(&base)
            || names.contains(&strip_exe(base))
    })
}

fn sockets_in(dir: &Path, depth: usize, file: &str, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten().take(64) {
            let p = e.path();
            if depth > 0 && p.is_dir() {
                sockets_in(&p, depth - 1, file, out);
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == file || (file.starts_with('*') && n.ends_with(&file[1..])))
            {
                out.push(p);
            }
        }
    }
}

#[cfg(unix)]
fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(p)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

#[cfg(windows)]
fn is_socket(p: &Path) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn WaitNamedPipeW(named_pipe_name: *const u16, time_out: u32) -> i32;
    }
    let s = p.to_string_lossy();
    if !s.starts_with(r"\\.\pipe\") {
        return false;
    }
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { WaitNamedPipeW(wide.as_ptr(), 1) != 0 }
}

#[cfg(not(any(unix, windows)))]
fn is_socket(_p: &Path) -> bool {
    false
}

/// Engine sockets for the runtimes whose processes are present (existing sockets only, de-duplicated by
/// canonical path; the most specific runtime wins, e.g. OrbStack's `/var/run/docker.sock` symlink).
pub fn engine_sockets(s: &Snapshot, env: &HostEnv) -> Vec<EngineSocket> {
    let mut cands: Vec<(&'static str, PathBuf)> = Vec::new();
    let home = |r: &str| env.home_join(r);
    if exe_contains(s, "/OrbStack.app/") || name_is(s, &["OrbStack", "OrbStack Helper"]) {
        cands.extend(home(".orbstack/run/docker.sock").map(|p| ("orbstack", p)));
    }
    if exe_contains(s, "/Docker.app/")
        || exe_contains(s, "\\Docker\\Docker\\")
        || s.processes
            .iter()
            .any(|p| p.name.starts_with("com.docker.") || p.name.eq_ignore_ascii_case("Docker Desktop.exe"))
    {
        cands.extend(home(".docker/run/docker.sock").map(|p| ("docker-desktop", p)));
        cands.push(("docker-desktop", PathBuf::from("/var/run/docker.sock")));
        #[cfg(windows)]
        cands.push(("docker-desktop", PathBuf::from(r"\\.\pipe\docker_engine")));
    }
    if exe_contains(s, "/Rancher Desktop.app/") {
        cands.extend(home(".rd/docker.sock").map(|p| ("rancher-desktop", p)));
    }
    let colima = name_is(s, &["colima"])
        || s.processes
            .iter()
            .any(|p| p.name == "limactl" && p.cmdline.last().is_some_and(|a| a.starts_with("colima")));
    if colima {
        if let Some(c) = home(".colima") {
            let mut v = Vec::new();
            sockets_in(&c, 1, "docker.sock", &mut v);
            cands.extend(v.into_iter().map(|p| ("colima", p)));
        }
    }
    if name_is(
        s,
        &[
            "podman",
            "conmon",
            "gvproxy",
            "vfkit",
            "krunkit",
            "podman-mac-helper",
        ],
    ) {
        if let Some(x) = &env.xdg_runtime_dir {
            cands.push(("podman", x.join("podman/podman.sock")));
        }
        if let Some(uid) = env.uid {
            cands.push((
                "podman",
                PathBuf::from(format!("/run/user/{uid}/podman/podman.sock")),
            ));
        }
        cands.push(("podman", PathBuf::from("/run/podman/podman.sock")));
        if let Some(m) = home(".local/share/containers/podman/machine") {
            let mut v = Vec::new();
            sockets_in(&m, 1, "podman.sock", &mut v);
            cands.extend(v.into_iter().map(|p| ("podman", p)));
        }
        if let Some(t) = &env.tmpdir {
            let mut v = Vec::new();
            sockets_in(&t.join("podman"), 0, "*-api.sock", &mut v);
            cands.extend(v.into_iter().map(|p| ("podman", p)));
        }
        #[cfg(windows)]
        cands.push(("podman", PathBuf::from(r"\\.\pipe\podman-machine-default")));
    }
    if name_is(s, &["dockerd", "rootlesskit", "containerd"])
        || (env.docker_host.is_some() && name_is(s, &["dockerd", "com.docker.backend"]))
    {
        cands.extend(env.docker_host.clone().map(|p| ("docker", p)));
        if let Some(x) = &env.xdg_runtime_dir {
            cands.push(("docker", x.join("docker.sock")));
        }
        cands.push(("docker", PathBuf::from("/var/run/docker.sock")));
        cands.push(("docker", PathBuf::from("/run/docker.sock")));
        #[cfg(windows)]
        cands.push(("docker", PathBuf::from(r"\\.\pipe\docker_engine")));
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for (runtime, p) in cands {
        if !is_socket(&p) {
            continue;
        }
        let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.contains(&canon) {
            continue;
        }
        seen.push(canon);
        out.push(EngineSocket { runtime, path: p });
    }
    out
}

/// Result of probing one engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EngineProbe {
    pub runtime: String,
    pub socket: String,
    pub info: EngineInfo,
    /// Engine runs containers directly on this host (Linux dockerd/podman), not inside a VM.
    pub native: bool,
    pub containers: Vec<Sandbox>,
    /// Containers whose stats were skipped for the time budget (read on a later refresh).
    pub stats_skipped: usize,
    /// Sandbox ids of those containers.
    pub skipped_ids: Vec<String>,
    /// Containers whose stats were requested in this probe.
    pub stats_done: usize,
    /// Skipped containers that show the value of an earlier refresh ([`carry_over`]).
    pub stats_carried: usize,
    /// Why `/info` failed, when it did (VM size / CPU annotations are then missing).
    pub info_error: Option<String>,
    /// Every listed container, running or not ([`ContainerInfo`]), sorted by name.
    pub infos: Vec<ContainerInfo>,
}

fn get_json(sock: &Path, path: &str, timeout: Duration) -> Result<serde_json::Value, AdapterError> {
    unix_get(sock, path, timeout)?.json()
}

/// Probes one engine within `budget` (per-call timeout `timeout`). `rotation` offsets which containers get
/// stats first so every container is refreshed over successive calls.
pub fn probe_engine(
    ep: &EngineSocket,
    s: &Snapshot,
    env: &HostEnv,
    timeout: Duration,
    budget: Duration,
    max_stats: usize,
    rotation: usize,
) -> Result<EngineProbe, AdapterError> {
    let end = Instant::now() + budget;
    let left = || end.saturating_duration_since(Instant::now()).min(timeout);
    let info = get_json(&ep.path, "/info", left()).map(|v| parse_info(&v));
    // A failed /info only loses VM size / CPU annotations, so the probe goes on — but the reason is kept
    // (it used to be dropped by `.ok()`, which made a once-in-hundreds test failure undiagnosable).
    let (info, info_error) = match info {
        Ok(i) => (Some(i), None),
        Err(e) => (None, Some(e.to_string())),
    };
    let list = get_json(
        &ep.path,
        "/containers/json?all=1",
        left().max(Duration::from_millis(1)),
    )?;
    let info = info.unwrap_or_default();
    let desktop = info
        .operating_system
        .as_deref()
        .is_some_and(|o| o.contains("Docker Desktop"));
    let runtime: &str = if desktop && ep.runtime == "docker" {
        "docker-desktop"
    } else {
        ep.runtime
    };
    let native = !env.is_macos && !desktop;
    let all = parse_containers(&list);
    let infos_all: Vec<ContainerInfo> = all.iter().map(|c| container_info(runtime, !native, c)).collect();
    // Only running containers are sandboxes (and get stats); the rest are listed for staleness only.
    let containers: Vec<ContainerSummary> = all.into_iter().filter(|c| c.state == "running").collect();
    let n = containers.len();
    let mut out = EngineProbe {
        runtime: runtime.to_string(),
        socket: ep.path.display().to_string(),
        info,
        native,
        info_error,
        infos: infos_all,
        ..Default::default()
    };
    let app_group = |label: &str| {
        s.groups
            .iter()
            .find(|g| g.kind == GroupKind::App && g.label == label)
            .map(|g| g.id.clone())
    };
    let vm_owner = match runtime {
        "docker-desktop" => app_group("Docker"),
        "orbstack" => app_group("OrbStack"),
        "rancher-desktop" => app_group("Rancher Desktop"),
        _ => None,
    };
    let mut done = 0usize;
    for k in 0..n {
        let c = &containers[(k + rotation) % n.max(1)];
        let mut sb = Sandbox {
            id: format!("{runtime}:{}", c.id.chars().take(12).collect::<String>()),
            kind: SandboxKind::Container,
            runtime: runtime.to_string(),
            label: c.name.clone(),
            host_pids: Vec::new(),
            configured_mem: Measured::unavailable(runtime, "limits not read yet"),
            guest_mem: Measured::unavailable(runtime, "stats not read yet"),
            limits: SandboxLimits::default(),
            started_by_group: vm_owner.clone(),
            footprint_lower_bound: false,
        };
        if done < max_stats && Instant::now() < end {
            done += 1;
            let id = &c.id;
            // Say why there is no value: "not read yet" is only true for containers that were skipped.
            let stats = get_json(
                &ep.path,
                &format!("/containers/{id}/stats?stream=false&one-shot=true"),
                left(),
            );
            let info = out.infos.iter_mut().find(|i| &i.id == id);
            if let (Ok(v), Some(info)) = (&stats, info) {
                let st = parse_stats(v);
                info.cpu_total_ns = st.cpu_total_ns;
                info.stats_at_ms = Some(now_ms());
            }
            sb.guest_mem = match stats {
                Ok(v) => match parse_stats(&v).working_set {
                    Some(ws) => Measured::exact(ws, format!("{runtime} stats (usage − inactive file)")),
                    None => Measured::unavailable(
                        runtime,
                        "engine reports no memory stats for this container (memory cgroup controller not available?)",
                    ),
                },
                Err(e) => Measured::unavailable(runtime, format!("stats request failed: {e}")),
            };
            let inspect = get_json(&ep.path, &format!("/containers/{id}/json"), left());
            if let Err(e) = &inspect {
                sb.configured_mem = Measured::unavailable(runtime, format!("inspect request failed: {e}"));
            }
            if let Ok(v) = inspect {
                let ins = parse_inspect(&v);
                if let Some(info) = out.infos.iter_mut().find(|i| &i.id == id) {
                    info.oom_killed = ins.oom_killed;
                    info.started_ms = ins.started_ms;
                    info.finished_ms = ins.finished_ms;
                    info.restart_count = ins.restart_count;
                    info.exit_code = ins
                        .exit_code
                        .filter(|_| info.state != "running")
                        .or(info.exit_code);
                }
                sb.limits = SandboxLimits {
                    mem_max: ins.mem_limit,
                    cpus: ins.cpus,
                };
                sb.configured_mem = match ins.mem_limit {
                    Some(m) => Measured::exact(m, format!("{runtime} HostConfig.Memory")),
                    None => Measured::unavailable(runtime, "no memory limit"),
                };
                if native {
                    if let Some(pid) = ins.pid {
                        if let Some(p) = s.process_by_pid(pid) {
                            sb.host_pids.push(p.id);
                        }
                    }
                }
            }
        } else {
            out.stats_skipped += 1;
            out.skipped_ids.push(sb.id.clone());
            sb.guest_mem = Measured::unavailable(runtime, "stats budget exceeded; read on next refresh");
            sb.configured_mem = Measured::unavailable(runtime, "stats budget exceeded; read on next refresh");
        }
        if native {
            // Every host process in the container's cgroup.
            for p in &s.processes {
                if p.cgroup.as_deref().is_some_and(|cg| cg.contains(&c.id)) && !sb.host_pids.contains(&p.id) {
                    sb.host_pids.push(p.id);
                }
            }
            sb.started_by_group = sb.host_pids.first().and_then(|id| s.group_of(*id)).and_then(|g| {
                if g.kind == GroupKind::Sandbox {
                    g.owner_group.clone()
                } else {
                    Some(g.id.clone())
                }
            });
        }
        out.containers.push(sb);
    }
    out.stats_done = done;
    out.containers.sort_by(|a, b| a.label.cmp(&b.label));
    out.infos
        .sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(out)
}

/// Fills the containers `new` skipped for its budget with what `old` (the previous refresh of the same
/// engine) knew: memory as an *estimate* that says it is an earlier reading, limits and host pids as they
/// were. Without this, containers beyond the budget lose their numbers every other refresh and the VM's
/// container sum jumps with whichever subset was read.
pub fn carry_over(new: &mut EngineProbe, old: &EngineProbe) {
    let runtime = new.runtime.clone();
    for c in &mut new.containers {
        if !new.skipped_ids.contains(&c.id) {
            continue;
        }
        let Some(prev) = old.containers.iter().find(|p| p.id == c.id) else {
            continue;
        };
        if let Some(v) = prev.guest_mem.value {
            c.guest_mem = Measured::estimate(
                v,
                format!("{runtime} stats from an earlier refresh (not re-read this round)"),
            );
            new.stats_carried += 1;
        }
        if prev.configured_mem.is_available() {
            c.configured_mem = prev.configured_mem.clone();
        }
        if c.limits == SandboxLimits::default() {
            c.limits = prev.limits.clone();
        }
        for id in &prev.host_pids {
            if !c.host_pids.contains(id) {
                c.host_pids.push(*id);
            }
        }
        // Inspect-derived facts of the skipped container. Its CPU counter and read time stay unset: a
        // carried-over value is not a new reading (the CPU and limit trends must not count it twice).
        let sid = c.id.clone();
        if let (Some(i), Some(p)) = (
            new.infos.iter_mut().find(|i| i.sandbox_id == sid),
            old.infos.iter().find(|i| i.sandbox_id == sid),
        ) {
            i.oom_killed = i.oom_killed.or(p.oom_killed);
            i.started_ms = i.started_ms.or(p.started_ms);
            i.restart_count = i.restart_count.or(p.restart_count);
        }
    }
}

/// Σ container memory of an engine, labelled with what it covers: containers without a value make it a lower
/// bound, values carried over from an earlier refresh are named.
pub fn container_sum(eng: &EngineProbe) -> Option<Measured<u64>> {
    let vals: Vec<u64> = eng.containers.iter().filter_map(|c| c.guest_mem.value).collect();
    if vals.is_empty() {
        return None;
    }
    let n = eng.containers.len();
    let missing = n - vals.len();
    let source = match (missing, eng.stats_carried) {
        (0, 0) => "Σ container memory (engine stats)".to_string(),
        (0, c) => format!("Σ container memory (engine stats; {c} of {n} from an earlier refresh)"),
        (m, 0) => format!("Σ container memory (engine stats; lower bound, {m} of {n} containers not read)"),
        (m, c) => format!(
            "Σ container memory (engine stats; lower bound, {m} of {n} containers not read, {c} from an earlier refresh)"
        ),
    };
    Some(Measured::estimate(vals.iter().sum(), source))
}

/// Merges engine results into the process-level sandboxes: containers replace the shim entries whose
/// child they are (native engines), and the engine's VM entry (macOS runtimes) gets its configured memory.
pub fn merge_engine(sandboxes: &mut Vec<Sandbox>, eng: &EngineProbe, s: &Snapshot) {
    if eng.native {
        let mut drop = Vec::new();
        for c in &eng.containers {
            for id in c.host_pids.clone() {
                let Some(ppid) = s.process(id).and_then(|p| p.ppid) else {
                    continue;
                };
                if let Some(k) = sandboxes.iter().position(|sb| {
                    sb.kind == SandboxKind::Container && sb.host_pids.iter().any(|h| h.pid == ppid)
                }) {
                    drop.push(k);
                }
            }
        }
        drop.sort_unstable();
        drop.dedup();
        let mut shim_pids: Vec<(usize, Vec<ProcId>)> = Vec::new();
        for (ci, c) in eng.containers.iter().enumerate() {
            let parents: Vec<ProcId> = c
                .host_pids
                .iter()
                .filter_map(|id| s.process(*id).and_then(|p| p.ppid))
                .filter_map(|pp| s.process_by_pid(pp).map(|p| p.id))
                .filter(|pid| drop.iter().any(|&k| sandboxes[k].host_pids.contains(pid)))
                .collect();
            shim_pids.push((ci, parents));
        }
        for k in drop.into_iter().rev() {
            sandboxes.remove(k);
        }
        for (ci, extra) in shim_pids {
            let mut c = eng.containers[ci].clone();
            for e in extra {
                if !c.host_pids.contains(&e) {
                    c.host_pids.insert(0, e);
                }
            }
            sandboxes.push(c);
        }
        return;
    }
    // VM-hosted engine: annotate the VM sandbox, then list containers (host cost is the VM's).
    let working = container_sum(eng);
    let vm = sandboxes.iter_mut().find(|sb| {
        sb.kind == SandboxKind::Vm
            && match eng.runtime.as_str() {
                "docker-desktop" => {
                    sb.started_by_group.as_deref().is_some_and(|g| g == "app:docker")
                        || sb.label.starts_with("Docker")
                }
                "orbstack" => sb.runtime == "orbstack" || sb.label.starts_with("OrbStack"),
                "rancher-desktop" => sb.label.starts_with("Rancher Desktop"),
                "colima" => sb.runtime == "colima" || (sb.runtime == "lima" && sb.label.contains("colima")),
                "podman" => matches!(sb.runtime.as_str(), "vfkit" | "krunkit"),
                _ => false,
            }
    });
    let mem = eng.info.mem_total;
    match vm {
        Some(v) => {
            if let (Some(m), false) = (mem, v.configured_mem.is_available()) {
                v.configured_mem = Measured::exact(m, format!("{} /info MemTotal", eng.runtime));
                v.limits.mem_max = Some(m);
            }
            v.limits.cpus = v.limits.cpus.or(eng.info.ncpu);
            if let Some(sum) = working {
                v.guest_mem = sum;
            }
        }
        None => sandboxes.push(Sandbox {
            id: format!("{}:vm", eng.runtime),
            kind: SandboxKind::Vm,
            runtime: eng.runtime.clone(),
            label: format!("{} VM", title(&eng.runtime)),
            host_pids: Vec::new(),
            configured_mem: mem
                .map(|m| Measured::exact(m, format!("{} /info MemTotal", eng.runtime)))
                .unwrap_or_else(|| Measured::unavailable(eng.runtime.clone(), "not reported")),
            guest_mem: match working {
                Some(sum) => sum,
                None if eng.containers.is_empty() => {
                    Measured::unavailable(eng.runtime.clone(), "no running containers")
                }
                None => Measured::unavailable(eng.runtime.clone(), "container stats not read yet"),
            },
            limits: SandboxLimits {
                mem_max: mem,
                cpus: eng.info.ncpu,
            },
            started_by_group: eng.containers.first().and_then(|c| c.started_by_group.clone()),
            footprint_lower_bound: false,
        }),
    }
    sandboxes.extend(eng.containers.iter().cloned());
}

fn title(runtime: &str) -> &'static str {
    match runtime {
        "docker-desktop" => "Docker Desktop",
        "orbstack" => "OrbStack",
        "colima" => "Colima",
        "rancher-desktop" => "Rancher Desktop",
        "podman" => "Podman machine",
        _ => "Docker",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use oomtop_core::{Group, Member, Process};

    const CONTAINERS: &str = r#"[
      {"Id":"aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222","Names":["/web"],"Image":"nginx:1.27","State":"running","Labels":{"com.docker.compose.project":"shop"}},
      {"Id":"bbbb1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222","Names":["/db"],"Image":"postgres:17","State":"running","Labels":{}}
    ]"#;
    const STATS_V2: &str = r#"{"memory_stats":{"usage":209715200,"limit":8589934592,"stats":{"inactive_file":52428800,"anon":150000000}}}"#;
    const STATS_V1: &str =
        r#"{"memory_stats":{"usage":100,"limit":1000,"stats":{"total_inactive_file":30}}}"#;
    const INSPECT: &str = r#"{"State":{"Pid":4321,"Status":"running"},"HostConfig":{"Memory":536870912,"NanoCpus":1500000000}}"#;
    const INSPECT_NOLIMIT: &str =
        r#"{"State":{"Pid":0},"HostConfig":{"Memory":0,"CpuQuota":50000,"CpuPeriod":100000}}"#;
    const INFO: &str = r#"{"MemTotal":8217473024,"NCPU":6,"OperatingSystem":"Docker Desktop","Name":"docker-desktop","ServerVersion":"28.3.2"}"#;

    fn v(t: &str) -> serde_json::Value {
        serde_json::from_str(t).unwrap()
    }

    #[test]
    fn parsers() {
        let cs = parse_containers(&v(CONTAINERS));
        assert_eq!(cs.len(), 2);
        // Ids that would change the request path are dropped.
        let bad = parse_containers(&v(
            r#"[{"Id":"../../info?x="},{"Id":"a b"},{"Id":""},{"Id":"abc/../x"},{"Id":"ok123"}]"#,
        ));
        assert_eq!(
            bad.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["ok123"]
        );
        assert_eq!(cs[0].name, "web");
        assert_eq!(cs[0].labels["com.docker.compose.project"], "shop");
        let st = parse_stats(&v(STATS_V2));
        assert_eq!(st.working_set, Some(209715200 - 52428800));
        assert_eq!(parse_stats(&v(STATS_V1)).working_set, Some(70));
        assert_eq!(parse_stats(&v("{}")), ContainerStats::default());
        let i = parse_inspect(&v(INSPECT));
        assert_eq!(
            (i.pid, i.mem_limit, i.cpus),
            (Some(4321), Some(536870912), Some(1.5))
        );
        let i = parse_inspect(&v(INSPECT_NOLIMIT));
        assert_eq!((i.pid, i.mem_limit, i.cpus), (None, None, Some(0.5)));
        let info = parse_info(&v(INFO));
        assert_eq!(info.mem_total, Some(8217473024));
        assert_eq!(info.ncpu, Some(6.0));
    }

    /// Serves the Docker API paths used by `probe_engine` on a unix socket.
    #[cfg(unix)]
    fn mock_engine(sock: &Path, info: &'static str, requests: usize) -> std::thread::JoinHandle<Vec<String>> {
        let server = tiny_http::Server::http_unix(sock).unwrap();
        std::thread::spawn(move || {
            let mut urls = Vec::new();
            for _ in 0..requests {
                let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(5)) else {
                    break;
                };
                let url = req.url().to_string();
                let body = if url == "/info" {
                    info
                } else if url.starts_with("/containers/json") {
                    CONTAINERS
                } else if url.contains("/stats") {
                    STATS_V2
                } else {
                    INSPECT
                };
                urls.push(url);
                req.respond(tiny_http::Response::from_string(body)).unwrap();
            }
            urls
        })
    }

    #[cfg(unix)]
    #[test]
    fn desktop_engine_annotates_app_vm() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("docker.sock");
        let h = mock_engine(&sock, INFO, 6);
        let vm_id = ProcId::new(900, 1);
        let mut s = Snapshot::default();
        s.processes.push(Process {
            id: vm_id,
            name: "com.apple.Virtualization.Virtua".into(),
            exe: "/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine".into(),
            ..Default::default()
        });
        s.groups.push(Group {
            id: "app:docker".into(),
            kind: GroupKind::App,
            label: "Docker".into(),
            members: vec![Member {
                id: vm_id,
                ..Default::default()
            }],
            ..Default::default()
        });
        let env = HostEnv {
            is_macos: true,
            ..Default::default()
        };
        let ep = EngineSocket {
            runtime: "docker-desktop",
            path: sock.clone(),
        };
        // Generous bounds: this test checks the annotations, not timeouts (a stalled scheduler on a
        // loaded CI box must not turn into a missing /info).
        let eng = probe_engine(
            &ep,
            &s,
            &env,
            Duration::from_secs(20),
            Duration::from_secs(60),
            8,
            0,
        )
        .unwrap();
        let urls = h.join().unwrap();
        assert_eq!(urls[0], "/info");
        assert_eq!(eng.info_error, None, "/info failed");
        assert!(
            urls.iter()
                .any(|u| u.contains("stats?stream=false&one-shot=true")),
            "{urls:?}"
        );
        assert!(!eng.native);
        assert_eq!(eng.containers.len(), 2);
        let web = eng.containers.iter().find(|c| c.label == "web").unwrap();
        assert_eq!(web.guest_mem.value, Some(209715200 - 52428800));
        assert_eq!(web.configured_mem.value, Some(536870912));
        assert_eq!(web.limits.cpus, Some(1.5));
        assert!(web.host_pids.is_empty(), "containers run inside the VM on macOS");
        assert_eq!(web.started_by_group.as_deref(), Some("app:docker"));

        let mut sandboxes = crate::sandboxes::detect_sandboxes(&s);
        assert_eq!(sandboxes[0].label, "Docker VM");
        merge_engine(&mut sandboxes, &eng, &s);
        let vm = &sandboxes[0];
        assert_eq!(vm.configured_mem.value, Some(8217473024));
        assert_eq!(vm.limits.cpus, Some(6.0));
        assert_eq!(vm.guest_mem.value, Some(2 * (209715200 - 52428800)));
        assert_eq!(sandboxes.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn native_engine_replaces_shims_and_budget_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("docker.sock");
        // max_stats = 1: one container gets stats+inspect, the other is skipped.
        let h = mock_engine(
            &sock,
            r#"{"MemTotal":33000000000,"NCPU":16,"OperatingSystem":"Ubuntu 24.04"}"#,
            4,
        );
        let shim = ProcId::new(4000, 1);
        let init = ProcId::new(4321, 2);
        let mut s = Snapshot::default();
        s.processes.push(Process {
            id: shim,
            ppid: Some(1),
            name: "containerd-shim-runc-v2".into(),
            exe: "/usr/bin/containerd-shim-runc-v2".into(),
            cmdline: vec![
                "containerd-shim-runc-v2".into(),
                "-id".into(),
                "aaaa1111bbbb".into(),
            ],
            ..Default::default()
        });
        s.processes.push(Process {
            id: init,
            ppid: Some(4000),
            name: "nginx".into(),
            exe: "/usr/sbin/nginx".into(),
            cgroup: Some(
                "/system.slice/docker-aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222.scope"
                    .into(),
            ),
            ..Default::default()
        });
        let env = HostEnv::default();
        let ep = EngineSocket {
            runtime: "docker",
            path: sock.clone(),
        };
        let eng = probe_engine(
            &ep,
            &s,
            &env,
            Duration::from_secs(2),
            Duration::from_secs(5),
            1,
            0,
        )
        .unwrap();
        h.join().unwrap();
        assert!(eng.native);
        assert_eq!(eng.stats_skipped, 1);
        let web = eng.containers.iter().find(|c| c.label == "web").unwrap();
        assert_eq!(web.host_pids, vec![init]);
        let db = eng.containers.iter().find(|c| c.label == "db").unwrap();
        assert!(db.guest_mem.value.is_none());
        assert!(db
            .guest_mem
            .unavailable_reason()
            .unwrap()
            .contains("next refresh"));
        let mut sandboxes = crate::sandboxes::detect_sandboxes(&s);
        assert_eq!(sandboxes.len(), 1, "the shim");
        merge_engine(&mut sandboxes, &eng, &s);
        let web = sandboxes.iter().find(|c| c.label == "web").unwrap();
        assert_eq!(web.host_pids, vec![shim, init], "shim folded into its container");
        assert!(
            sandboxes.iter().all(|c| !c.label.starts_with("container ")),
            "{sandboxes:#?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sockets_only_when_runtime_process_exists() {
        use std::os::unix::net::UnixListener;
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".orbstack/run")).unwrap();
        let sock = home.path().join(".orbstack/run/docker.sock");
        let _l = UnixListener::bind(&sock).unwrap();
        let env = HostEnv {
            home: Some(home.path().to_path_buf()),
            ..Default::default()
        };
        let mut s = Snapshot::default();
        assert!(
            engine_sockets(&s, &env).is_empty(),
            "no OrbStack process → no probe"
        );
        s.processes.push(Process {
            id: ProcId::new(5, 1),
            name: "OrbStack Helper".into(),
            exe: "/Applications/OrbStack.app/Contents/Frameworks/OrbStack Helper.app/Contents/MacOS/OrbStack Helper".into(),
            ..Default::default()
        });
        let eps = engine_sockets(&s, &env);
        assert_eq!(
            eps,
            vec![EngineSocket {
                runtime: "orbstack",
                path: sock
            }]
        );
    }

    /// cgroup v1 reports both keys; the hierarchical one is what `docker stats` subtracts.
    #[test]
    fn v1_prefers_total_inactive_file() {
        let st = parse_stats(&v(
            r#"{"memory_stats":{"usage":1000,"stats":{"inactive_file":10,"total_inactive_file":300,"cache":900}}}"#,
        ));
        assert_eq!(st.working_set, Some(700));
        let st = parse_stats(&v(r#"{"memory_stats":{"usage":1000,"stats":{"cache":400}}}"#));
        assert_eq!(st.working_set, Some(600), "oldest engines: cache");
    }

    fn container(id: &str, mem: Measured<u64>) -> Sandbox {
        Sandbox {
            id: id.into(),
            kind: SandboxKind::Container,
            runtime: "orbstack".into(),
            label: id.into(),
            guest_mem: mem,
            configured_mem: Measured::unavailable("orbstack", "stats budget exceeded; read on next refresh"),
            ..Default::default()
        }
    }

    /// Containers skipped for the budget keep the previous refresh's numbers (as estimates that say so),
    /// and the VM's sum says what it covers instead of silently shrinking.
    #[test]
    fn skipped_containers_keep_last_stats_and_the_sum_is_labelled() {
        let skipped = || Measured::unavailable("orbstack", "stats budget exceeded; read on next refresh");
        let mut old = EngineProbe {
            runtime: "orbstack".into(),
            containers: vec![
                container(
                    "orbstack:a",
                    Measured::exact(100, "orbstack stats (usage − inactive file)"),
                ),
                container(
                    "orbstack:b",
                    Measured::exact(200, "orbstack stats (usage − inactive file)"),
                ),
                container("orbstack:c", skipped()),
            ],
            ..Default::default()
        };
        old.containers[1].configured_mem = Measured::exact(4096, "orbstack HostConfig.Memory");
        old.containers[1].limits = SandboxLimits {
            mem_max: Some(4096),
            cpus: Some(2.0),
        };
        old.containers[1].host_pids = vec![ProcId::new(7, 1)];
        assert_eq!(
            container_sum(&old).unwrap().source,
            "Σ container memory (engine stats; lower bound, 1 of 3 containers not read)"
        );
        // next refresh: a re-read, b and c skipped, d is new and skipped
        let mut new = EngineProbe {
            runtime: "orbstack".into(),
            containers: vec![
                container(
                    "orbstack:a",
                    Measured::exact(110, "orbstack stats (usage − inactive file)"),
                ),
                container("orbstack:b", skipped()),
                container("orbstack:c", skipped()),
                container("orbstack:d", skipped()),
            ],
            stats_skipped: 3,
            skipped_ids: vec!["orbstack:b".into(), "orbstack:c".into(), "orbstack:d".into()],
            ..Default::default()
        };
        let before = container_sum(&new).unwrap();
        assert_eq!(
            before.value,
            Some(110),
            "without carry-over the sum would drop from 300 to 110"
        );
        carry_over(&mut new, &old);
        assert_eq!(new.stats_carried, 1);
        let b = &new.containers[1];
        assert_eq!(b.guest_mem.value, Some(200));
        assert_eq!(b.guest_mem.quality, oomtop_core::Quality::Estimate);
        assert!(
            b.guest_mem.source.contains("earlier refresh"),
            "{}",
            b.guest_mem.source
        );
        assert_eq!(b.configured_mem.value, Some(4096));
        assert_eq!(b.limits.cpus, Some(2.0));
        assert_eq!(b.host_pids, vec![ProcId::new(7, 1)]);
        assert_eq!(
            new.containers[0].guest_mem.value,
            Some(110),
            "fresh values are not replaced"
        );
        assert!(
            new.containers[2].guest_mem.value.is_none(),
            "never read: still unknown, not zero"
        );
        let sum = container_sum(&new).unwrap();
        assert_eq!(sum.value, Some(310));
        assert_eq!(
            sum.source,
            "Σ container memory (engine stats; lower bound, 2 of 4 containers not read, 1 from an earlier refresh)"
        );
        // everything read → the plain label
        new.containers.truncate(1);
        new.stats_carried = 0;
        assert_eq!(
            container_sum(&new).unwrap().source,
            "Σ container memory (engine stats)"
        );
        new.containers[0].guest_mem = skipped();
        assert!(container_sum(&new).is_none());
    }

    /// `?all=1` listing: stopped containers become [`ContainerInfo`]s only (never sandboxes); running ones
    /// get inspect facts (OOMKilled, start time, restarts), the CPU counter and the read time.
    #[cfg(unix)]
    #[test]
    fn infos_cover_stopped_containers_and_inspect_facts() {
        const LIST: &str = r#"[
          {"Id":"aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222","Names":["/web"],"Image":"nginx","State":"running","Status":"Up 3 hours","Created":1796400000,"Labels":{"io.kubernetes.pod.name":"web-1","secret.token":"x"}},
          {"Id":"cccc1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222","Names":["/old"],"Image":"redis","State":"exited","Status":"Exited (137) 2 days ago","Created":1796000000,"SizeRw":12345}
        ]"#;
        const STATS: &str = r#"{"memory_stats":{"usage":300,"limit":1000,"stats":{"inactive_file":100}},"cpu_stats":{"cpu_usage":{"total_usage":987654321}}}"#;
        const INS: &str = r#"{"RestartCount":2,"State":{"Pid":0,"Status":"running","OOMKilled":true,"ExitCode":0,"StartedAt":"2026-12-05T09:00:00.5Z","FinishedAt":"0001-01-01T00:00:00Z"},"HostConfig":{"Memory":1000}}"#;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("docker.sock");
        let server = tiny_http::Server::http_unix(&sock).unwrap();
        let h = std::thread::spawn(move || {
            let mut urls = Vec::new();
            while let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(2)) {
                let url = req.url().to_string();
                let body = if url == "/info" {
                    INFO
                } else if url.starts_with("/containers/json") {
                    LIST
                } else if url.contains("/stats") {
                    STATS
                } else {
                    INS
                };
                urls.push(url);
                let _ = req.respond(tiny_http::Response::from_string(body));
                if urls.len() == 4 {
                    break;
                }
            }
            urls
        });
        let ep = EngineSocket {
            runtime: "docker-desktop",
            path: sock.clone(),
        };
        let env = HostEnv {
            is_macos: true,
            ..Default::default()
        };
        let eng = probe_engine(
            &ep,
            &Snapshot::default(),
            &env,
            Duration::from_secs(20),
            Duration::from_secs(60),
            8,
            0,
        )
        .unwrap();
        let urls = h.join().unwrap();
        assert_eq!(urls[1], "/containers/json?all=1");
        assert_eq!(eng.containers.len(), 1, "only the running one is a sandbox");
        assert_eq!(eng.infos.len(), 2);
        let old = eng.infos.iter().find(|i| i.name == "old").unwrap();
        assert_eq!(
            (old.state.as_str(), old.exit_code, old.size_rw),
            ("exited", Some(137), Some(12345))
        );
        assert_eq!(old.created_ms, Some(1_796_000_000_000));
        assert!(old.vm_hosted);
        let web = eng.infos.iter().find(|i| i.name == "web").unwrap();
        assert_eq!(web.sandbox_id, eng.containers[0].id);
        assert_eq!(web.oom_killed, Some(true));
        assert_eq!(web.restart_count, Some(2));
        assert_eq!(
            web.started_ms,
            oomtop_core::cluster::parse_rfc3339_ms("2026-12-05T09:00:00.5Z")
        );
        assert_eq!(web.finished_ms, None, "docker zero time");
        assert_eq!(web.cpu_total_ns, Some(987654321));
        assert!(web.stats_at_ms.is_some());
        assert_eq!(web.labels.len(), 1, "allowlisted labels only");
        assert_eq!(exit_code_from_status("Up 2 hours"), None);
    }

    /// A container the engine has no memory numbers for says so (it used to say "stats not read yet").
    #[cfg(unix)]
    #[test]
    fn missing_memory_stats_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("docker.sock");
        let server = tiny_http::Server::http_unix(&sock).unwrap();
        let h = std::thread::spawn(move || {
            while let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(2)) {
                let url = req.url().to_string();
                let (code, body) = if url.starts_with("/containers/json") {
                    (200, CONTAINERS)
                } else if url.contains("/stats") {
                    (200, r#"{"memory_stats":{}}"#)
                } else if url == "/info" {
                    (200, INFO)
                } else {
                    (500, "boom")
                };
                let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(code));
            }
        });
        let ep = EngineSocket {
            runtime: "docker",
            path: sock.clone(),
        };
        let eng = probe_engine(
            &ep,
            &Snapshot::default(),
            &HostEnv::default(),
            Duration::from_secs(20),
            Duration::from_secs(60),
            8,
            0,
        )
        .unwrap();
        assert_eq!((eng.stats_done, eng.stats_skipped), (2, 0));
        for c in &eng.containers {
            let why = c.guest_mem.unavailable_reason().unwrap();
            assert!(why.contains("no memory stats"), "{why}");
            let why = c.configured_mem.unavailable_reason().unwrap();
            assert!(why.contains("inspect request failed"), "{why}");
        }
        drop(eng);
        h.join().unwrap();
    }
}
