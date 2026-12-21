//! VM & Container Engine RAM Shrinker (`9 Clean` & `0 Tools -> VMs & Browsers`).
//!
//! Identifies local container/VM hypervisors holding host RAM beyond what running containers actually use
//! (Colima, OrbStack, Rancher Desktop, Podman Machine, Lima instances, Docker Desktop, WSL2) and provides
//! safe, bounded, shell-free shutdown/shrink execution on explicit user confirmation.

use oomtop_core::{Bytes, Sandbox, SandboxKind, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const EXEC_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmEngineKind {
    Colima,
    OrbStack,
    RancherDesktop,
    PodmanMachine,
    Lima,
    DockerDesktop,
    Wsl2,
}

/// One shrinkable / stoppable local VM runtime holding host RAM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmShrinkCandidate {
    /// Allowlisted action id (`colima`, `orbstack`, `rancher-desktop`, `podman-machine`, `docker-desktop`,
    /// `wsl2`, or `lima:<instance>`).
    pub action_id: String,
    pub label: String,
    pub engine: VmEngineKind,
    pub host_footprint: Bytes,
    pub configured_mem: Option<Bytes>,
    pub slack_bytes: Bytes,
    pub running_containers: u32,
    pub idle: bool,
    pub command_preview: String,
    pub reason: String,
}

fn valid_instance_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn classify_vm_sandbox(sb: &Sandbox, s: &Snapshot) -> Option<(String, String, VmEngineKind, String)> {
    let lower_label = sb.label.to_ascii_lowercase();
    let lower_rt = sb.runtime.to_ascii_lowercase();

    // Check argv of host PIDs for Lima/Colima/Rancher/Podman/Docker specifics.
    let mut joined_cmd = String::new();
    let mut lima_inst: Option<String> = None;
    for pid in &sb.host_pids {
        if let Some(p) = s.process(*pid) {
            if !joined_cmd.is_empty() {
                joined_cmd.push(' ');
            }
            joined_cmd.push_str(&p.exe);
            for a in &p.cmdline {
                joined_cmd.push(' ');
                joined_cmd.push_str(a);
            }
            if p.exe.ends_with("limactl") || p.name == "limactl" {
                if let Some(last) = p.cmdline.last().filter(|a| valid_instance_name(a)) {
                    lima_inst = Some(last.clone());
                }
            }
        }
    }
    let cmd_lc = joined_cmd.to_ascii_lowercase();

    if lower_rt == "orbstack" || lower_label.contains("orbstack") || cmd_lc.contains("orbstack") {
        return Some((
            "orbstack".into(),
            "OrbStack VM".into(),
            VmEngineKind::OrbStack,
            "orbctl stop".into(),
        ));
    }
    if lower_label.contains("colima")
        || cmd_lc.contains("/.colima/")
        || lima_inst.as_deref() == Some("colima")
    {
        return Some((
            "colima".into(),
            "Colima VM".into(),
            VmEngineKind::Colima,
            "colima stop".into(),
        ));
    }
    if lower_label.contains("rancher") || cmd_lc.contains("rancher-desktop") || cmd_lc.contains("/rd/") {
        return Some((
            "rancher-desktop".into(),
            "Rancher Desktop VM".into(),
            VmEngineKind::RancherDesktop,
            "rdctl shutdown".into(),
        ));
    }
    if lower_rt == "vfkit"
        || lower_rt == "krunkit"
        || lower_label.contains("podman")
        || cmd_lc.contains("podman")
    {
        return Some((
            "podman-machine".into(),
            "Podman Machine VM".into(),
            VmEngineKind::PodmanMachine,
            "podman machine stop".into(),
        ));
    }
    if lower_rt == "wsl2" || lower_label.contains("wsl") {
        return Some((
            "wsl2".into(),
            "WSL2 Lightweight VM".into(),
            VmEngineKind::Wsl2,
            "wsl --shutdown".into(),
        ));
    }
    if lower_label.contains("docker") || cmd_lc.contains("com.docker") || cmd_lc.contains("docker desktop") {
        return Some((
            "docker-desktop".into(),
            "Docker Desktop VM".into(),
            VmEngineKind::DockerDesktop,
            "docker desktop stop".into(),
        ));
    }
    if lower_rt == "lima" || lima_inst.is_some() {
        let inst = lima_inst
            .filter(|i| valid_instance_name(i))
            .unwrap_or_else(|| "default".into());
        return Some((
            format!("lima:{inst}"),
            format!("Lima VM ({inst})"),
            VmEngineKind::Lima,
            format!("limactl stop {inst}"),
        ));
    }
    None
}

