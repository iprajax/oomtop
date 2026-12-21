//! Renderers for `9 Clean` (`View::Clean`) and `0 Tools` (`View::Tools`).
//!
//! Strictly honors `oomtop` rendering invariants: semantic `Palette` tokens only, zero background fills
//! (`Color::Reset`), zero emoji codepoints, ASCII-clean fallback via `Glyphs`, and overflow-free layout
//! across 60..300 columns.

use super::views::{finish, kind_token, marker, sp};
use super::{put, rjust, rule, Ctx};
use crate::app::{CleanRowInfo, ConfirmInline, RowKey};
use crate::layout::{scroll_offset, Regions};
use crate::toolkit::ToolKind;
use oomtop_core::browser::browser_breakdowns;
use oomtop_core::clean::CleanScope;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

fn check_box(c: &Ctx, checked: bool) -> &'static str {
    match (checked, c.g.ascii) {
        (true, true) => "[x]",
        (true, false) => "[✓]",
        (false, _) => "[ ]",
    }
}

fn confirm_line_if_here(c: &Ctx, key: &RowKey, w: usize) -> Option<Line<'static>> {
    let conf = c.app.confirm.as_ref()?;
    if conf.row.as_ref() != Some(key) {
        return None;
    }
    let full = format!(" {} {}", c.g.warn, conf.prompt);
    let (text, how) = if full.width() <= w {
        (full, ConfirmInline::Full)
    } else {
        (format!(" {} {}", c.g.warn, conf.question), ConfirmInline::Clipped)
    };
    c.app.confirm_inline.set(how);
    Some(Line::from(sp(
        c.fit(&text, w),
        c.t("state.warn").add_modifier(Modifier::REVERSED),
    )))
}

/// Renders `9 Clean` — interactive CCleaner-style checkbox sweep for RAM groups, Disk caches, and idle VMs.
pub(crate) fn render_clean(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    if area.height == 0 {
        return;
    }
    let app = c.app;
    let f = &app.fmt;
    let w = area.width as usize;
    let mut y = area.y;

    let catalog = app.clean_catalog();
    let (checked_count, checked_ram, checked_disk) = app.clean_checked_totals(&catalog);
    let scope_txt = match app.clean_scope {
        CleanScope::Safe => "safe",
        CleanScope::Aggressive => "aggressive",
    };
    let headroom_now = app.headroom.headroom.unwrap_or(0);
    let headroom_after = headroom_now.saturating_add(checked_ram as i64);
    let fmt_signed = |v: i64| {
        if v < 0 {
            format!("-{}", f.bytes(v.unsigned_abs()))
        } else {
            f.bytes(v as u64)
        }
    };

    let right = format!(
        "space toggle {} a all {} c clean all {} A scope {} enter clean {} r rescan",
        c.g.sep, c.g.sep, c.g.sep, c.g.sep, c.g.sep
    );
    put(
        buf,
        area,
        y,
        &rule(c, &format!("Smart Clean ({scope_txt})"), &right, w),
    );
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let summary = format!(
        "   Checked: {} item{} {} {}{} RAM + {} Disk {} Headroom: {} -> {}",
        checked_count,
        if checked_count == 1 { "" } else { "s" },
        c.g.sep,
        c.g.approx,
        f.bytes(checked_ram),
        f.bytes(checked_disk),
        c.g.sep,
        fmt_signed(headroom_now),
        fmt_signed(headroom_after),
    );
    put(
        buf,
        area,
        y,
        &Line::from(sp(c.fit(&summary, w), c.t("ui.accent"))),
    );
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let hdr = clean_header(c, w);
    super::put_header(buf, area, y, &hdr, regions);
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let list_h = (area.y + area.height).saturating_sub(y) as usize;
    if app.rows.is_empty() {
        let msg = "   Machine is clean — no unwanted RAM orphans, idle daemons, caches or idle VMs found (press A for aggressive or r to rescan).";
        put(buf, area, y, &Line::from(sp(c.fit(msg, w), c.t("state.ok"))));
        return;
    }

    let off = scroll_offset(app.list_offset.get(), app.selected, list_h, app.rows.len());
    app.list_offset.set(off);
    let end = (off + list_h).min(app.rows.len());

    for (slot_i, row_idx) in (off..end).enumerate() {
        let row = &app.rows[row_idx];
        let selected = row_idx == app.selected;
        if let Some(cline) = confirm_line_if_here(c, &row.key, w) {
            put(buf, area, y + slot_i as u16, &cline);
            continue;
        }
        let RowKey::CleanItem(id) = &row.key else {
            continue;
        };
        let Some(info) = catalog.iter().find(|it| &it.id == id) else {
            continue;
        };
        let checked = app.clean_checked.contains(id);
        let line = render_clean_row(c, row, info, checked, selected, w);
        put(buf, area, y + slot_i as u16, &line);
    }
    regions.list = Some((Rect::new(area.x, y, area.width, (end - off) as u16), off));
}

