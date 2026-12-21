//! Time-and-place views (UX §2, SPEC §5): 7 Map (treemap of groups), 8 Network (findings, ports, tunnels,
//! client × server matrix), the Timeline's lifelines and strata modes, the Sandboxes isolation panel
//! (cluster tree with limit gauges, limits by urgency, VM slack, stale containers, namespace sets) and the
//! rows of pivot buckets and listeners.
//!
//! Every section says plainly when its data was not collected; nothing is drawn from a guess.

use super::views::{
    action_hints, details_height, details_pane, finish, kind_token, list, marker, mem_text, simple, sp,
};
use super::{put, rjust, rule, Ctx};
use crate::app::{NetFocus, Row, RowKey, View};
use crate::layout::{scroll_offset, Regions};
use crate::viz::{self, Viz};
use oomtop_core::headroom::is_reclaim_candidate;
use oomtop_core::net::{BindScope, FindingKind};
use oomtop_core::units::format_duration;
use oomtop_core::{Group, Process};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

type L = Line<'static>;

fn muted(c: &Ctx, text: String, w: usize) -> L {
    Line::from(sp(c.fit(&text, w), c.t("ui.muted")))
}

/// A group's processes for the Map's nested boxes: same-named ones (browser helpers, workers) share one box
/// labelled `name ×n`.
fn map_parts(app: &crate::app::App, g: &Group) -> Vec<(String, f64)> {
    let mut by_name: Vec<(String, f64, usize)> = Vec::new();
    for p in g.members.iter().filter_map(|m| app.process(m.id)) {
        let Some(b) = p.mem.footprint_or_pss.value else {
            continue;
        };
        match by_name.iter_mut().find(|(n, _, _)| *n == p.name) {
            Some(e) => {
                e.1 += b as f64;
                e.2 += 1;
            }
            None => by_name.push((p.name.clone(), b as f64, 1)),
        }
    }
    by_name
        .into_iter()
        .map(|(n, v, k)| (if k > 1 { format!("{n} ×{k}") } else { n }, v))
        .collect()
}

/// Staleness 0..=1 of a group for hatching: the staleness score when ages were collected, else idle time
/// against 6 h (an idle group is not "fresh" just because its age is unknown).
pub(super) fn stale_of(g: &Group) -> f64 {
    if !oomtop_core::staleness::not_collected(&g.age_s) {
        g.staleness.score
    } else if g.idle {
        (g.idle_for_s.unwrap_or(0) as f64 / 21_600.0).min(1.0)
    } else {
        0.0
    }
}

fn proc_stale(p: &Process) -> f64 {
    match p.idle_for_s.value {
        Some(s) if s >= 600 => (s as f64 / 21_600.0).min(1.0),
        _ => 0.0,
    }
}

// -------------------------------------------------------------------------------------------------------
// Pivot buckets (Home, `b`)
// -------------------------------------------------------------------------------------------------------

pub(super) fn bucket_row(c: &Ctx, key: &str, row: &Row, selected: bool, w: usize) -> L {
    let app = c.app;
    let Some(b) = app.buckets.iter().find(|b| b.key == key) else {
        return Line::default();
    };
    let open = app.open_buckets.contains(key);
    // `+` closed / `−` open (the row marker already uses ▸ for the selection)
    let glyph = match (open, c.g.ascii) {
        (true, false) => "−",
        (true, true) => "-",
        (false, _) => "+",
    };
    let t = &b.totals;
    let mem = b
        .group_ids
        .iter()
        .filter_map(|id| app.group(id))
        .filter_map(|g| g.totals.footprint.value)
        .sum::<u64>();
    let mut facts = vec![format!(
        "{} group{}",
        b.group_ids.len(),
        if b.group_ids.len() == 1 { "" } else { "s" }
    )];
    if w >= 80 {
        facts.push(format!("{} proc", t.process_count));
    }
    if t.stale_count > 0 {
        facts.push(format!("{} stale", t.stale_count));
    } else if t.idle_count > 0 {
        facts.push(format!("{} idle", t.idle_count));
    }
    if let Some(r) = t.idle_rent_gib_h.value.filter(|r| w >= 100 && *r >= 0.05) {
        facts.push(format!("rent {r:.1} GiB·h"));
    }
    let facts = facts.join(&format!(" {} ", c.g.sep));
    let mem = app.fmt.bytes(mem);
    let right = format!("  {facts}  {}", rjust(&mem, 8));
    let name_w = w.saturating_sub(3 + 2 + right.width());
    let spans = vec![
        marker(c, row, selected),
        sp(format!("{glyph} "), c.t("ui.accent")),
        sp(c.fit(&b.label, name_w), c.t("text.label")),
        sp(right, c.t("ui.muted")),
    ];
    finish(c, spans, w, selected)
}

pub(super) fn bucket_details(c: &Ctx, key: &str, w: usize) -> Vec<L> {
    let app = c.app;
    let Some(b) = app.buckets.iter().find(|b| b.key == key) else {
        return vec![muted(c, " this bucket is empty now".into(), w)];
    };
    let f = &app.fmt;
    let t = &b.totals;
    let mut out = vec![Line::from(sp(
        c.fit(
            &format!(
                " {} {} {} {} {} gpu {} {} cpu {}",
                b.label,
                c.g.sep,
                f.opt_bytes(t.footprint.value),
                c.g.sep,
                c.g.sep,
                f.opt_bytes(t.gpu.value),
                c.g.sep,
                f.opt_cpu(t.cpu_pct.value)
            ),
            w,
        ),
        c.t("ui.text"),
    ))];
    out.push(muted(
        c,
        format!(
            " {} groups {s} {} processes {s} {} stale {s} {} idle {s} idle rent {:.1} GiB·h",
            t.group_count,
            t.process_count,
            t.stale_count,
            t.idle_count,
            t.idle_rent_gib_h.value.unwrap_or(0.0),
            s = c.g.sep
        ),
        w,
    ));
    let names: Vec<String> = b
        .group_ids
        .iter()
        .filter_map(|id| app.group(id))
        .take(6)
        .map(|g| format!("{} {}", app.label(g), f.opt_bytes(g.totals.footprint.value)))
        .collect();
    out.push(muted(c, format!(" {}", names.join(&format!(" {} ", c.g.sep))), w));
    let k = app.key_for("expand").unwrap_or_else(|| "enter".into());
    out.push(muted(c, format!(" {k} opens or closes the bucket"), w));
    out
}

// -------------------------------------------------------------------------------------------------------
// Map (7)
// -------------------------------------------------------------------------------------------------------