fn engine_matches_container(engine_kind: &VmEngineKind, container_engine: &str) -> bool {
    let ce = container_engine.to_ascii_lowercase();
    match engine_kind {
        VmEngineKind::Colima => ce.contains("colima") || ce == "docker",
        VmEngineKind::OrbStack => ce.contains("orbstack") || ce == "docker",
        VmEngineKind::RancherDesktop => ce.contains("rancher") || ce == "docker",
        VmEngineKind::PodmanMachine => ce.contains("podman"),
        VmEngineKind::DockerDesktop => ce.contains("docker"),
        VmEngineKind::Lima => ce.contains("lima") || ce == "docker",
        VmEngineKind::Wsl2 => true,
    }
}

/// Analyzes `s` for shrinkable / stoppable local container & Linux VMs.
pub fn analyze_vm_shrink(s: &Snapshot) -> Vec<VmShrinkCandidate> {
    // action_id -> accumulated candidate + cpu sum
    let mut map: BTreeMap<String, (VmShrinkCandidate, f64)> = BTreeMap::new();

    for sb in &s.sandboxes {
        if !matches!(sb.kind, SandboxKind::Vm | SandboxKind::MicroVm) {
            continue;
        }
        let Some((action_id, label, engine, cmd)) = classify_vm_sandbox(sb, s) else {
            continue;
        };

        let mut footprint: u64 = 0;
        let mut cpu_sum = 0.0;
        for pid in &sb.host_pids {
            if let Some(p) = s.process(*pid) {
                footprint = footprint
                    .saturating_add(p.mem.footprint_or_pss.value.or(p.mem.resident.value).unwrap_or(0));
                cpu_sum += p.cpu_pct.value.unwrap_or(0.0);
            }
        }
        let slack_from_iso = s
            .isolation
            .vm_slack
            .iter()
            .find(|v| v.sandbox_id == sb.id)
            .and_then(|v| v.slack.value);
        if let Some(vf) = s
            .isolation
            .vm_slack
            .iter()
            .find(|v| v.sandbox_id == sb.id)
            .and_then(|v| v.vm_footprint.value)
        {
            footprint = footprint.max(vf);
        }
        if footprint == 0 && sb.configured_mem.value.unwrap_or(0) == 0 {
            continue;
        }

        let running_containers = s
            .isolation
            .containers
            .iter()
            .filter(|c| c.state == "running" && engine_matches_container(&engine, &c.engine))
            .count() as u32;

        let entry = map.entry(action_id.clone()).or_insert_with(|| {
            (
                VmShrinkCandidate {
                    action_id,
                    label,
                    engine,
                    host_footprint: 0,
                    configured_mem: sb.configured_mem.value,
                    slack_bytes: 0,
                    running_containers,
                    idle: false,
                    command_preview: cmd,
                    reason: String::new(),
                },
                0.0,
            )
        });
        entry.0.host_footprint = entry.0.host_footprint.saturating_add(footprint);
        if entry.0.configured_mem.is_none() {
            entry.0.configured_mem = sb.configured_mem.value;
        }
        entry.0.slack_bytes = entry.0.slack_bytes.saturating_add(slack_from_iso.unwrap_or(0));
        entry.1 += cpu_sum;
    }

    let mut out: Vec<VmShrinkCandidate> = map
        .into_values()
        .map(|(mut c, cpu)| {
            if c.running_containers == 0 && c.slack_bytes == 0 {
                c.slack_bytes = c.host_footprint;
            }
            c.idle = c.running_containers == 0 && cpu < 2.0;
            c.reason = if c.running_containers == 0 {
                format!(
                    "0 running containers · `{}` reclaims VM memory",
                    c.command_preview
                )
            } else {
                format!(
                    "{} running container{} · stopping VM stops its containers (`{}`)",
                    c.running_containers,
                    if c.running_containers == 1 { "" } else { "s" },
                    c.command_preview
                )
            };
            c
        })
        .collect();

    out.sort_by(|a, b| {
        b.idle
            .cmp(&a.idle)
            .then_with(|| b.slack_bytes.cmp(&a.slack_bytes))
            .then_with(|| b.host_footprint.cmp(&a.host_footprint))
            .then_with(|| a.action_id.cmp(&b.action_id))
    });
    out
}