fn render_clean_row(
    c: &Ctx,
    row: &crate::app::Row,
    info: &CleanRowInfo,
    checked: bool,
    selected: bool,
    w: usize,
) -> Line<'static> {
    let f = &c.app.fmt;
    let mut spans = vec![marker(c, row, selected)];
    let cb = check_box(c, checked);
    let cb_tok = if checked { "state.ok" } else { "ui.muted" };
    spans.push(sp(format!("{cb}  "), c.t(cb_tok)));

    let area_tok = match info.area {
        "RAM" => "kind.daemon",
        "DISK" => "kind.model",
        _ => "kind.sandbox",
    };

    if w >= 100 {
        spans.push(sp(
            format!("{:<10} ", c.fit(info.area_badge.as_str(), 10)),
            c.t(area_tok),
        ));
        spans.push(sp(format!("{} ", c.fit(&info.label, 30)), c.t("ui.text")));
        spans.push(sp(
            format!(
                "{}  ",
                rjust(&format!("{}{}", c.g.approx, f.bytes(info.bytes)), 10)
            ),
            c.t("text.number"),
        ));
        let rem = w.saturating_sub(3 + 5 + 11 + 31 + 12);
        spans.push(sp(c.fit(&info.reason, rem), c.t("ui.muted")));
    } else {
        let name_w = w.saturating_sub(3 + 5 + 10 + 16).max(10);
        let title = format!("[{}] {}", info.area, info.label);
        spans.push(sp(format!("{} ", c.fit(&title, name_w)), c.t("ui.text")));
        spans.push(sp(
            format!("{} ", rjust(&f.bytes(info.bytes), 8)),
            c.t("text.number"),
        ));
        let rem = w.saturating_sub(3 + 5 + name_w + 1 + 9);
        spans.push(sp(c.fit(&info.reason, rem), c.t("ui.muted")));
    }
    finish(c, spans, w, selected)
}

fn clean_header(c: &Ctx, w: usize) -> super::HeaderLine {
    let mut spans: Vec<Span<'static>> = vec![Span::raw("   ")];
    let mut hits = Vec::new();
    let mut x = 3usize;
    let push_col = |spans: &mut Vec<Span<'static>>,
                    hits: &mut Vec<(u16, u16, String)>,
                    x: &mut usize,
                    title: &str,
                    id: &str,
                    width: usize,
                    right: bool,
                    trail: usize| {
        if width == 0 {
            return;
        }
        let (txt, st) = super::format_header_cell(c, title, id, width, right);
        spans.push(sp(txt, st));
        hits.push((*x as u16, width as u16, id.to_string()));
        *x += width;
        if trail > 0 {
            spans.push(Span::raw(" ".repeat(trail)));
            *x += trail;
        }
    };
    if w >= 100 {
        push_col(&mut spans, &mut hits, &mut x, "SEL", "sel", 4, false, 1);
        push_col(&mut spans, &mut hits, &mut x, "AREA", "area", 10, false, 1);
        push_col(&mut spans, &mut hits, &mut x, "TARGET", "target", 30, false, 1);
        push_col(&mut spans, &mut hits, &mut x, "RECOVER", "recover", 10, true, 2);
        let rem = w.saturating_sub(x).max(6);
        push_col(
            &mut spans,
            &mut hits,
            &mut x,
            "WHY SAFE / DETAILS",
            "why",
            rem,
            false,
            0,
        );
    } else {
        let name_w = w.saturating_sub(3 + 5 + 10 + 16).max(10);
        push_col(&mut spans, &mut hits, &mut x, "SEL", "sel", 4, false, 1);
        push_col(
            &mut spans, &mut hits, &mut x, "TARGET", "target", name_w, false, 1,
        );
        push_col(&mut spans, &mut hits, &mut x, "RECOVER", "recover", 8, true, 1);
        let rem = w.saturating_sub(x).max(4);
        push_col(&mut spans, &mut hits, &mut x, "WHY", "why", rem, false, 0);
    }
    if x < w {
        spans.push(Span::raw(" ".repeat(w - x)));
    }
    super::HeaderLine {
        line: Line::from(spans),
        hits,
    }
}

/// Renders `0 Tools` — unified interactive hub for every extra command inside `oomtop`.
pub(crate) fn render_tools(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    if area.height == 0 {
        return;
    }
    match c.app.active_tool {
        None => render_tools_hub(c, buf, area, regions),
        Some(tool) => render_active_tool(c, buf, area, regions, tool),
    }
}

