//! `oomtop guard` — Memory Pressure Watchdog & Native Desktop Alerting (also shared with TUI `0 Tools`).

use super::{json_pretty, out, Ctx};
use crate::GuardArgs;
use anyhow::Result;
use oomtop_adapters::{execute_gentle, gentle_actions};
use oomtop_core::headroom::{compute, HeadroomConfig};
use oomtop_core::provider::SnapshotProvider;
use oomtop_core::units::{format_bytes, format_duration, UnitSystem};
use oomtop_core::{PressureLevel, Snapshot};
use serde::{Deserialize, Serialize};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ALERT_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardCheck {
    pub triggered: bool,
    pub severity: String,
    pub title: String,
    pub message: String,
    pub unloaded_models: Vec<String>,
}

/// Evaluates `s` for imminent OOM or Critical pressure, optionally performing gentle API-only idle model
/// unloads (never sending process kill signals).
pub fn evaluate_guard(
    s: &Snapshot,
    h_cfg: &HeadroomConfig,
    units: UnitSystem,
    warn_eta_s: u64,
    auto_unload_models: bool,
    allow_live_unload: bool,
) -> GuardCheck {
    let h = compute(s, h_cfg);
    let fmt_b = |b: u64| format_bytes(b, units, 1);

    let critical_pressure = s.memory.pressure.value == Some(PressureLevel::Critical);
    let urgent_eta = s.oom.forecast.as_ref().filter(|f| f.eta_s <= warn_eta_s);
    let tight_warn =
        s.memory.pressure.value == Some(PressureLevel::Warn) && h.headroom.is_some_and(|r| r < 0);

    if !critical_pressure && urgent_eta.is_none() && !tight_warn {
        return GuardCheck {
            triggered: false,
            severity: "ok".into(),
            title: "Memory healthy".into(),
            message: format!(
                "Pressure normal · available {}",
                h.available_now.value.map(&fmt_b).unwrap_or_else(|| "n/a".into())
            ),
            unloaded_models: Vec::new(),
        };
    }

    let mut unloaded_models = Vec::new();
    if (critical_pressure || urgent_eta.is_some()) && auto_unload_models && allow_live_unload {
        for ms in &s.model_servers {
            let busy = ms.busy.value == Some(true) || ms.queue.value.unwrap_or(0) > 0;
            if busy || ms.models.is_empty() {
                continue;
            }
            for act in gentle_actions(ms) {
                if execute_gentle(&act, Duration::from_secs(2)).is_ok() {
                    unloaded_models.push(act.describe());
                }
            }
        }
    }

    let (severity, title) = if critical_pressure || urgent_eta.is_some() {
        ("critical", "oomtop: Imminent Memory Pressure")
    } else {
        ("warn", "oomtop: Memory Tight")
    };

    let mut parts = Vec::new();
    if let Some(f) = urgent_eta {
        parts.push(format!("OOM ETA ~{}", format_duration(f.eta_s)));
    }
    if critical_pressure {
        parts.push("pressure CRITICAL".into());
    } else if tight_warn {
        parts.push("below safety margin".into());
    }
    if let Some(av) = h.available_now.value {
        parts.push(format!("{} available", fmt_b(av)));
    }
    if let Some(v) = &s.oom.likely_victim {
        parts.push(format!("likely victim: {}", v.name));
    }
    if !unloaded_models.is_empty() {
        parts.push(format!("gently unloaded {}", unloaded_models.join(", ")));
    }

    GuardCheck {
        triggered: true,
        severity: severity.into(),
        title: title.into(),
        message: parts.join(" · "),
        unloaded_models,
    }
}

/// Sends a native OS desktop notification without ever interpolating untrusted strings into a shell.
pub fn send_desktop_notification(title: &str, body: &str) -> bool {
    let clean = |s: &str| -> String { s.chars().filter(|c| !c.is_control()).take(220).collect() };
    let t = clean(title);
    let b = clean(body);

    #[cfg(target_os = "macos")]
    {
        Command::new("osascript")
            .args([
                "-e",
                "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run",
                "--",
                &t,
                &b,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("notify-send")
            .args(["--app-name=oomtop", "--urgency=critical", &t, &b])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    }

    #[cfg(target_os = "windows")]
    {
        let script = "[void][System.Reflection.Assembly]::LoadWithPartialName('System.Windows.Forms'); \
                      $n = New-Object System.Windows.Forms.NotifyIcon; \
                      $n.Icon = [System.Drawing.SystemIcons]::Warning; \
                      $n.Visible = $true; \
                      $n.ShowBalloonTip(5000, $env:OOMTOP_ALERT_TITLE, $env:OOMTOP_ALERT_BODY, [System.Windows.Forms.ToolTipIcon]::Warning);";
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("OOMTOP_ALERT_TITLE", &t)
            .env("OOMTOP_ALERT_BODY", &b)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (t, b);
        false
    }
}

pub fn run(ctx: &Ctx, a: GuardArgs) -> Result<i32> {
    let mut e = ctx.engine(a.once)?;
    let h_cfg = e.headroom_config();
    let warn_eta_s = a.warn_eta.as_secs().max(5);
    let interval = a.interval.max(Duration::from_millis(500));
    let allow_live = e.is_live();
    let mut last_alert: Option<Instant> = None;

    loop {
        let s = e.snapshot();
        let chk = evaluate_guard(
            &s,
            &h_cfg,
            ctx.units(),
            warn_eta_s,
            a.auto_unload_models,
            allow_live,
        );

        if chk.triggered {
            let cooldown_ok = last_alert.is_none_or(|t| t.elapsed() >= ALERT_COOLDOWN);
            if cooldown_ok && !a.no_notify && allow_live {
                let _ = send_desktop_notification(&chk.title, &chk.message);
                last_alert = Some(Instant::now());
            }
        }

        if a.json {
            out(&json_pretty(&chk)?);
        } else if chk.triggered || a.once {
            out(&format!(
                "[{}] {}: {}\n",
                chk.severity.to_uppercase(),
                chk.title,
                chk.message
            ));
        }

        if a.once || e.replay_done() {
            return Ok(0);
        }
        std::thread::sleep(interval);
    }
}
