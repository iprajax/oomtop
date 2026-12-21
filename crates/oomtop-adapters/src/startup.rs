//! Cross-platform Startup & Login Bloat Manager (macOS LaunchAgents/Daemons, Linux XDG autostart &
//! `systemd --user`, Windows Startup folder & `HKCU\...\Run`).
//!
//! Correlates configured auto-start items with live [`Snapshot`] processes/groups so users can see how much
//! RAM their login items actually consume right now, spot broken entries whose binary was uninstalled, and
//! safely enable/disable user-owned login items.

use crate::env::HostEnv;
use oomtop_core::{Bytes, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SCAN_BUDGET: Duration = Duration::from_millis(800);
const MAX_CONFIG_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupScope {
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupKind {
    LaunchAgent,
    LaunchDaemon,
    SystemdUser,
    XdgAutostart,
    WindowsStartupFolder,
    WindowsRegistryRun,
}

impl StartupKind {
    pub fn title(self) -> &'static str {
        match self {
            StartupKind::LaunchAgent => "LaunchAgent",
            StartupKind::LaunchDaemon => "LaunchDaemon",
            StartupKind::SystemdUser => "systemd --user",
            StartupKind::XdgAutostart => "XDG Autostart",
            StartupKind::WindowsStartupFolder => "Startup Folder",
            StartupKind::WindowsRegistryRun => "HKCU Run",
        }
    }
}

/// One discovered startup / login item correlated with live memory usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StartupEntry {
    pub id: String,
    pub label: String,
    pub kind: StartupKind,
    pub scope: StartupScope,
    pub enabled: bool,
    pub run_at_load: bool,
    pub keep_alive: bool,
    pub program: Option<String>,
    pub config_path: String,
    pub broken_target: bool,
    pub user_toggleable: bool,
    pub live_bytes: Bytes,
    pub live_processes: u32,
    pub group_id: Option<String>,
    pub duty_pct: Option<f64>,
}

/// Scans the machine's startup/login directories and correlates items with `s`.
pub fn scan_startup(s: &Snapshot, env: &HostEnv) -> Vec<StartupEntry> {
    let start = Instant::now();
    let mut entries = Vec::new();
    let is_live = env.uid.is_some() || env.local_app_data.is_some();

    // 1. macOS LaunchAgents & LaunchDaemons
    if let Some(user_la) = env.home_join("Library/LaunchAgents") {
        scan_plist_dir(
            &user_la,
            StartupKind::LaunchAgent,
            StartupScope::User,
            &start,
            &mut entries,
        );
    }
    if is_live && env.is_macos {
        scan_plist_dir(
            Path::new("/Library/LaunchAgents"),
            StartupKind::LaunchAgent,
            StartupScope::System,
            &start,
            &mut entries,
        );
        scan_plist_dir(
            Path::new("/Library/LaunchDaemons"),
            StartupKind::LaunchDaemon,
            StartupScope::System,
            &start,
            &mut entries,
        );
    }

    // 2. Linux XDG autostart & systemd --user
    if let Some(user_auto) = env.home_join(".config/autostart") {
        scan_desktop_dir(&user_auto, StartupScope::User, &start, &mut entries);
    }
    if is_live && !env.is_macos && cfg!(target_os = "linux") {
        scan_desktop_dir(
            Path::new("/etc/xdg/autostart"),
            StartupScope::System,
            &start,
            &mut entries,
        );
    }
    if let Some(sysd_user) = env.home_join(".config/systemd/user") {
        scan_systemd_user_dir(&sysd_user, &start, &mut entries);
    }

    // 3. Windows Startup folder & HKCU\...\Run
    let appdata = if is_live {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| env.home_join("AppData/Roaming"))
    } else {
        env.home_join("AppData/Roaming")
    };
    if let Some(appdata) = appdata {
        let win_startup = appdata
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup");
        scan_windows_startup_dir(&win_startup, &start, &mut entries);
    }
    #[cfg(windows)]
    if is_live && start.elapsed() < SCAN_BUDGET {
        scan_windows_registry_run(&mut entries);
    }

    for e in &mut entries {
        correlate_live(e, s);
    }

    entries.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| b.live_bytes.cmp(&a.live_bytes))
            .then_with(|| b.broken_target.cmp(&a.broken_target))
            .then_with(|| (a.scope == StartupScope::System).cmp(&(b.scope == StartupScope::System)))
            .then_with(|| a.label.cmp(&b.label))
    });
    entries
}