pub(super) fn map(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    let app = c.app;
    let w = area.width as usize;
    let mut y = area.y;
    let v = Viz::new(c.p, c.g);
    let zoom = app.map_zoom.as_deref().and_then(|id| app.group(id));
    let right = match zoom {
        Some(g) => format!("{} processes {} esc zooms out", app.label(g), c.g.sep),
        None => {
            let mut r = format!(
                "area = memory {s} {} stale {s} {} reclaimable",
                v.shade(2),
                v.reclaim_mark(),
                s = c.g.sep
            );
            if let Some(p) = app.pivot {
                r.push_str(&format!(" {} by {}", c.g.sep, p.as_str()));
            }
            if w >= 160 {
                r.push_str(&format!(" {} inner boxes = processes", c.g.sep));
            }
            if w >= 100 {
                r.push_str(&format!(" {} enter zooms", c.g.sep));
            }
            r
        }
    };
    if !app.compact_density {
        put(buf, area, y, &rule(c, "Map", &right, w));
        y += 1;
    }
    let dh = details_height(c, area);
    let bottom = area.y + area.height - dh;
    // one caption row under the map for the selection in words
    let map_h = bottom.saturating_sub(y + 1);
    let map_area = Rect::new(area.x, y, area.width, map_h);
    let mut items: Vec<viz::treemap::TreemapItem> = Vec::with_capacity(app.rows.len());
    let mut keys: Vec<RowKey> = Vec::with_capacity(app.rows.len());
    let sel_key = app.selected_row().map(|r| r.key.clone());
    for r in &app.rows {
        let item = match &r.key {
            RowKey::Group(id) => app.group(id).map(|g| viz::treemap::TreemapItem {
                label: app.label(g),
                value: g.totals.footprint.value.unwrap_or(0) as f64,
                text: Some(mem_text(c, g)),
                stale: stale_of(g),
                reclaimable: is_reclaim_candidate(g),
                selected: sel_key.as_ref() == Some(&r.key),
                group: app.pivot.and_then(|_| app.bucket_of(id).map(|b| b.label.clone())),
                parts: map_parts(app, g),
            }),
            RowKey::Member(gid, pid) => app.process(*pid).map(|p| viz::treemap::TreemapItem {
                label: format!("{} {}", p.name, p.id.pid),
                value: p.mem.footprint_or_pss.value.unwrap_or(0) as f64,
                text: Some(app.fmt.opt_bytes(p.mem.footprint_or_pss.value)),
                stale: proc_stale(p),
                reclaimable: app.group(gid).is_some_and(is_reclaim_candidate),
                selected: sel_key.as_ref() == Some(&r.key),
                group: None,
                parts: Vec::new(),
            }),
            _ => None,
        };
        if let Some(it) = item {
            items.push(it);
            keys.push(r.key.clone());
        }
    }
    if items.is_empty() {
        let msg = if app.filter.is_some() {
            "nothing matches the filter — esc clears it"
        } else {
            "no measured memory to map yet — waiting for the first sample"
        };
        put(buf, area, y, &muted(c, format!("   {msg}"), w));
        *app.map_nav.borrow_mut() = None;
    } else {
        let opts = viz::treemap::TreemapOpts {
            rounded: !matches!(c.borders, oomtop_config::model::Borders::Plain),
            ..Default::default()
        };
        let layout = viz::treemap::draw(&items, map_area, &opts, buf, &v);
        *app.map_nav.borrow_mut() = Some(crate::app::MapNav { layout, keys });
    }
    // caption: the selection in words
    let caption = map_caption(c, w);
    put(buf, area, y + map_h, &caption);
    regions.list = None;
    if dh > 0 {
        details_pane(c, buf, Rect::new(area.x, bottom, area.width, dh), regions);
    }
}

fn map_caption(c: &Ctx, w: usize) -> L {
    let app = c.app;
    let Some(row) = app.selected_row() else {
        return Line::default();
    };
    let text = match &row.key {
        RowKey::Group(id) => match app.group(id) {
            Some(g) => {
                let why = g
                    .staleness
                    .evidence
                    .first()
                    .filter(|_| g.staleness.stale)
                    .map(|e| e.sentence.clone())
                    .unwrap_or_else(|| app.because(g));
                format!(
                    " {} {} {} {}{}",
                    c.g.select,
                    app.label(g),
                    mem_text(c, g),
                    if is_reclaim_candidate(g) {
                        format!(
                            "{} frees {}{} ",
                            c.g.sep,
                            c.g.approx,
                            app.fmt.opt_bytes(g.reclaim_gain.value)
                        )
                    } else {
                        String::new()
                    },
                    if why.is_empty() {
                        String::new()
                    } else {
                        format!("{} {why}", c.g.sep)
                    }
                )
            }
            None => String::new(),
        },
        RowKey::Member(_, pid) => match app.process(*pid) {
            Some(p) => format!(
                " {} {} (pid {}) {} {}",
                c.g.select,
                p.name,
                p.id.pid,
                app.fmt.opt_bytes(p.mem.footprint_or_pss.value),
                p.idle_for_s
                    .value
                    .filter(|s| *s >= 60)
                    .map(|s| format!("{} idle {}", c.g.sep, format_duration(s)))
                    .unwrap_or_default()
            ),
            None => String::new(),
        },
        _ => String::new(),
    };
    Line::from(sp(c.fit(&text, w), c.t("ui.text")))
}

// -------------------------------------------------------------------------------------------------------
// Network (8)
// -------------------------------------------------------------------------------------------------------

fn finding_rank(k: FindingKind) -> u8 {
    match k {
        FindingKind::Exposed => 0,
        FindingKind::PublicTunnel => 1,
        FindingKind::PortConflict => 2,
        FindingKind::StaleTunnel => 3,
        FindingKind::IdleListener => 4,
    }
}

/// Column widths of the ports table (each with its leading space), `0` = dropped at this width.
struct PortCols {
    port: usize,
    proto: usize,
    owner: usize,
    scope: usize,
    clients: usize,
    age: usize,
    role: usize,
}

fn port_cols(w: usize) -> PortCols {
    let mut c = PortCols {
        port: 7,
        proto: 6,
        owner: 0,
        scope: 16,
        clients: 9,
        age: 7,
        role: 15,
    };
    let fixed = |c: &PortCols| 3 + c.port + c.proto + c.scope + c.clients + c.age + c.role;
    for step in 0..3 {
        if w.saturating_sub(fixed(&c)) >= 14 {
            break;
        }
        match step {
            0 => c.role = 0,
            1 => c.proto = 0,
            _ => c.age = 0,
        }
    }
    c.owner = w.saturating_sub(fixed(&c)).max(8);
    c
}

