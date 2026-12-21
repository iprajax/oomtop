//! Browser, Electron, and WebKit helper process sub-role attribution.
//!
//! Pure over [`Process`] and [`Snapshot`] (no I/O). Breaks down multi-process desktop apps (Chrome, Edge,
//! Brave, Arc, Safari, Firefox, VS Code, Cursor, Antigravity, Slack, Discord, Claude, etc.) into their
//! internal helper subsystems (`GPU Process`, `Extension Host`, `Renderer`, `WebContent Tab`,
//! `Network Service`, `Audio Service`, `Language Server`, `Utility Helper`) and surfaces idle renderer tab
//! bloat without touching individual tabs behind the user's back.

use crate::model::{Bytes, Process, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Classifies a multi-process browser, Electron, or WebKit helper process into a human-readable sub-role.
/// Returns `None` for normal non-helper processes or the main browser UI root process.
pub fn process_subrole(p: &Process) -> Option<&'static str> {
    let mut type_arg: Option<&str> = None;
    let mut utility_sub: Option<&str> = None;
    let mut is_extension_proc = false;
    let mut is_firefox_content = false;
    let mut last_arg: Option<&str> = None;

    for arg in &p.cmdline {
        let s = arg.as_str();
        last_arg = Some(s);
        if let Some(t) = s.strip_prefix("--type=") {
            type_arg = Some(t);
        } else if let Some(u) = s.strip_prefix("--utility-sub-type=") {
            utility_sub = Some(u);
        } else if s == "--extensionProcess"
            || s.contains("extensionHostProcess")
            || s.contains("--type=extensionHost")
        {
            is_extension_proc = true;
        } else if s == "-contentproc" {
            is_firefox_content = true;
        } else if s.contains("tsserver.js")
            || s.contains("pyright-langserver")
            || s.contains("eslintServer")
            || s.ends_with("rust-analyzer")
        {
            return Some("Language Server");
        } else if s.contains("ptyHostMain") || s.contains("bootstrap-fork") && s.contains("ptyHost") {
            return Some("Terminal Host");
        } else if s.contains("watcherService") || s.contains("fileWatcher") {
            return Some("File Watcher");
        }
    }

    if is_extension_proc {
        return Some("Extension Host");
    }

    if let Some(t) = type_arg {
        return match t {
            "gpu-process" => Some("GPU Process"),
            "renderer" => Some("Renderer"),
            "extensionHost" => Some("Extension Host"),
            "zygote" => Some("Zygote"),
            "crashpad-handler" => Some("Crashpad"),
            "utility" => match utility_sub.unwrap_or("") {
                u if u.contains("NetworkService") => Some("Network Service"),
                u if u.contains("AudioService") => Some("Audio Service"),
                u if u.contains("StorageService") => Some("Storage Service"),
                u if u.contains("VideoCapture") => Some("Video Service"),
                _ => Some("Utility Helper"),
            },
            _ => Some("Utility Helper"),
        };
    }

    if is_firefox_content {
        return match last_arg.unwrap_or("") {
            "tab" => Some("WebContent Tab"),
            "gpu" => Some("GPU Process"),
            "socket" => Some("Network Service"),
            "rdd" | "utility" => Some("Media Decoder"),
            "extension" => Some("Extension Host"),
            _ => Some("Renderer"),
        };
    }

    let name = p.name.as_str();
    let exe = p.exe.as_str();
    if name.contains("com.apple.WebKit.WebContent") || exe.contains("com.apple.WebKit.WebContent") {
        return Some("WebContent Tab");
    }
    if name.contains("com.apple.WebKit.GPU") || exe.contains("com.apple.WebKit.GPU") {
        return Some("GPU Process");
    }
    if name.contains("com.apple.WebKit.Networking") || exe.contains("com.apple.WebKit.Networking") {
        return Some("Network Service");
    }
    if name.contains("Helper (GPU)") {
        return Some("GPU Process");
    }
    if name.contains("Helper (Renderer)") {
        return Some("Renderer");
    }
    if name.contains("Helper (Plugin)") {
        return Some("Extension Host");
    }
    if name == "Isolated Web Co" || name == "Web Content" {
        return Some("WebContent Tab");
    }
    if name == "WebExtensions" {
        return Some("Extension Host");
    }
    if name == "RDD Process" {
        return Some("Media Decoder");
    }
    if name.contains("crashpad_handler") || name == "chrome_crashpad_handler" {
        return Some("Crashpad");
    }

    None
}

/// Memory and process count for one helper sub-role inside a browser or Electron app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubroleTotal {
    pub role: String,
    pub processes: u32,
    pub bytes: Bytes,
    pub idle_processes: u32,
    pub idle_bytes: Bytes,
}

/// Per-app helper breakdown for multi-process browsers, Electron editors, and WebKit apps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserAppBreakdown {
    pub group_id: String,
    pub label: String,
    pub total_bytes: Bytes,
    pub process_count: u32,
    pub idle_renderer_count: u32,
    pub idle_renderer_bytes: Bytes,
    pub roles: Vec<SubroleTotal>,
}