fn read_bounded(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn target_is_missing(program: Option<&str>) -> bool {
    let Some(p) = program.map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    let looks_abs = p.starts_with('/')
        || (p.len() >= 3 && p.as_bytes()[1] == b':' && matches!(p.as_bytes()[2], b'\\' | b'/'));
    looks_abs && !Path::new(p).exists()
}

fn scan_plist_dir(
    dir: &Path,
    kind: StartupKind,
    scope: StartupScope,
    start: &Instant,
    out: &mut Vec<StartupEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if start.elapsed() >= SCAN_BUDGET {
            break;
        }
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let disabled_by_suffix = name.ends_with(".plist.disabled");
        if !name.ends_with(".plist") && !disabled_by_suffix {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stem = name
            .trim_end_matches(".disabled")
            .trim_end_matches(".plist")
            .to_string();
        let parsed = read_bounded(&path).and_then(|xml| parse_launchd_plist(&xml));
        let (label, program, run_at_load, keep_alive, plist_disabled) = match parsed {
            Some(p) => (
                p.label.unwrap_or_else(|| stem.clone()),
                p.program,
                p.run_at_load,
                p.keep_alive,
                p.disabled,
            ),
            None => (stem.clone(), None, true, false, false),
        };
        let enabled = !disabled_by_suffix && !plist_disabled;
        let broken_target = target_is_missing(program.as_deref());
        out.push(StartupEntry {
            id: format!("launchd:{label}"),
            label,
            kind,
            scope,
            enabled,
            run_at_load,
            keep_alive,
            program,
            config_path: path.display().to_string(),
            broken_target,
            user_toggleable: scope == StartupScope::User,
            live_bytes: 0,
            live_processes: 0,
            group_id: None,
            duty_pct: None,
        });
    }
}

#[derive(Default, Debug)]
pub struct PlistFields {
    pub label: Option<String>,
    pub program: Option<String>,
    pub run_at_load: bool,
    pub keep_alive: bool,
    pub disabled: bool,
}

/// Lightweight zero-dependency XML plist extractor for LaunchAgent / LaunchDaemon files.
pub fn parse_launchd_plist(xml: &str) -> Option<PlistFields> {
    if !xml.contains("<plist") {
        return None;
    }
    let mut out = PlistFields::default();
    let mut rest = xml;
    let mut args_first: Option<String> = None;

    while let Some(k_pos) = rest.find("<key>") {
        let after_k = &rest[k_pos + 5..];
        let Some(k_end) = after_k.find("</key>") else {
            break;
        };
        let key = after_k[..k_end].trim();
        let val_slice = after_k[k_end + 6..].trim_start();
        match key {
            "Label" => {
                if let Some(s) = extract_xml_string(val_slice) {
                    out.label = Some(s);
                }
            }
            "Program" => {
                if let Some(s) = extract_xml_string(val_slice) {
                    out.program = Some(s);
                }
            }
            "ProgramArguments" => {
                if let Some(arr_pos) = val_slice.find("<array>") {
                    let in_arr = &val_slice[arr_pos + 7..];
                    if let Some(arr_end) = in_arr.find("</array>") {
                        args_first = extract_xml_string(&in_arr[..arr_end]);
                    }
                }
            }
            "RunAtLoad" => {
                out.run_at_load = xml_bool_or_nonempty_dict(val_slice);
            }
            "KeepAlive" => {
                out.keep_alive = xml_bool_or_nonempty_dict(val_slice);
            }
            "Disabled" => {
                out.disabled = val_slice.starts_with("<true/>") || val_slice.starts_with("<true>");
            }
            _ => {}
        }
        rest = val_slice;
    }
    if out.program.is_none() {
        out.program = args_first;
    }
    Some(out)
}

fn extract_xml_string(s: &str) -> Option<String> {
    let start = s.find("<string>")?;
    let after = &s[start + 8..];
    let end = after.find("</string>")?;
    Some(
        after[..end]
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

fn xml_bool_or_nonempty_dict(s: &str) -> bool {
    if s.starts_with("<true/>") || s.starts_with("<true>") {
        return true;
    }
    if let Some(rest) = s.strip_prefix("<dict>") {
        if let Some(end) = rest.find("</dict>") {
            return rest[..end].contains("<key>");
        }
    }
    false
}

fn scan_desktop_dir(dir: &Path, scope: StartupScope, start: &Instant, out: &mut Vec<StartupEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if start.elapsed() >= SCAN_BUDGET {
            break;
        }
        let path = e.path();
        let fname = e.file_name().to_string_lossy().to_string();
        if !fname.ends_with(".desktop") {
            continue;
        }
        let Some(text) = read_bounded(&path) else {
            continue;
        };
        let mut label = fname.trim_end_matches(".desktop").to_string();
        let mut exec_prog: Option<String> = None;
        let mut hidden = false;
        let mut gnome_enabled = true;
        for line in text.lines() {
            let l = line.trim();
            if let Some(v) = l.strip_prefix("Name=") {
                if !v.trim().is_empty() {
                    label = v.trim().to_string();
                }
            } else if let Some(v) = l.strip_prefix("Exec=") {
                exec_prog = first_command_token(v);
            } else if let Some(v) = l.strip_prefix("Hidden=") {
                hidden = v.trim().eq_ignore_ascii_case("true");
            } else if let Some(v) = l.strip_prefix("X-GNOME-Autostart-enabled=") {
                gnome_enabled = !v.trim().eq_ignore_ascii_case("false");
            }
        }
        let enabled = !hidden && gnome_enabled;
        let broken_target = target_is_missing(exec_prog.as_deref());
        out.push(StartupEntry {
            id: format!("xdg:{}", fname.trim_end_matches(".desktop")),
            label,
            kind: StartupKind::XdgAutostart,
            scope,
            enabled,
            run_at_load: true,
            keep_alive: false,
            program: exec_prog,
            config_path: path.display().to_string(),
            broken_target,
            user_toggleable: scope == StartupScope::User,
            live_bytes: 0,
            live_processes: 0,
            group_id: None,
            duty_pct: None,
        });
    }
}

fn scan_systemd_user_dir(dir: &Path, start: &Instant, out: &mut Vec<StartupEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut wanted = HashSet::new();
    for target in ["default.target.wants", "graphical-session.target.wants"] {
        if let Ok(wrd) = std::fs::read_dir(dir.join(target)) {
            for we in wrd.flatten() {
                wanted.insert(we.file_name().to_string_lossy().to_string());
            }
        }
    }
    for e in rd.flatten() {
        if start.elapsed() >= SCAN_BUDGET {
            break;
        }
        let path = e.path();
        let fname = e.file_name().to_string_lossy().to_string();
        if !fname.ends_with(".service") {
            continue;
        }
        let Some(text) = read_bounded(&path) else {
            continue;
        };
        let mut desc: Option<String> = None;
        let mut exec_prog: Option<String> = None;
        let mut keep_alive = false;
        for line in text.lines() {
            let l = line.trim();
            if let Some(v) = l.strip_prefix("Description=") {
                desc = Some(v.trim().to_string());
            } else if let Some(v) = l.strip_prefix("ExecStart=") {
                let cleaned = v.trim().trim_start_matches('-').trim_start_matches('@');
                if exec_prog.is_none() {
                    exec_prog = first_command_token(cleaned);
                }
            } else if let Some(v) = l.strip_prefix("Restart=") {
                let r = v.trim();
                keep_alive = !r.is_empty() && !r.eq_ignore_ascii_case("no");
            }
        }
        let enabled = wanted.contains(&fname);
        let broken_target = target_is_missing(exec_prog.as_deref());
        out.push(StartupEntry {
            id: format!("systemd:{fname}"),
            label: desc.unwrap_or_else(|| fname.clone()),
            kind: StartupKind::SystemdUser,
            scope: StartupScope::User,
            enabled,
            run_at_load: enabled,
            keep_alive,
            program: exec_prog,
            config_path: path.display().to_string(),
            broken_target,
            user_toggleable: true,
            live_bytes: 0,
            live_processes: 0,
            group_id: None,
            duty_pct: None,
        });
    }
}

fn scan_windows_startup_dir(dir: &Path, start: &Instant, out: &mut Vec<StartupEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if start.elapsed() >= SCAN_BUDGET {
            break;
        }
        let path = e.path();
        let fname = e.file_name().to_string_lossy().to_string();
        if fname.eq_ignore_ascii_case("desktop.ini") || fname.starts_with('.') {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let disabled = fname.ends_with(".disabled");
        let clean = fname.trim_end_matches(".disabled").to_string();
        out.push(StartupEntry {
            id: format!("win-startup:{clean}"),
            label: clean.clone(),
            kind: StartupKind::WindowsStartupFolder,
            scope: StartupScope::User,
            enabled: !disabled,
            run_at_load: true,
            keep_alive: false,
            program: Some(path.display().to_string()),
            config_path: path.display().to_string(),
            broken_target: false,
            user_toggleable: true,
            live_bytes: 0,
            live_processes: 0,
            group_id: None,
            duty_pct: None,
        });
    }
}

/// Parses `reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run` text lines.
pub fn parse_windows_reg_run(output: &str) -> Vec<StartupEntry> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("HKEY_") {
            continue;
        }
        for reg_ty in ["REG_SZ", "REG_EXPAND_SZ"] {
            if let Some((left, right)) = trimmed.split_once(reg_ty) {
                let name = left.trim();
                let cmd = right.trim();
                if name.is_empty() || cmd.is_empty() {
                    continue;
                }
                let prog = first_command_token(cmd);
                let broken = target_is_missing(prog.as_deref());
                out.push(StartupEntry {
                    id: format!("win-run:{name}"),
                    label: name.to_string(),
                    kind: StartupKind::WindowsRegistryRun,
                    scope: StartupScope::User,
                    enabled: true,
                    run_at_load: true,
                    keep_alive: false,
                    program: prog,
                    config_path: r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run".into(),
                    broken_target: broken,
                    user_toggleable: false,
                    live_bytes: 0,
                    live_processes: 0,
                    group_id: None,
                    duty_pct: None,
                });
                break;
            }
        }
    }
    out
}