fn render_tools_hub(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    let app = c.app;
    let f = &app.fmt;
    let w = area.width as usize;
    let mut y = area.y;

    let right = format!("enter open {} ^K/: command {} r refresh", c.g.sep, c.g.sep);
    put(
        buf,
        area,
        y,
        &rule(
            c,
            "Tools & Diagnostics Hub (all CLI commands built-in)",
            &right,
            w,
        ),
    );
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let hdr = if w >= 100 {
        format!(
            "   {:<36} {:<24} {}",
            "TOOL", "LIVE SUMMARY", "EQUIVALENT / ACTION"
        )
    } else {
        format!("   {:<30} {}", "TOOL", "SUMMARY")
    };
    put(buf, area, y, &Line::from(sp(c.fit(&hdr, w), c.t("text.label"))));
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let list_h = (area.y + area.height).saturating_sub(y) as usize;
    let off = scroll_offset(app.list_offset.get(), app.selected, list_h, app.rows.len());
    app.list_offset.set(off);
    let end = (off + list_h).min(app.rows.len());

    let catalog = app.clean_catalog();
    let (_, clean_ram, clean_disk) = app.clean_checked_totals(&catalog);
    let browsers = browser_breakdowns(&app.snapshot);
    let stale_n = app
        .snapshot
        .groups
        .iter()
        .filter(|g| g.staleness.stale && !g.is_self && !g.protected)
        .count();

    for (slot_i, row_idx) in (off..end).enumerate() {
        let row = &app.rows[row_idx];
        let selected = row_idx == app.selected;
        let RowKey::ToolHub(kind) = row.key else {
            continue;
        };
        let summary = match kind {
            ToolKind::SmartClean => format!(
                "{}{} RAM + {} Disk",
                c.g.approx,
                f.bytes(clean_ram),
                f.bytes(clean_disk)
            ),
            ToolKind::Startup => {
                let n = app.toolkit_data.startup_items.len();
                let en = app
                    .toolkit_data
                    .startup_items
                    .iter()
                    .filter(|s| s.enabled)
                    .count();
                if n == 0 {
                    "press enter to scan".into()
                } else {
                    format!("{en}/{n} enabled")
                }
            }
            ToolKind::ModelSlimmer => {
                if app.toolkit_data.slim_models.is_empty() && !app.disk_models.is_empty() {
                    format!("{} indexed models", app.disk_models.len())
                } else if app.toolkit_data.slim_reclaimable > 0 {
                    format!("save {}", f.bytes(app.toolkit_data.slim_reclaimable))
                } else if !app.toolkit_data.slim_models.is_empty() {
                    format!("{} models checked", app.toolkit_data.slim_models.len())
                } else {
                    "duplicates + fit advisor".into()
                }
            }
            ToolKind::VmsAndBrowsers => format!(
                "{} VMs {} {} browser/Electron apps",
                app.toolkit_data.vm_items.len(),
                c.g.sep,
                browsers.len()
            ),
            ToolKind::FlightRecorder => {
                let kills = app.snapshot.oom.recent_kills.len();
                if kills > 0 {
                    format!("{} {kills} OOM kill(s)", c.g.warn)
                } else {
                    format!("{} frames", app.toolkit_data.flight.frames_recorded)
                }
            }
            ToolKind::Reservations => {
                let n = app.toolkit_data.reservations.len();
                if n == 0 {
                    "0 active leases".into()
                } else {
                    let sum: u64 = app.toolkit_data.reservations.iter().map(|r| r.bytes).sum();
                    format!("{n} active ({})", f.bytes(sum))
                }
            }
            ToolKind::PressureGuard => {
                if app.toolkit_data.guard_enabled {
                    if app.toolkit_data.guard_auto_unload {
                        "ON (alerts + gentle unload)".into()
                    } else {
                        "ON (desktop alerts)".into()
                    }
                } else {
                    "OFF (press enter to arm)".into()
                }
            }
            ToolKind::Stale => format!(
                "{stale_n} stale {} {} cohorts {} {} dups",
                c.g.sep,
                app.snapshot.cohorts.len(),
                c.g.sep,
                app.snapshot.duplicates.len()
            ),
            ToolKind::Ports => format!(
                "{} listeners {} {} findings",
                app.snapshot.net.listeners.len(),
                c.g.sep,
                app.snapshot.net.findings.len()
            ),
            ToolKind::Doctor => {
                let ok_n = app
                    .snapshot
                    .source_status
                    .values()
                    .filter(|st| matches!(st, oomtop_core::SourceStatus::Available))
                    .count();
                format!("{}/{} sources healthy", ok_n, app.snapshot.source_status.len())
            }
        };

        let mut spans = vec![marker(c, row, selected)];
        if w >= 100 {
            spans.push(sp(format!("{} ", c.fit(kind.title(), 35)), c.t("ui.text")));
            spans.push(sp(format!("{} ", c.fit(&summary, 23)), c.t("ui.accent")));
            let rem = w.saturating_sub(3 + 36 + 24);
            let tail = format!(":{}  ({})", kind.id(), kind.cli_equiv());
            spans.push(sp(c.fit(&tail, rem), c.t("ui.muted")));
        } else {
            let t_w = w.saturating_sub(3 + 22).max(12);
            spans.push(sp(format!("{} ", c.fit(kind.title(), t_w)), c.t("ui.text")));
            let rem = w.saturating_sub(3 + t_w + 1);
            spans.push(sp(c.fit(&summary, rem), c.t("ui.accent")));
        }
        put(buf, area, y + slot_i as u16, &finish(c, spans, w, selected));
    }
    regions.list = Some((Rect::new(area.x, y, area.width, (end - off) as u16), off));
}