fn listener_header(c: &Ctx, w: usize) -> super::HeaderLine {
    let k = port_cols(w);
    let mut spans: Vec<Span<'static>> = vec![Span::raw("   ")];
    let mut hits = Vec::new();
    let mut x = 3usize;
    let mut push_col = |title: &str, id: &str, full_w: usize, right: bool, first: bool| {
        if full_w == 0 {
            return;
        }
        let lead = usize::from(!first);
        if lead > 0 {
            spans.push(Span::raw(" "));
        }
        let inner = if first {
            full_w.saturating_sub(1)
        } else {
            full_w - 1
        };
        let (txt, st) = super::format_header_cell(c, title, id, inner, right);
        spans.push(sp(txt, st));
        hits.push(((x + lead) as u16, inner as u16, id.to_string()));
        x += lead + inner;
    };
    push_col("PORT", "port", k.port, true, true);
    push_col("PROTO", "proto", k.proto, false, false);
    push_col("OWNER", "owner", k.owner, false, false);
    push_col("SCOPE", "scope", k.scope, false, false);
    push_col("CLIENTS", "clients", k.clients, true, false);
    push_col("AGE", "age", k.age, true, false);
    push_col("ROLE", "role", k.role, false, false);
    if x < w {
        spans.push(Span::raw(" ".repeat(w - x)));
    }
    super::HeaderLine {
        line: Line::from(spans),
        hits,
    }
}

pub(super) fn listener_row(c: &Ctx, key: &str, row: &Row, selected: bool, w: usize) -> L {
    let app = c.app;
    let Some(l) = app.listener(key) else {
        return Line::default();
    };
    let k = port_cols(w);
    let port = if l.proto == oomtop_core::net::Proto::Unix {
        "unix".to_string()
    } else {
        l.port.to_string()
    };
    let owner_group = l
        .group_id
        .as_deref()
        .and_then(|id| app.group(id))
        .or_else(|| app.snapshot.group_of(l.owner));
    let owner = match (owner_group, l.path.as_deref()) {
        (Some(g), Some(p)) => format!("{} {p}", app.label(g)),
        (Some(g), None) => app.label(g),
        (None, Some(p)) => format!("{} {p}", l.process),
        (None, None) => format!("{} ({})", l.process, l.owner.pid),
    };
    let owner_style = owner_group
        .map(|g| c.t(kind_token(g.kind)))
        .unwrap_or(c.t("ui.text"));
    let (scope, stok) = match l.scope {
        BindScope::AllInterfaces => (format!("{} all", c.g.warn), "state.warn"),
        BindScope::Specific => (
            format!("{} {}", c.g.warn, l.addrs.first().cloned().unwrap_or_default()),
            "state.warn",
        ),
        BindScope::Loopback => ("loopback".to_string(), "ui.muted"),
    };
    let clients = match l.clients.value {
        Some(n) if l.clients.quality == oomtop_core::Quality::Estimate => format!("{}{n}", c.g.approx),
        Some(n) => n.to_string(),
        None => "n/a".into(),
    };
    let ctok = if l.clients.value == Some(0) {
        "ui.faint"
    } else {
        "text.number"
    };
    let mut spans = vec![
        marker(c, row, selected),
        sp(rjust(&port, k.port - 1), c.t("text.number")),
    ];
    if k.proto > 0 {
        spans.push(sp(
            format!(" {}", c.fit(l.proto.as_str(), k.proto - 1)),
            c.t("ui.muted"),
        ));
    }
    spans.push(sp(format!(" {}", c.fit(&owner, k.owner - 1)), owner_style));
    spans.push(sp(format!(" {}", c.fit(&scope, k.scope - 1)), c.t(stok)));
    spans.push(sp(format!(" {}", rjust(&clients, k.clients - 1)), c.t(ctok)));
    if k.age > 0 {
        let age = l.age_s.value.map(format_duration).unwrap_or_default();
        spans.push(sp(format!(" {}", rjust(&age, k.age - 1)), c.t("ui.muted")));
    }
    if k.role > 0 {
        let role = if l.stale {
            format!("{} (stale)", l.role.as_str())
        } else {
            l.role.as_str().to_string()
        };
        spans.push(sp(format!(" {}", c.fit(&role, k.role - 1)), c.t("ui.muted")));
    }
    finish(c, spans, w, selected)
}

pub(super) fn listener_details(c: &Ctx, key: &str, w: usize) -> Vec<L> {
    let app = c.app;
    let Some(l) = app.listener(key) else {
        return vec![muted(c, " this listener closed".into(), w)];
    };
    let owner = l
        .group_id
        .as_deref()
        .and_then(|id| app.group(id))
        .map(|g| app.label(g))
        .unwrap_or_else(|| l.process.clone());
    let mut out = vec![Line::from(sp(
        c.fit(
            &format!(
                " {} {} {} {} (pid {}) {} {}",
                crate::app::listener_where(l),
                c.g.sep,
                owner,
                l.process,
                l.owner.pid,
                c.g.sep,
                l.role.as_str()
            ),
            w,
        ),
        c.t("ui.text"),
    ))];
    let clients: Vec<String> = l
        .client_groups
        .iter()
        .filter_map(|id| app.group(id).map(|g| app.label(g)))
        .collect();
    out.push(muted(
        c,
        format!(
            " clients {} ({}){}",
            l.clients
                .value
                .map(|n| n.to_string())
                .unwrap_or_else(|| "n/a".into()),
            l.clients.source,
            if clients.is_empty() {
                String::new()
            } else {
                format!(": {}", clients.join(", "))
            }
        ),
        w,
    ));
    out.push(muted(
        c,
        format!(
            " open {} ({}){}",
            l.age_s.value.map(format_duration).unwrap_or_else(|| "n/a".into()),
            l.age_s.source,
            if l.addrs.is_empty() {
                String::new()
            } else {
                format!(" {} bound to {}", c.g.sep, l.addrs.join(", "))
            }
        ),
        w,
    ));
    for f in app
        .snapshot
        .net
        .findings
        .iter()
        .filter(|f| f.port == Some(l.port) && f.owner == Some(l.owner))
    {
        out.push(Line::from(sp(
            c.fit(&format!(" {} {}", c.g.warn, f.sentence), w),
            c.t("state.warn"),
        )));
        if let Some(fix) = &f.fix {
            out.push(Line::from(sp(
                c.fit(&format!("   fix: {fix}"), w),
                c.t("state.ok"),
            )));
        }
    }
    let g = l.group_id.as_deref().and_then(|id| app.group(id));
    out.push(action_hints(c, g));
    out
}