/// Executes an allowlisted VM shrink/stop command with a 15-second bounded timeout (never invokes a shell).
pub fn execute_vm_shrink(action_id: &str) -> Result<String, String> {
    let (prog, args): (&str, Vec<String>) = match action_id {
        "colima" => ("colima", vec!["stop".into()]),
        "orbstack" => ("orbctl", vec!["stop".into()]),
        "rancher-desktop" => ("rdctl", vec!["shutdown".into()]),
        "podman-machine" => ("podman", vec!["machine".into(), "stop".into()]),
        "docker-desktop" => ("docker", vec!["desktop".into(), "stop".into()]),
        "wsl2" => ("wsl", vec!["--shutdown".into()]),
        other => match other.strip_prefix("lima:") {
            Some(inst) if valid_instance_name(inst) => ("limactl", vec!["stop".into(), inst.into()]),
            _ => return Err(format!("refusing unknown VM action '{action_id}'")),
        },
    };

    let mut child = Command::new(prog)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{prog}: {e}"))?;

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().map_err(|e| format!("{prog}: {e}"))?;
                if status.success() {
                    return Ok(format!("ran `{} {}`", prog, args.join(" ")));
                }
                let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let out_txt = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return Err(if !err.is_empty() {
                    format!("{prog}: {err}")
                } else if !out_txt.is_empty() {
                    format!("{prog}: {out_txt}")
                } else {
                    format!("{prog} exited with {status}")
                });
            }
            Ok(None) => {
                if start.elapsed() >= EXEC_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{prog} timed out after 15s"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("{prog}: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oomtop_core::units::GIB;
    use oomtop_core::{Measured, MemBreakdown, ProcId, Process};

    #[test]
    fn detects_idle_lima_and_colima_vms_and_validates_action_ids() {
        let mut s = Snapshot::default();
        s.processes.push(Process {
            id: ProcId::new(500, 1),
            name: "limactl".into(),
            exe: "/opt/homebrew/bin/limactl".into(),
            cmdline: vec![
                "limactl".into(),
                "hostagent".into(),
                "/Users/dev/.colima/_lima/colima/ha.sock".into(),
                "colima".into(),
            ],
            mem: MemBreakdown {
                footprint_or_pss: Measured::exact(4 * GIB, "test"),
                ..Default::default()
            },
            cpu_pct: Measured::exact(0.2, "test"),
            ..Default::default()
        });
        s.sandboxes.push(Sandbox {
            id: "lima:500".into(),
            kind: SandboxKind::Vm,
            runtime: "lima".into(),
            label: "Lima (colima)".into(),
            host_pids: vec![ProcId::new(500, 1)],
            configured_mem: Measured::exact(8 * GIB, "test"),
            ..Default::default()
        });

        let cands = analyze_vm_shrink(&s);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].action_id, "colima");
        assert!(cands[0].idle);
        assert_eq!(cands[0].slack_bytes, 4 * GIB);
        assert_eq!(cands[0].command_preview, "colima stop");

        assert!(execute_vm_shrink("lima:--bad-flag").is_err());
        assert!(execute_vm_shrink("arbitrary;rm").is_err());
    }
}