#[cfg(windows)]
fn scan_windows_registry_run(out: &mut Vec<StartupEntry>) {
    if let Ok(output) = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            out.extend(parse_windows_reg_run(&text));
        }
    }
}

fn first_command_token(cmd: &str) -> Option<String> {
    let s = cmd.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    s.split_whitespace().next().map(str::to_string)
}

fn prog_basename(p: &str) -> &str {
    let b = p.rsplit(['/', '\\']).next().unwrap_or(p);
    b.strip_suffix(".exe").unwrap_or(b)
}

fn correlate_live(entry: &mut StartupEntry, s: &Snapshot) {
    let prog_full = entry.program.as_deref().unwrap_or("");
    let prog_base = prog_basename(prog_full).to_ascii_lowercase();
    let label_tail = entry
        .label
        .rsplit('.')
        .next()
        .unwrap_or(&entry.label)
        .to_ascii_lowercase();

    let mut matched_pids = Vec::new();
    for p in &s.processes {
        let p_exe_base = prog_basename(&p.exe).to_ascii_lowercase();
        let p_name = prog_basename(&p.name).to_ascii_lowercase();
        let exact_exe = !prog_full.is_empty() && p.exe == prog_full;
        let base_match = !prog_base.is_empty()
            && prog_base.len() >= 3
            && !matches!(
                prog_base.as_str(),
                "sh" | "bash" | "zsh" | "env" | "python" | "python3" | "node"
            )
            && (p_exe_base == prog_base || p_name == prog_base);
        let bundle_match = p
            .bundle_id
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(&entry.label));
        let label_match = prog_base.is_empty()
            && label_tail.len() >= 4
            && (p_name == label_tail || p_exe_base == label_tail);

        if exact_exe || base_match || bundle_match || label_match {
            matched_pids.push(p.id);
        }
    }

    if matched_pids.is_empty() {
        return;
    }

    entry.live_processes = matched_pids.len() as u32;
    let mut sum_bytes: u64 = 0;
    for id in &matched_pids {
        if let Some(p) = s.process(*id) {
            sum_bytes =
                sum_bytes.saturating_add(p.mem.footprint_or_pss.value.or(p.mem.resident.value).unwrap_or(0));
        }
    }
    entry.live_bytes = sum_bytes;

    if let Some(first) = matched_pids.first() {
        if let Some(g) = s.group_of(*first) {
            entry.group_id = Some(g.id.clone());
            entry.duty_pct = g.duty_pct.value;
            if let Some(gf) = g.totals.footprint.value {
                entry.live_bytes = entry.live_bytes.max(gf);
            }
        }
    }
}