pub(super) fn network(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    let app = c.app;
    let net = &app.snapshot.net;
    let w = area.width as usize;
    let mut y = area.y;
    let bottom = area.y + area.height;
    if !net.collected {
        put(buf, area, y, &rule(c, "Network", "", w));
        y += 1;
        let mut lines = vec![
            Line::from(sp(
                c.fit(
                    "   No socket data was collected on this sample, so nothing here is guessed.",
                    w,
                ),
                c.t("ui.text"),
            )),
            muted(
                c,
                format!(
                    "   source: {}",
                    if net.source.is_empty() {
                        "none (this build or this platform has no socket collector, or it was off)"
                    } else {
                        net.source.as_str()
                    }
                ),
                w,
            ),
        ];
        for gap in net.gaps.iter().take(3) {
            lines.push(muted(c, format!("   {} {gap:?}", c.g.sep), w));
        }
        lines.push(muted(
            c,
            "   oomtop doctor lists which collectors ran and why one did not.".into(),
            w,
        ));
        for l in lines {
            put(buf, area, y, &l);
            y += 1;
        }
        regions.list = None;
        *app.net_matrix.borrow_mut() = None;
        return;
    }
    // Findings, exposed first.
    let mut findings: Vec<&oomtop_core::net::NetFinding> = net.findings.iter().collect();
    findings.sort_by_key(|f| (finding_rank(f.kind), f.port));
    let cap = if area.height >= 30 { 4 } else { 2 };
    let right = format!("{} {} exposed first", findings.len(), c.g.sep);
    put(buf, area, y, &rule(c, "Findings", &right, w));
    y += 1;
    if findings.is_empty() {
        put(
            buf,
            area,
            y,
            &Line::from(sp(
                c.fit(
                    &{
                        // Only model servers, agents and dev servers count as "exposed" findings; say what the
                        // table shows rather than claim nothing is open.
                        let open = net
                            .listeners
                            .iter()
                            .filter(|l| l.scope == oomtop_core::net::BindScope::AllInterfaces)
                            .count();
                        // The same answer `oomtop ports` gives first.
                        if open == 0 {
                            format!(
                                "   {} nothing is reachable from your network; no idle servers or stale tunnels",
                                c.g.ok
                            )
                        } else {
                            format!(
                                "   {} no dev server, model server or container is reachable from your network; {open} other port{} open to it (below)",
                                c.g.ok,
                                if open == 1 { " is" } else { "s are" }
                            )
                        }
                    },
                    w,
                ),
                c.t("state.ok"),
            )),
        );
        y += 1;
    }
    for f in findings.iter().take(cap) {
        let (g, tok) = match f.kind {
            FindingKind::Exposed | FindingKind::PublicTunnel | FindingKind::PortConflict => {
                (c.g.warn, "state.warn")
            }
            _ => (c.g.sep, "ui.text"),
        };
        let text = if let (true, Some(fix)) = (w >= 120, f.fix.as_deref()) {
            format!(" {g} {} — fix: {fix}", f.sentence)
        } else {
            format!(" {g} {}", f.sentence)
        };
        put(buf, area, y, &Line::from(sp(c.fit(&text, w), c.t(tok))));
        y += 1;
    }
    if findings.len() > cap {
        put(
            buf,
            area,
            y,
            &muted(c, format!("   {} {} more", c.g.ellipsis, findings.len() - cap), w),
        );
        y += 1;
    }
    let links = &net.links;
    let has_matrix = !links.clients.is_empty() && !links.servers.is_empty();
    // Wide: a right-hand panel with the matrix (if any) and the graph under it.
    let side = (has_matrix || !net.listeners.is_empty()) && w >= 160;
    let left_w = if side { (w * 57 / 100) as u16 } else { area.width };
    let tunnels_h = if net.tunnels.is_empty() {
        0
    } else {
        1 + net.tunnels.len().min(3) as u16
    };
    // Standard width: the matrix (narrow) and the graph share a band under the ports; the band takes the
    // rows the ports list does not need, between what the matrix needs and two thirds of the room.
    let band_graph = !side && (has_matrix || !net.listeners.is_empty()) && w >= 100;
    let matrix_need = links.clients.len().min(6) as u16 + 5;
    let matrix_h = if band_graph {
        let room = bottom.saturating_sub(y + 2 + tunnels_h);
        let ports_need = app.rows.len().max(1) as u16 + 1;
        let floor = if has_matrix { matrix_need } else { 0 }.max(GRAPH_MIN_H);
        let h = room.saturating_sub(ports_need).max(floor).min(room * 2 / 3);
        if h >= floor {
            h
        } else if has_matrix {
            matrix_need.min(bottom.saturating_sub(y) / 2)
        } else {
            0
        }
    } else if has_matrix && !side {
        matrix_need.min(bottom.saturating_sub(y) / 2)
    } else {
        0
    };
    // Ports
    let ports_top = y;
    let left = Rect::new(area.x, ports_top, left_w, bottom.saturating_sub(ports_top));
    let lw = left_w as usize;
    let focus_hint = if has_matrix {
        let k = if app.net_focus == NetFocus::Matrix {
            "enter: back to ports"
        } else {
            "enter: matrix"
        };
        format!(" {} {k}", c.g.sep)
    } else {
        String::new()
    };
    put(
        buf,
        left,
        y,
        &rule(
            c,
            "Ports",
            &format!("{} listening{focus_hint}", app.rows.len()),
            lw,
        ),
    );
    y += 1;
    let l_hdr = listener_header(c, lw);
    super::put_header(buf, left, y, &l_hdr, regions);
    y += 1;
    let list_h = bottom.saturating_sub(y + tunnels_h + matrix_h);
    list(
        c,
        buf,
        Rect::new(area.x, y, left_w, list_h),
        regions,
        None,
        "nothing listening (current user's processes, this network namespace)",
    );
    y += list_h;
    if tunnels_h > 0 {
        put(
            buf,
            left,
            y,
            &rule(c, "Tunnels", &net.tunnels.len().to_string(), lw),
        );
        y += 1;
        for t in net.tunnels.iter().take(3) {
            let ports: Vec<String> = t.listen_ports.iter().map(|p| p.to_string()).collect();
            let text = format!(
                "   {} {} {} → {} {s} open {} {s} {} client{}{}",
                t.kind.as_str(),
                t.group_label.as_deref().unwrap_or(t.process.as_str()),
                if ports.is_empty() {
                    "-".into()
                } else {
                    ports.join(",")
                },
                t.target_port.map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
                t.age_s.value.map(format_duration).unwrap_or_else(|| "n/a".into()),
                t.clients.value.unwrap_or(0),
                if t.clients.value == Some(1) { "" } else { "s" },
                if t.stale { " · stale" } else { "" },
                s = c.g.sep
            );
            let tok = if t.stale || t.kind.is_public() {
                "state.warn"
            } else {
                "ui.text"
            };
            put(buf, left, y, &Line::from(sp(c.fit(&text, lw), c.t(tok))));
            y += 1;
        }
    }
    if side {
        let panel = Rect::new(
            area.x + left_w + 2,
            ports_top,
            area.width.saturating_sub(left_w + 2),
            bottom - ports_top,
        );
        let mut gy = panel.y;
        if has_matrix {
            // The matrix keeps what it needs (rule, header, rows, total, column legend, sentence) when the
            // graph still gets a useful height under it; otherwise it takes the whole panel, as before.
            let want = 5 + links.clients.len().min(8) as u16 + links.servers.len().min(8) as u16;
            let mh = if panel.height >= want + GRAPH_MIN_H {
                want
            } else {
                panel.height
            };
            matrix_panel(c, buf, Rect::new(panel.x, panel.y, panel.width, mh));
            gy += mh;
        } else {
            *app.net_matrix.borrow_mut() = None;
        }
        let gh = (panel.y + panel.height).saturating_sub(gy);
        if gh >= GRAPH_MIN_H {
            net_graph(c, buf, Rect::new(panel.x, gy, panel.width, gh));
        }
    } else if band_graph && matrix_h >= GRAPH_MIN_H {
        let top = bottom - matrix_h;
        let mw = if has_matrix {
            matrix_width(c).clamp(40, area.width / 2)
        } else {
            *app.net_matrix.borrow_mut() = None;
            0
        };
        if has_matrix {
            matrix_panel(c, buf, Rect::new(area.x, top, mw, matrix_h));
        }
        let gx = if mw > 0 { area.x + mw + 1 } else { area.x };
        net_graph(c, buf, Rect::new(gx, top, area.x + area.width - gx, matrix_h));
    } else if has_matrix {
        matrix_panel(c, buf, Rect::new(area.x, bottom - matrix_h, area.width, matrix_h));
    } else {
        *app.net_matrix.borrow_mut() = None;
    }
}

