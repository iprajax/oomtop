//! `oomtop reserve` — Cross-agent short-lived memory/VRAM reservations.

use super::{json_pretty, out, usage, Ctx};
use crate::ReserveArgs;
use anyhow::{anyhow, Result};

fn default_owner() -> String {
    std::env::var("OOMTOP_AGENT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("USER").ok())
        .or_else(|| std::env::var("USERNAME").ok())
        .unwrap_or_else(|| format!("pid-{}", std::process::id()))
}

pub fn run(ctx: &Ctx, a: ReserveArgs) -> Result<i32> {
    if ctx.replaying() {
        return Err(anyhow!(
            "reservations cannot be modified while replaying a fixture"
        ));
    }
    let mut db = ctx
        .state()
        .ok_or_else(|| anyhow!("state database is unavailable"))?;
    let now_ms = oomtop_collect::now_ms();

    if let Some(key) = a.release.as_deref() {
        let count = db.release_reservation(key)?;
        let active = db.active_reservations(now_ms)?;
        if a.json {
            out(&json_pretty(&serde_json::json!({
                "action": "released",
                "released_count": count,
                "active": active,
            }))?);
        } else {
            out(&format!(
                "Released {count} reservation(s) matching '{key}' ({} active remaining).\n",
                active.len()
            ));
        }
        return Ok(0);
    }

    if a.need.is_some() || a.gpu.is_some() {
        let bytes = a.need.unwrap_or(0);
        let gpu_bytes = a.gpu.unwrap_or(0);
        if bytes == 0 && gpu_bytes == 0 {
            return usage("--need or --gpu must be greater than 0");
        }
        let owner = a.owner.unwrap_or_else(default_owner);
        let ttl_s = a.ttl.as_secs().clamp(5, 3600);
        let lease = db.reserve_memory(&owner, bytes, gpu_bytes, ttl_s, &a.note, now_ms)?;
        if a.json {
            out(&json_pretty(&lease)?);
        } else {
            let left_s = lease.expires_ms.saturating_sub(now_ms).div_ceil(1000);
            out(&format!(
                "Reserved {} RAM{} for '{}' (id: {}, expires in {}s).\nRelease early with: oomtop reserve --release {}\n",
                ctx.fmt(lease.bytes),
                if lease.gpu_bytes > 0 {
                    format!(" + {} GPU", ctx.fmt(lease.gpu_bytes))
                } else {
                    String::new()
                },
                lease.owner,
                lease.id,
                left_s,
                lease.id
            ));
        }
        return Ok(0);
    }

    let _ = a.list;
    let active = db.active_reservations(now_ms)?;
    if a.json {
        out(&json_pretty(&active)?);
        return Ok(0);
    }
    if active.is_empty() {
        out("No active memory reservations.\n");
        return Ok(0);
    }
    let total_ram: u64 = active.iter().map(|r| r.bytes).sum();
    let total_gpu: u64 = active.iter().map(|r| r.gpu_bytes).sum();
    out(&format!(
        "Active memory reservations: {} ({} RAM{})\n",
        active.len(),
        ctx.fmt(total_ram),
        if total_gpu > 0 {
            format!(", {} GPU", ctx.fmt(total_gpu))
        } else {
            String::new()
        }
    ));
    for r in &active {
        let left_s = r.expires_ms.saturating_sub(now_ms).div_ceil(1000);
        let note = if r.note.is_empty() {
            String::new()
        } else {
            format!(" · {}", r.note)
        };
        out(&format!(
            "  {:<12}  owner {:<14}  RAM {:>9}  GPU {:>9}  {:>4}s left{}\n",
            r.id,
            r.owner,
            ctx.fmt(r.bytes),
            ctx.fmt(r.gpu_bytes),
            left_s,
            note
        ));
    }
    Ok(0)
}
