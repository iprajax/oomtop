//! `oomtop startup` — Cross-platform Startup & Login Bloat Manager.

use super::{json_pretty, out, Ctx};
use crate::StartupArgs;
use anyhow::{anyhow, Result};
use oomtop_adapters::startup::{scan_startup, toggle_startup, StartupScope};
use oomtop_adapters::HostEnv;
use oomtop_core::provider::SnapshotProvider;

pub fn run(ctx: &Ctx, a: StartupArgs) -> Result<i32> {
    let env = HostEnv::from_env();
    let mut e = ctx.engine(true)?;
    let s = e.snapshot();
    let mut items = scan_startup(&s, &env);

    if let Some(target) = a.disable.as_deref() {
        let msg = toggle_startup(&items, target, false, &env).map_err(|err| anyhow!(err))?;
        if a.json {
            out(&json_pretty(
                &serde_json::json!({ "ok": true, "action": "disabled", "message": msg }),
            )?);
        } else {
            out(&format!("{msg}\n"));
        }
        return Ok(0);
    }
    if let Some(target) = a.enable.as_deref() {
        let msg = toggle_startup(&items, target, true, &env).map_err(|err| anyhow!(err))?;
        if a.json {
            out(&json_pretty(
                &serde_json::json!({ "ok": true, "action": "enabled", "message": msg }),
            )?);
        } else {
            out(&format!("{msg}\n"));
        }
        return Ok(0);
    }

    if a.user_only {
        items.retain(|i| i.scope == StartupScope::User);
    }

    if a.json {
        out(&json_pretty(&items)?);
        return Ok(0);
    }

    if items.is_empty() {
        out("No startup or login items detected.\n");
        return Ok(0);
    }

    let enabled_n = items.iter().filter(|i| i.enabled).count();
    let live_ram: u64 = items.iter().filter(|i| i.enabled).map(|i| i.live_bytes).sum();
    let broken_n = items.iter().filter(|i| i.broken_target).count();

    out(&format!(
        "Startup & Login Audit: {} items ({} enabled) · live footprint ≈{}{}\n",
        items.len(),
        enabled_n,
        ctx.fmt(live_ram),
        if broken_n > 0 {
            format!(" · {broken_n} broken target(s)")
        } else {
            String::new()
        }
    ));

    for it in &items {
        let state = if it.enabled { "[ON] " } else { "[OFF]" };
        let scope = match it.scope {
            StartupScope::User => "user",
            StartupScope::System => "sys ",
        };
        let ram = if it.live_bytes > 0 {
            ctx.fmt(it.live_bytes)
        } else {
            "—".into()
        };
        let mut flags = Vec::new();
        if it.keep_alive {
            flags.push("keep-alive".to_string());
        }
        if it.broken_target {
            flags.push("BROKEN BINARY".to_string());
        }
        if let Some(d) = it.duty_pct {
            flags.push(format!("duty {d:.1}%"));
        }
        let extra = if flags.is_empty() {
            String::new()
        } else {
            format!(" · {}", flags.join(", "))
        };
        out(&format!(
            "  {} {:<4} {:>10}  {:<15}  {}{}\n",
            state,
            scope,
            ram,
            it.kind.title(),
            it.label,
            extra
        ));
    }
    out("\nTip: disable a user login item with `oomtop startup --disable <label>` (or inside `oomtop` -> `0 Tools`).\n");
    Ok(0)
}