/// Smallest panel height (rows, rule included) the network graph is drawn in.
const GRAPH_MIN_H: u16 = 8;

/// The network as a node-link graph (Braille): every group that listens or connects is a circle whose area
/// is its memory; a line is a live connection (double when ≥ 3, `×n` at its middle); a dashed line from the
/// network marks a port reachable from outside. The selected port's owner is filled and marked.
fn net_graph(c: &Ctx, buf: &mut Buffer, r: Rect) {
    use std::collections::BTreeMap;
    use viz::graph::{GraphEdge, GraphNode};
    let app = c.app;
    let net = &app.snapshot.net;
    let w = r.width as usize;
    let s = c.g.sep;
    put(
        buf,
        r,
        r.y,
        &rule(
            c,
            "Graph",
            &format!(
                "circle = group, area = memory {s} line = connection {s} dashed = reachable from the network"
            ),
            w,
        ),
    );
    let selected_key: Option<String> = match app.selected_row().map(|row| &row.key) {
        Some(RowKey::Listener(k)) => app.listener(k).map(|l| {
            l.group_id
                .clone()
                .unwrap_or_else(|| format!("proc:{}", l.process))
        }),
        _ => None,
    };
    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut node_for = |key: String, label: String, nodes: &mut Vec<GraphNode>| -> usize {
        *index.entry(key.clone()).or_insert_with(|| {
            let g = app.group(&key);
            let value = g.and_then(|g| g.totals.footprint.value);
            nodes.push(GraphNode {
                label: g.map(|g| app.label(g)).unwrap_or(label),
                value: value.unwrap_or(0) as f64,
                text: value.map(|b| app.fmt.bytes(b)),
                selected: selected_key.as_deref() == Some(key.as_str()),
                ..Default::default()
            });
            nodes.len() - 1
        })
    };
    let mut exposed = Vec::new();
    for l in &net.listeners {
        let key = l
            .group_id
            .clone()
            .unwrap_or_else(|| format!("proc:{}", l.process));
        let label = l.group_label.clone().unwrap_or_else(|| l.process.clone());
        let i = node_for(key, label, &mut nodes);
        if l.scope == BindScope::AllInterfaces && !exposed.contains(&i) {
            exposed.push(i);
        }
    }
    let mut weights: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    let links = &net.links;
    for l in &links.links {
        let (Some(cn), Some(sn)) = (links.clients.get(l.client), links.servers.get(l.server)) else {
            continue;
        };
        let key = |n: &oomtop_core::net::LinkNode| n.group_id.clone().unwrap_or_else(|| n.label.clone());
        let a = node_for(key(cn), cn.label.clone(), &mut nodes);
        let b = node_for(key(sn), sn.label.clone(), &mut nodes);
        if a != b {
            *weights.entry((a, b)).or_insert(0.0) += l.connections as f64;
        }
    }
    let mut edges: Vec<GraphEdge> = weights
        .into_iter()
        .map(|((a, b), weight)| GraphEdge {
            a,
            b,
            weight,
            dashed: false,
        })
        .collect();
    for &i in &exposed {
        nodes[i].warn = true;
    }
    if !exposed.is_empty() {
        nodes.push(GraphNode {
            label: "network".into(),
            place: true,
            ..Default::default()
        });
        let place = nodes.len() - 1;
        edges.extend(exposed.iter().map(|&i| GraphEdge {
            a: place,
            b: i,
            weight: 1.0,
            dashed: true,
        }));
    }
    let body = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    let v = Viz::new(c.p, c.g);
    if nodes.is_empty() {
        viz::note(
            buf,
            body,
            &v,
            " nothing listens or connects (current user's processes)",
        );
        return;
    }
    viz::graph::draw(&nodes, &edges, body, buf, &v);
}

/// A matrix node by the name the rest of the screen uses for its group ("Claude Code · 3f2a").
fn node_label(c: &Ctx, n: &oomtop_core::net::LinkNode) -> String {
    n.group_id
        .as_deref()
        .and_then(|id| c.app.group(id))
        .map(|g| c.app.label(g))
        .unwrap_or_else(|| n.label.clone())
}

fn matrix_data(c: &Ctx) -> viz::matrix::MatrixData {
    let links = &c.app.snapshot.net.links;
    let mut cells = Vec::new();
    for (ri, row) in links.counts.iter().enumerate() {
        for (ci, n) in row.iter().enumerate() {
            if *n > 0 {
                cells.push((ri, ci, *n as f64));
            }
        }
    }
    viz::matrix::MatrixData {
        rows: links.clients.iter().map(|n| node_label(c, n)).collect(),
        cols: links.servers.iter().map(|n| node_label(c, n)).collect(),
        cells,
    }
}

/// Columns the matrix needs to show its labels whole (they get at most a third of its width) and its grid.
fn matrix_width(c: &Ctx) -> u16 {
    let area = Rect::new(0, 0, 200, 40);
    let l = viz::matrix::layout(&matrix_data(c), area, &Default::default(), c.g.ellipsis);
    (l.label_w * 3).max(l.label_w + l.cols.len() as u16 * l.cell_w + l.total_w)
}