/// Computes helper sub-role breakdowns for every multi-process group in `s` that contains at least one
/// recognized browser/Electron/WebKit helper process.
pub fn browser_breakdowns(s: &Snapshot) -> Vec<BrowserAppBreakdown> {
    let mut out = Vec::new();

    for g in &s.groups {
        if g.is_self || g.members.len() < 2 {
            continue;
        }
        let mut has_helper = false;
        let mut by_role: BTreeMap<&'static str, (u32, Bytes, u32, Bytes)> = BTreeMap::new();
        let mut idle_renderer_count = 0u32;
        let mut idle_renderer_bytes: Bytes = 0;

        for m in &g.members {
            let Some(p) = s.process(m.id) else {
                continue;
            };
            let role = match process_subrole(p) {
                Some(r) => {
                    has_helper = true;
                    r
                }
                None => "Main / UI",
            };
            let bytes = p.mem.footprint_or_pss.value.or(p.mem.resident.value).unwrap_or(0);
            let is_idle = p.idle_for_s.value.unwrap_or(0) >= 300 && p.cpu_pct.value.unwrap_or(0.0) < 0.5;
            let entry = by_role.entry(role).or_insert((0, 0, 0, 0));
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(bytes);
            if is_idle {
                entry.2 += 1;
                entry.3 = entry.3.saturating_add(bytes);
                if matches!(role, "Renderer" | "WebContent Tab") {
                    idle_renderer_count += 1;
                    idle_renderer_bytes = idle_renderer_bytes.saturating_add(bytes);
                }
            }
        }

        if !has_helper {
            continue;
        }

        let mut roles: Vec<SubroleTotal> = by_role
            .into_iter()
            .map(
                |(role, (processes, bytes, idle_processes, idle_bytes))| SubroleTotal {
                    role: role.to_string(),
                    processes,
                    bytes,
                    idle_processes,
                    idle_bytes,
                },
            )
            .collect();
        roles.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.role.cmp(&b.role)));

        let total_bytes = g
            .totals
            .footprint
            .value
            .unwrap_or_else(|| roles.iter().map(|r| r.bytes).sum());

        out.push(BrowserAppBreakdown {
            group_id: g.id.clone(),
            label: g.label.clone(),
            total_bytes,
            process_count: g.members.len() as u32,
            idle_renderer_count,
            idle_renderer_bytes,
            roles,
        });
    }

    out.sort_by(|a, b| {
        b.total_bytes
            .cmp(&a.total_bytes)
            .then_with(|| a.group_id.cmp(&b.group_id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AttributionSignal, Confidence, Group, GroupKind, GroupTotals, Measured, MemBreakdown, Member, ProcId,
    };
    use crate::units::MIB;

    fn mk_proc(pid: u32, name: &str, args: &[&str], mib: u64, idle_s: u64) -> Process {
        Process {
            id: ProcId::new(pid, 1),
            name: name.into(),
            cmdline: args.iter().map(|s| (*s).to_string()).collect(),
            mem: MemBreakdown {
                footprint_or_pss: Measured::exact(mib * MIB, "test"),
                ..Default::default()
            },
            idle_for_s: Measured::exact(idle_s, "test"),
            cpu_pct: Measured::exact(0.1, "test"),
            ..Default::default()
        }
    }

    #[test]
    fn classifies_chromium_electron_webkit_and_firefox_helpers() {
        let gpu = mk_proc(
            10,
            "Google Chrome Helper",
            &["chrome", "--type=gpu-process"],
            400,
            0,
        );
        assert_eq!(process_subrole(&gpu), Some("GPU Process"));

        let ext = mk_proc(
            11,
            "Code Helper",
            &["code", "--type=renderer", "--extensionProcess"],
            650,
            0,
        );
        assert_eq!(process_subrole(&ext), Some("Extension Host"));

        let net = mk_proc(
            12,
            "chrome.exe",
            &[
                "chrome.exe",
                "--type=utility",
                "--utility-sub-type=network.mojom.NetworkService",
            ],
            120,
            0,
        );
        assert_eq!(process_subrole(&net), Some("Network Service"));

        let safari_tab = mk_proc(13, "com.apple.WebKit.WebContent", &[], 512, 900);
        assert_eq!(process_subrole(&safari_tab), Some("WebContent Tab"));

        let ff_tab = mk_proc(14, "firefox", &["firefox", "-contentproc", "tab"], 310, 600);
        assert_eq!(process_subrole(&ff_tab), Some("WebContent Tab"));

        let main = mk_proc(1, "Google Chrome", &["/Applications/Google Chrome.app"], 250, 0);
        assert_eq!(process_subrole(&main), None);
    }

    #[test]
    fn aggregates_browser_app_breakdown_and_idle_renderers() {
        let p_main = mk_proc(1, "Google Chrome", &["chrome"], 200, 0);
        let p_gpu = mk_proc(2, "Chrome Helper", &["chrome", "--type=gpu-process"], 500, 0);
        let p_tab1 = mk_proc(3, "Chrome Helper", &["chrome", "--type=renderer"], 800, 1200);
        let p_tab2 = mk_proc(4, "Chrome Helper", &["chrome", "--type=renderer"], 300, 10);

        let mut s = Snapshot {
            processes: vec![p_main, p_gpu, p_tab1, p_tab2],
            ..Default::default()
        };
        s.groups.push(Group {
            id: "app:chrome".into(),
            kind: GroupKind::App,
            label: "Google Chrome".into(),
            members: (1..=4)
                .map(|pid| Member {
                    id: ProcId::new(pid, 1),
                    confidence: Confidence::High,
                    via: AttributionSignal::Responsible,
                })
                .collect(),
            totals: GroupTotals {
                footprint: Measured::exact(1800 * MIB, "test"),
                process_count: 4,
                ..Default::default()
            },
            ..Default::default()
        });

        let apps = browser_breakdowns(&s);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].label, "Google Chrome");
        assert_eq!(apps[0].idle_renderer_count, 1);
        assert_eq!(apps[0].idle_renderer_bytes, 800 * MIB);
        assert_eq!(apps[0].roles[0].role, "Renderer");
        assert_eq!(apps[0].roles[0].bytes, 1100 * MIB);
        assert_eq!(apps[0].roles[1].role, "GPU Process");
    }
}