fn render_active_tool(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions, tool: ToolKind) {
    let app = c.app;
    let f = &app.fmt;
    let w = area.width as usize;
    let mut y = area.y;

    let hint = match tool {
        ToolKind::Startup => format!(
            "space/x toggle user item {} r rescan {} esc back",
            c.g.sep, c.g.sep
        ),
        ToolKind::ModelSlimmer => format!("x delete safe dup/cold {} r rescan {} esc back", c.g.sep, c.g.sep),
        ToolKind::VmsAndBrowsers => format!("x stop selected VM {} r rescan {} esc back", c.g.sep, c.g.sep),
        ToolKind::Reservations => format!(
            "n +4GiB lease {} x release {} c clear all {} esc back",
            c.g.sep, c.g.sep, c.g.sep
        ),
        ToolKind::PressureGuard => format!(
            "space toggle ON/OFF {} a toggle auto-unload {} esc back",
            c.g.sep, c.g.sep
        ),
        ToolKind::Stale => format!("enter inspect on Home {} esc back", c.g.sep),
        _ => format!("r refresh {} esc back to Tools", c.g.sep),
    };
    put(buf, area, y, &rule(c, tool.title(), &hint, w));
    y += 1;
    if y >= area.y + area.height {
        return;
    }

    let sub = app.tool_subtitle(tool);
    if !sub.is_empty() {
        put(
            buf,
            area,
            y,
            &Line::from(sp(c.fit(&format!("   {sub}"), w), c.t("ui.accent"))),
        );
        y += 1;
        if y >= area.y + area.height {
            return;
        }
    }

    let lines = app.tool_display_rows(tool);
    if lines.is_empty() {
        let empty = "   No entries found (press r to refresh or esc to return to Tools).";
        put(buf, area, y, &Line::from(sp(c.fit(empty, w), c.t("ui.muted"))));
        return;
    }

    let list_h = (area.y + area.height).saturating_sub(y) as usize;
    let total = app.rows.len().max(lines.len());
    let off = scroll_offset(app.list_offset.get(), app.selected, list_h, total);
    app.list_offset.set(off);
    let end = (off + list_h).min(lines.len());

    for (slot_i, idx) in (off..end).enumerate() {
        let selected = idx == app.selected;
        if let Some(row) = app.rows.get(idx) {
            if let Some(cline) = confirm_line_if_here(c, &row.key, w) {
                put(buf, area, y + slot_i as u16, &cline);
                continue;
            }
            let (badge, badge_tok, main_txt, right_txt, detail_txt) = &lines[idx];
            let mut spans = vec![marker(c, row, selected)];
            if !badge.is_empty() {
                spans.push(sp(format!("{} ", badge), c.t(badge_tok)));
            }
            if w >= 100 {
                let b_w = if badge.is_empty() { 0 } else { badge.width() + 1 };
                spans.push(sp(format!("{} ", c.fit(main_txt, 34)), c.t("ui.text")));
                spans.push(sp(format!("{}  ", rjust(right_txt, 11)), c.t("text.number")));
                let rem = w.saturating_sub(3 + b_w + 35 + 13);
                spans.push(sp(c.fit(detail_txt, rem), c.t("ui.muted")));
            } else {
                let b_w = if badge.is_empty() { 0 } else { badge.width() + 1 };
                let m_w = w.saturating_sub(3 + b_w + 11).max(10);
                spans.push(sp(format!("{} ", c.fit(main_txt, m_w)), c.t("ui.text")));
                spans.push(sp(rjust(right_txt, 9), c.t("text.number")));
            }
            let _ = f;
            put(buf, area, y + slot_i as u16, &finish(c, spans, w, selected));
        } else {
            let (_, tok, main_txt, _, _) = &lines[idx];
            let spans: Vec<Span<'static>> = vec![sp(c.fit(&format!("   {main_txt}"), w), c.t(tok))];
            put(buf, area, y + slot_i as u16, &Line::from(spans));
        }
    }
    let _ = kind_token(oomtop_core::GroupKind::Other);
    regions.list = Some((Rect::new(area.x, y, area.width, (end - off) as u16), off));
}