fn matrix_panel(c: &Ctx, buf: &mut Buffer, r: Rect) {
    let app = c.app;
    if r.height < 3 || r.width < 16 {
        *app.net_matrix.borrow_mut() = None;
        return;
    }
    let w = r.width as usize;
    let focus = app.net_focus == NetFocus::Matrix;
    put(
        buf,
        r,
        r.y,
        &rule(c, "Who talks to whom", if focus { "arrows move" } else { "" }, w),
    );
    let data = matrix_data(c);
    let opts = viz::matrix::MatrixOpts {
        sel: if focus { app.matrix_sel } else { None },
        ..Default::default()
    };
    let v = Viz::new(c.p, c.g);
    let body = Rect::new(r.x, r.y + 1, r.width, r.height.saturating_sub(2));
    let layout = viz::matrix::draw(&data, body, &opts, buf, &v);
    *app.net_matrix.borrow_mut() = Some(layout);
    let sentence = if focus {
        app.matrix_sentence().unwrap_or_default()
    } else {
        "clients are rows, servers are columns (unix sockets and loopback tcp)".into()
    };
    put(
        buf,
        r,
        r.y + r.height - 1,
        &Line::from(sp(
            c.fit(&format!(" {sentence}"), w),
            c.t(if focus { "ui.text" } else { "ui.muted" }),
        )),
    );
}

// -------------------------------------------------------------------------------------------------------
// Sandboxes (4): list + isolation panel
// -------------------------------------------------------------------------------------------------------

pub(super) fn sandboxes(
    c: &Ctx,
    buf: &mut Buffer,
    area: Rect,
    regions: &mut Regions,
    hdr: super::HeaderLine,
) {
    let app = c.app;
    let w = area.width as usize;
    let lines = isolation_lines(c, w);
    let gauges = cluster_gauges(c);
    let n = app.rows.len().max(1) as u16;
    // the sandbox list keeps what it needs (rule, header, rows) up to half the height; the panel gets the rest
    let rules = u16::from(!app.compact_density);
    let list_need = rules + 1 + n + details_height(c, area);
    let list_h = list_need.min(area.height / 2).max(rules + 2).min(area.height);
    simple(
        c,
        buf,
        Rect::new(area.x, area.y, area.width, list_h),
        regions,
        "Sandboxes",
        hdr,
    );
    let mut y = area.y + list_h;
    let bottom = area.y + area.height;
    let panel = Rect::new(area.x, y, area.width, bottom.saturating_sub(y));
    if panel.height == 0 {
        return;
    }
    let v = Viz::new(c.p, c.g);
    for sec in lines {
        if y >= bottom {
            break;
        }
        match sec {
            Section::Line(l) => {
                put(buf, panel, y, &l);
                y += 1;
            }
            Section::Gauges => {
                if gauges.is_empty() {
                    continue;
                }
                let h = (gauges.len() as u16).min(bottom - y).min(12);
                let r = Rect::new(area.x + 1, y, area.width.saturating_sub(1), h);
                let opts = viz::tree_gauge::TreeGaugeOpts::default();
                viz::tree_gauge::render(&gauges, r, &opts, buf, &v);
                y += h;
            }
        }
    }
}

enum Section {
    Line(L),
    Gauges,
}