/// Safely enables or disables a user-owned startup item. Never modifies system-wide `/Library` or `/etc`
/// entries and verifies regular-file ownership inside the user's home folder before mutating.
pub fn toggle_startup(
    entries: &[StartupEntry],
    id_or_label: &str,
    enable: bool,
    env: &HostEnv,
) -> Result<String, String> {
    let item = entries
        .iter()
        .find(|e| e.id == id_or_label || e.label == id_or_label)
        .ok_or_else(|| format!("startup item '{id_or_label}' not found"))?;
    if !item.user_toggleable || item.scope != StartupScope::User {
        return Err(format!(
            "refusing to modify system startup item '{}': only user-owned login items are modified",
            item.label
        ));
    }
    if item.enabled == enable {
        return Ok(format!(
            "'{}' is already {}",
            item.label,
            if enable { "enabled" } else { "disabled" }
        ));
    }

    let path = PathBuf::from(&item.config_path);
    let home = env
        .home
        .as_ref()
        .ok_or_else(|| "cannot verify user home directory".to_string())?;
    if !path.starts_with(home) {
        return Err(format!(
            "refusing to touch '{}' outside user home directory",
            path.display()
        ));
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "refusing to modify non-regular file '{}'",
            path.display()
        ));
    }

    match item.kind {
        StartupKind::LaunchAgent => {
            let p_str = path.display().to_string();
            if !enable {
                if !p_str.ends_with(".plist") {
                    return Err(format!("expected .plist file, found {}", path.display()));
                }
                if let Some(uid) = env.uid {
                    let _ = std::process::Command::new("launchctl")
                        .args(["bootout", &format!("gui/{uid}"), &p_str])
                        .output();
                }
                let disabled_path = PathBuf::from(format!("{p_str}.disabled"));
                std::fs::rename(&path, &disabled_path)
                    .map_err(|e| format!("rename {}: {e}", path.display()))?;
                Ok(format!("disabled LaunchAgent '{}'", item.label))
            } else {
                let Some(restored) = p_str.strip_suffix(".disabled") else {
                    return Err(format!(
                        "'{}' is disabled inside plist XML; edit Disabled key manually",
                        item.label
                    ));
                };
                let target = PathBuf::from(restored);
                std::fs::rename(&path, &target).map_err(|e| format!("rename {}: {e}", path.display()))?;
                if let Some(uid) = env.uid {
                    let _ = std::process::Command::new("launchctl")
                        .args(["bootstrap", &format!("gui/{uid}"), restored])
                        .output();
                }
                Ok(format!("enabled LaunchAgent '{}'", item.label))
            }
        }
        StartupKind::XdgAutostart => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            let mut found_hidden = false;
            let mut lines: Vec<String> = text
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("Hidden=") {
                        found_hidden = true;
                        format!("Hidden={}", if enable { "false" } else { "true" })
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            if !found_hidden {
                lines.push(format!("Hidden={}", if enable { "false" } else { "true" }));
            }
            lines.push(String::new());
            std::fs::write(&path, lines.join("\n")).map_err(|e| format!("write {}: {e}", path.display()))?;
            Ok(format!(
                "{} autostart '{}'",
                if enable { "enabled" } else { "disabled" },
                item.label
            ))
        }
        StartupKind::SystemdUser => {
            let unit = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| "invalid unit name".to_string())?;
            let subcmd = if enable { "enable" } else { "disable" };
            let out = std::process::Command::new("systemctl")
                .args(["--user", subcmd, "--now", unit])
                .output()
                .map_err(|e| format!("systemctl: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
            Ok(format!(
                "{} user service '{}'",
                if enable { "enabled" } else { "disabled" },
                item.label
            ))
        }
        StartupKind::WindowsStartupFolder => {
            let p_str = path.display().to_string();
            if !enable {
                let disabled_path = PathBuf::from(format!("{p_str}.disabled"));
                std::fs::rename(&path, &disabled_path)
                    .map_err(|e| format!("rename {}: {e}", path.display()))?;
            } else if let Some(restored) = p_str.strip_suffix(".disabled") {
                std::fs::rename(&path, PathBuf::from(restored))
                    .map_err(|e| format!("rename {}: {e}", path.display()))?;
            }
            Ok(format!(
                "{} startup item '{}'",
                if enable { "enabled" } else { "disabled" },
                item.label
            ))
        }
        StartupKind::LaunchDaemon | StartupKind::WindowsRegistryRun => {
            Err(format!("'{}' cannot be toggled directly", item.label))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oomtop_core::{Measured, MemBreakdown, ProcId, Process};

    #[test]
    fn parses_launchd_plist_correlates_live_ram_and_toggles_user_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let la_dir = home.join("Library/LaunchAgents");
        std::fs::create_dir_all(&la_dir).unwrap();
        let plist = la_dir.join("com.example.helper.plist");
        std::fs::write(
            &plist,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key><string>com.example.helper</string>
  <key>ProgramArguments</key>
  <array>
    <string>/nonexistent/bin/example-helper</string>
    <string>--daemon</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
</plist>"#,
        )
        .unwrap();

        let env = HostEnv {
            home: Some(home.to_path_buf()),
            is_macos: false,
            uid: None,
            ..Default::default()
        };
        let mut snap = Snapshot::default();
        snap.processes.push(Process {
            id: ProcId::new(42, 1),
            name: "example-helper".into(),
            exe: "/nonexistent/bin/example-helper".into(),
            mem: MemBreakdown {
                footprint_or_pss: Measured::exact(256 * 1024 * 1024, "test"),
                ..Default::default()
            },
            ..Default::default()
        });

        let items = scan_startup(&snap, &env);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "com.example.helper");
        assert!(items[0].enabled);
        assert!(items[0].run_at_load);
        assert!(items[0].keep_alive);
        assert!(items[0].broken_target);
        assert_eq!(items[0].live_bytes, 256 * 1024 * 1024);

        // Disable renames .plist -> .plist.disabled
        let msg = toggle_startup(&items, &items[0].id, false, &env).unwrap();
        assert!(msg.contains("disabled"));
        assert!(la_dir.join("com.example.helper.plist.disabled").exists());

        let items_after = scan_startup(&snap, &env);
        assert!(!items_after[0].enabled);

        // Re-enable restores .plist
        toggle_startup(&items_after, &items_after[0].id, true, &env).unwrap();
        assert!(plist.exists());
    }

    #[test]
    fn parses_xdg_autostart_and_windows_reg_run() {
        let tmp = tempfile::tempdir().unwrap();
        let auto_dir = tmp.path().join(".config/autostart");
        std::fs::create_dir_all(&auto_dir).unwrap();
        std::fs::write(
            auto_dir.join("slack.desktop"),
            "[Desktop Entry]\nType=Application\nName=Slack\nExec=\"/usr/bin/slack\" --startup\n",
        )
        .unwrap();
        let env = HostEnv {
            home: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let items = scan_startup(&Snapshot::default(), &env);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Slack");
        assert_eq!(items[0].program.as_deref(), Some("/usr/bin/slack"));

        toggle_startup(&items, &items[0].id, false, &env).unwrap();
        let after = scan_startup(&Snapshot::default(), &env);
        assert!(!after[0].enabled);

        let reg = parse_windows_reg_run(
            "HKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\n    Docker Desktop    REG_SZ    \"C:\\Program Files\\Docker\\Docker Desktop.exe\" -autostart\n",
        );
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].label, "Docker Desktop");
        assert_eq!(
            reg[0].program.as_deref(),
            Some(r"C:\Program Files\Docker\Docker Desktop.exe")
        );
    }
}