/// Cluster → node → namespace → pod → container rows with memory against the limit and the forecast ETA.
fn cluster_gauges(c: &Ctx) -> Vec<viz::tree_gauge::GaugeRow> {
    let iso = &c.app.snapshot.isolation;
    let mut rows = Vec::new();
    let b = |m: &oomtop_core::Measured<u64>| m.value.unwrap_or(0) as f64;
    let eta = |id: &Option<String>| {
        id.as_deref()
            .and_then(|id| iso.limits.iter().find(|l| l.id == id))
            .and_then(|l| l.forecast.as_ref())
            .map(|f| format!("~{}", oomtop_core::limits::format_eta(f.eta_s)))
    };
    for cl in &iso.clusters {
        let used: f64 = cl.nodes.iter().map(|n| b(&n.mem)).sum();
        rows.push(viz::tree_gauge::GaugeRow {
            depth: 0,
            label: format!("{} {}", cl.distro.title(), cl.name),
            used,
            ..Default::default()
        });
        for n in &cl.nodes {
            rows.push(viz::tree_gauge::GaugeRow {
                depth: 1,
                label: format!("node {}", n.name),
                used: b(&n.mem),
                ..Default::default()
            });
            for ns in &n.namespaces {
                rows.push(viz::tree_gauge::GaugeRow {
                    depth: 2,
                    label: ns.name.clone(),
                    used: b(&ns.mem),
                    ..Default::default()
                });
                for p in &ns.pods {
                    rows.push(viz::tree_gauge::GaugeRow {
                        depth: 3,
                        label: p.name.clone().unwrap_or_else(|| "pod".into()),
                        used: b(&p.mem),
                        limit: p.limit.map(|l| l as f64),
                        eta: eta(&p.limit_id),
                        ..Default::default()
                    });
                    for k in &p.containers {
                        rows.push(viz::tree_gauge::GaugeRow {
                            depth: 4,
                            label: k.name.clone().unwrap_or_else(|| "container".into()),
                            used: b(&k.mem),
                            limit: k.limit.value.map(|l| l as f64),
                            eta: eta(&k.limit_id),
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }
    rows
}

fn limit_urgency(l: &oomtop_core::limits::LimitStatus) -> (u8, u64, i64) {
    use oomtop_core::limits::LimitState;
    let state = match l.state {
        LimitState::AtLimit => 0,
        _ if l.forecast.is_some() => 1,
        LimitState::Near => 2,
        LimitState::Ok => 3,
        LimitState::Unknown => 4,
    };
    let eta = l.forecast.as_ref().map(|f| f.eta_s).unwrap_or(u64::MAX);
    let pct = -(l.pct.unwrap_or(0.0) * 10.0) as i64;
    (state, eta, pct)
}

fn isolation_lines(c: &Ctx, w: usize) -> Vec<Section> {
    use oomtop_core::limits::LimitState;
    let app = c.app;
    let iso = &app.snapshot.isolation;
    let f = &app.fmt;
    let mut out: Vec<Section> = Vec::new();
    let line = |text: String, tok: &str| Section::Line(Line::from(sp(c.fit(&text, w), c.t(tok))));
    // Clusters
    let ctx_n = iso.kube_contexts.len();
    out.push(Section::Line(rule(
        c,
        "Clusters",
        &if ctx_n > 0 {
            format!("{} {} {ctx_n} kube contexts", iso.clusters.len(), c.g.sep)
        } else {
            iso.clusters.len().to_string()
        },
        w,
    )));
    if iso.clusters.is_empty() {
        out.push(line(
            "   No local clusters found (kind, k3d, minikube, Docker Desktop, OrbStack, Rancher Desktop, Colima, MicroK8s)"
                .into(),
            "ui.muted",
        ));
    } else {
        out.push(Section::Gauges);
    }
    for k in iso.kube_contexts.iter().filter(|k| !k.live).take(3) {
        out.push(line(
            format!(
                "   context {}{}: {}",
                k.name,
                if k.current { " (current)" } else { "" },
                k.verdict
            ),
            "ui.faint",
        ));
    }
    // Limits by urgency
    if !iso.limits.is_empty() {
        let mut ls: Vec<&oomtop_core::limits::LimitStatus> = iso.limits.iter().collect();
        ls.sort_by_key(|l| limit_urgency(l));
        out.push(Section::Line(rule(c, "Limits", "most urgent first", w)));
        for l in ls.iter().take(5) {
            let (g, tok) = match l.state {
                LimitState::AtLimit => (c.g.crit, "state.crit"),
                _ if l.forecast.is_some() => (c.g.warn, "state.warn"),
                LimitState::Near => (c.g.warn, "state.warn"),
                LimitState::Ok => (c.g.ok, "ui.text"),
                LimitState::Unknown => (c.g.sep, "ui.muted"),
            };
            let units = match f.units {
                oomtop_config::model::MemoryUnits::Iec => oomtop_core::units::UnitSystem::Iec,
                oomtop_config::model::MemoryUnits::Si => oomtop_core::units::UnitSystem::Si,
            };
            out.push(line(format!(" {g} {}", l.sentence(units, f.decimals)), tok));
        }
        if ls.len() > 5 {
            out.push(line(
                format!("   {} {} more", c.g.ellipsis, ls.len() - 5),
                "ui.muted",
            ));
        }
    }
    // VM slack
    if !iso.vm_slack.is_empty() {
        out.push(Section::Line(rule(
            c,
            "VM slack",
            "configured but unused by containers",
            w,
        )));
        for s in iso.vm_slack.iter().take(3) {
            let tok = if s.counts_as_reclaim {
                "state.ok"
            } else {
                "ui.text"
            };
            out.push(line(format!("   {}", s.summary), tok));
        }
    }
    // Stale containers
    if !iso.stale_containers.is_empty() {
        out.push(Section::Line(rule(
            c,
            "Stale containers",
            &iso.stale_containers.len().to_string(),
            w,
        )));
        for s in iso.stale_containers.iter().take(4) {
            let disk = s
                .disk
                .value
                .map(|d| format!(" {} disk {}", c.g.sep, f.bytes(d)))
                .unwrap_or_default();
            out.push(line(
                format!(
                    "   {} {} ({}) {} {}{disk} {} {}",
                    c.g.sep,
                    s.name,
                    s.image,
                    s.state,
                    s.age_s
                        .map(|a| format!("for {}", format_duration(a)))
                        .unwrap_or_default(),
                    c.g.sep,
                    s.reason
                ),
                "ui.muted",
            ));
        }
    }
    // Linux namespace sets
    let ns = &iso.namespaces;
    if !ns.sets.is_empty() {
        out.push(Section::Line(rule(
            c,
            "Namespaces",
            &format!(
                "{} set{} {} {} processes share yours",
                ns.sets.len(),
                if ns.sets.len() == 1 { "" } else { "s" },
                c.g.sep,
                ns.in_reference
            ),
            w,
        )));
        for s in ns.sets.iter().take(4) {
            let differs: Vec<&str> = s.differs.iter().map(|k| k.as_str()).collect();
            out.push(line(
                format!(
                    "   {} {} {} {} process{} {} {} {} own {}",
                    c.g.sep,
                    s.label,
                    c.g.sep,
                    s.member_count,
                    if s.member_count == 1 { "" } else { "es" },
                    c.g.sep,
                    f.opt_bytes(s.mem_total.value),
                    c.g.sep,
                    differs.join(", ")
                ),
                "ui.text",
            ));
        }
    }
    out
}

// -------------------------------------------------------------------------------------------------------
// Timeline modes (6, `v`): lifelines and strata
// -------------------------------------------------------------------------------------------------------

fn mode_rule(c: &Ctx, title: &str, extra: &str, w: usize) -> L {
    let k = c
        .app
        .key_for("timeline-mode")
        .unwrap_or_else(|| ":lifelines".into());
    let right = if extra.is_empty() {
        format!("{k} list {} lifelines {} strata", c.g.sep, c.g.sep)
    } else {
        format!("{extra} {} {k} next mode", c.g.sep)
    };
    rule(c, title, &right, w)
}

/// Age of a group: the collected age, else from its members' start times (seconds).
fn group_age(c: &Ctx, g: &Group) -> Option<f64> {
    if let Some(a) = g.age_s.value {
        return Some(a as f64);
    }
    let now = c.app.snapshot.taken_at_ms;
    g.members
        .iter()
        .filter(|m| m.id.start_time > 0 && m.id.start_time <= now)
        .map(|m| (now - m.id.start_time) as f64 / 1000.0)
        .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.max(x))))
}

pub(super) fn lifelines(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    use viz::lifelines::{Activity, Lifeline, LifelinesOpts, TimeAxis};
    let app = c.app;
    let w = area.width as usize;
    let mut y = area.y;
    put(
        buf,
        area,
        y,
        &mode_rule(
            c,
            "Timeline · lifelines",
            "start to now · yours first, oldest first",
            w,
        ),
    );
    y += 1;
    let bottom = area.y + area.height;
    // a legend line at the bottom
    let plot_h = bottom.saturating_sub(y + 1);
    if app.rows.is_empty() {
        put(
            buf,
            area,
            y,
            &muted(c, "   no groups yet — waiting for the first sample".into(), w),
        );
        return;
    }
    let ages: Vec<Option<f64>> = app
        .rows
        .iter()
        .map(|r| match &r.key {
            RowKey::Group(id) => app.group(id).and_then(|g| group_age(c, g)),
            _ => None,
        })
        .collect();
    let oldest = ages.iter().flatten().copied().fold(0.0, f64::max);
    let axis = if oldest <= 3600.0 {
        TimeAxis::new(&[(3600.0, "1h"), (600.0, "10m"), (60.0, "1m"), (0.0, "now")])
    } else if oldest <= 86_400.0 {
        TimeAxis::new(&[(86_400.0, "1d"), (3600.0, "1h"), (600.0, "10m"), (0.0, "now")])
    } else {
        TimeAxis::default()
    };
    // scroll so the selection stays visible (the axis takes the first row)
    let rows_room = plot_h.saturating_sub(1) as usize;
    let off = scroll_offset(
        app.list_offset.get(),
        app.selected,
        rows_room.max(1),
        app.rows.len(),
    );
    app.list_offset.set(off);
    let sel = app.selected_row().map(|r| r.key.clone());
    let items: Vec<Lifeline> = app
        .rows
        .iter()
        .zip(ages.iter())
        .skip(off)
        .take(rows_room)
        .map(|(r, age)| {
            let RowKey::Group(id) = &r.key else {
                return Lifeline::default();
            };
            let Some(g) = app.group(id) else {
                return Lifeline::default();
            };
            let start = age.unwrap_or(0.0);
            // Activity marks only where it was measured: the sampled CPU activity of the history window
            // (≥ 1 % of a core per sample). Before that window the line is plain: oomtop did not see it, and
            // drawing days of "activity" from a guess would be a claim without data.
            let activity = match app.activity.get(id) {
                Some(bits) if app.activity_span_s > 0.0 => Activity::Bitmap {
                    span_s: app.activity_span_s,
                    bits: bits.clone(),
                },
                _ => Activity::None,
            };
            let status = if g.staleness.stale {
                "stale".to_string()
            } else if g.idle {
                g.idle_for_s
                    .map(|s| format!("idle {}", format_duration(s)))
                    .unwrap_or_else(|| "idle".into())
            } else {
                String::new()
            };
            Lifeline {
                label: app.label(g),
                start_ago: start,
                end_ago: None,
                activity,
                value: mem_text(c, g),
                status,
                selected: sel.as_ref() == Some(&r.key),
                reclaimable: is_reclaim_candidate(g),
            }
        })
        .collect();
    let opts = LifelinesOpts {
        axis,
        label_w: Some(if w >= 120 { 26 } else { 18 }),
    };
    let v = Viz::new(c.p, c.g);
    let r = Rect::new(area.x + 1, y, area.width.saturating_sub(1), plot_h);
    let layout = viz::lifelines::draw(&items, r, &opts, buf, &v);
    if let (Some(first), Some(last)) = (layout.rows.first(), layout.rows.last()) {
        regions.list = Some((Rect::new(area.x, first.y, area.width, last.y - first.y + 1), off));
    }
    let src =
        "marks = CPU ≥ 1% of a core in a sample (history window only); a plain line = alive, not observed";
    put(
        buf,
        area,
        bottom.saturating_sub(1),
        &muted(c, format!(" {src} {} start = process start time", c.g.sep), w),
    );
}

pub(super) fn strata(c: &Ctx, buf: &mut Buffer, area: Rect, regions: &mut Regions) {
    use viz::strata::{Baseline, Forecast, Series, StrataOpts};
    let app = c.app;
    let w = area.width as usize;
    let mut y = area.y;
    let base = if app.stream {
        "streamgraph"
    } else {
        "stacked from zero"
    };
    let sk = app.key_for("stream").unwrap_or_else(|| ":stream".into());
    put(
        buf,
        area,
        y,
        &mode_rule(c, "Timeline · strata", &format!("{base} ({sk})"), w),
    );
    y += 1;
    let bottom = area.y + area.height;
    let n = app.history_t.len();
    regions.list = None;
    if n < 2 {
        put(
            buf,
            area,
            y,
            &muted(
                c,
                format!(
                    "   collecting history: {n} sample{} so far — strata need two",
                    if n == 1 { "" } else { "s" }
                ),
                w,
            ),
        );
        return;
    }
    let sel = app.selected_row().map(|r| r.key.clone());
    let mut series: Vec<Series> = Vec::new();
    let mut top_sum = vec![0.0f64; n];
    for r in &app.rows {
        let RowKey::Group(id) = &r.key else { continue };
        let Some(g) = app.group(id) else { continue };
        let Some(vals) = app.history_series.get(id) else {
            continue;
        };
        let values: Vec<f64> = vals.iter().map(|v| *v as f64).collect();
        for (i, v) in values.iter().enumerate().take(n) {
            top_sum[i] += v;
        }
        series.push(Series {
            label: app.label(g),
            values,
            reclaimable: is_reclaim_candidate(g),
            selected: sel.as_ref() == Some(&r.key),
        });
    }
    // Everything else in use, so the stack's top is memory in use and the ceiling (RAM) means something.
    if app.history_used.iter().any(|v| v.is_finite()) {
        let rest: Vec<f64> = app
            .history_used
            .iter()
            .zip(top_sum.iter())
            .map(|(u, t)| if u.is_finite() { (u - t).max(0.0) } else { f64::NAN })
            .collect();
        series.push(Series {
            label: "everything else".into(),
            values: rest,
            ..Default::default()
        });
    }
    let total = app.snapshot.memory.total.value.map(|t| t as f64);
    let last_used = app.history_used.last().copied().filter(|v| v.is_finite());
    let forecast = app.snapshot.oom.forecast.as_ref().and_then(|fc| {
        let now = last_used?;
        if fc.rate_per_min <= 0.0 {
            return None;
        }
        let horizon_s = ((fc.eta_s as f64) * 1.25).clamp(120.0, 1800.0);
        let totals = (1..=8)
            .map(|k| now + fc.rate_per_min * (horizon_s * k as f64 / 8.0) / 60.0)
            .collect();
        Some(Forecast {
            totals,
            eta: Some(format!("~{}", oomtop_core::limits::format_eta(fc.eta_s))),
            width: 0.25,
        })
    });
    let brush = app.brush_range();
    let opts = StrataOpts {
        baseline: if app.stream {
            Baseline::Wiggle
        } else {
            Baseline::Zero
        },
        ceiling: if app.stream { None } else { total },
        margin: if app.stream {
            None
        } else {
            Some(app.headroom.safety_margin as f64)
        },
        forecast: if app.stream { None } else { forecast },
        max_layers: 7,
        brush: brush.map(|(a, b)| (a, b + 1)),
        unit: viz::Unit::Bytes,
    };
    // two rows at the bottom: what grew in the brush
    let plot_h = bottom.saturating_sub(y + 2);
    let v = Viz::new(c.p, c.g);
    viz::strata::draw(&series, Rect::new(area.x, y, area.width, plot_h), &opts, buf, &v);
    y += plot_h;
    if let Some((a, b)) = brush {
        let deltas = viz::strata::brush_deltas(&series, a, b + 1);
        let span_s = app.history_t[b].saturating_sub(app.history_t[a]) / 1000;
        let grew: Vec<String> = deltas
            .iter()
            .filter(|d| d.delta.abs() >= 1.0)
            .take(4)
            .map(|d| {
                let sign = if d.delta >= 0.0 { "+" } else { "-" };
                format!("{} {sign}{}", d.label, app.fmt.bytes(d.delta.abs() as u64))
            })
            .collect();
        let text = if grew.is_empty() {
            format!(" brush {}: nothing changed", format_duration(span_s.max(1)))
        } else {
            format!(
                " brush {} (←/→ move, </> width): {}",
                format_duration(span_s.max(1)),
                grew.join(&format!(" {} ", c.g.sep))
            )
        };
        put(buf, area, y, &Line::from(sp(c.fit(&text, w), c.t("ui.text"))));
        y += 1;
    }
    let legend = format!(
        " ceiling = RAM {s} dashed = safety margin {s} dots = OOM forecast{}",
        if app.snapshot.oom.forecast.is_none() {
            " (no consistent trend now)"
        } else {
            ""
        },
        s = c.g.sep
    );
    put(buf, area, y, &muted(c, legend, w));
}

// -------------------------------------------------------------------------------------------------------
// Header badge
// -------------------------------------------------------------------------------------------------------

/// "by owner" for the tab line while a pivot is active (Home and Map).
pub(crate) fn pivot_badge(c: &Ctx) -> Option<String> {
    let app = c.app;
    let p = app.pivot?;
    matches!(app.view, View::Home | View::Map).then(|| format!("by {}", p.as_str()))
}
