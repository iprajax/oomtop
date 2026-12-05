//! Indented tree rows (node → namespace → pod → container) with a usage/limit gauge per row:
//!
//! ```text
//! ├ web-7f9c        [||||||·····| 62% of 2.0G  ~4 min]
//! │ └ nginx         [||·········| 18% of 512M]
//! ```
//!
//! The gauge is scaled to the limit (its closing `|` is the limit tick); when usage or the forecast goes
//! past the limit the scale grows and the limit tick moves inside the bar. A `◇` / `o` marks the forecast.
//! The percentage is always printed, so the warn/crit coloring never carries meaning alone.
//!
//! [`layout`] is pure (column widths and tree guides); [`render`] draws.

use super::{clean, note, put, width, Unit, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GaugeRow {
    /// Nesting depth, 0 = root. Rows are in tree order (a parent before its children).
    pub depth: u8,
    pub label: String,
    pub used: f64,
    /// `None`: no limit (no gauge, the value alone is printed).
    pub limit: Option<f64>,
    /// Projected usage at the forecast horizon (marked on the gauge).
    pub forecast: Option<f64>,
    /// Short text after the gauge, e.g. "~4 min" (time until the limit).
    pub eta: Option<String>,
    pub selected: bool,
    pub reclaimable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreeGaugeOpts {
    pub unit: Unit,
    /// Usage share of the limit from which the bar uses `state.warn` / `state.crit`.
    pub warn: f64,
    pub crit: f64,
    /// First row drawn (scroll offset).
    pub offset: usize,
}

impl Default for TreeGaugeOpts {
    fn default() -> Self {
        TreeGaugeOpts {
            unit: Unit::Bytes,
            warn: 0.7,
            crit: 0.9,
            offset: 0,
        }
    }
}

/// Column plan for one width.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeGaugeLayout {
    pub area: Rect,
    /// Tree guide prefix per row (`│ ├ `), in display cells.
    pub guides: Vec<String>,
    pub label_w: usize,
    /// Cells between the gauge brackets; 0 = no gauge at this width.
    pub bar_w: usize,
    /// Print "of <limit>" after the percentage.
    pub show_limit: bool,
    pub show_eta: bool,
    /// Rows drawn (indexes into the input) and how many are left for an "N more" line.
    pub visible: Vec<usize>,
    pub more: usize,
}

impl TreeGaugeLayout {
    /// Input row drawn on screen row `y`.
    pub fn hit(&self, y: u16) -> Option<usize> {
        let i = y.checked_sub(self.area.y)? as usize;
        self.visible.get(i).copied()
    }
}

/// Tree guides: for each row, `│ ` per ancestor level that continues below and `├ ` / `└ ` for the row
/// itself (roots get none). ASCII: `| `, `|-`, `` `- ``.
pub fn guides(rows: &[GaugeRow], ascii: bool) -> Vec<String> {
    let n = rows.len();
    // continues[i][k]: a later sibling at depth k+1 under the same ancestor exists after row i
    let max_depth = rows.iter().map(|r| r.depth as usize).max().unwrap_or(0);
    let mut open = vec![false; max_depth + 2];
    let mut out = vec![String::new(); n];
    for i in (0..n).rev() {
        let d = rows[i].depth as usize;
        let mut s = String::new();
        for o in open.iter().take(d).skip(1) {
            s.push_str(if *o {
                if ascii {
                    "| "
                } else {
                    "│ "
                }
            } else {
                "  "
            });
        }
        if d > 0 {
            let last = !open[d];
            s.push_str(match (ascii, last) {
                (false, false) => "├ ",
                (false, true) => "└ ",
                (true, false) => "|-",
                (true, true) => "`-",
            });
        }
        out[i] = s;
        // this row is a sibling at depth d: earlier rows at depth d have a later sibling
        open[d] = true;
        // deeper levels end here
        for o in open.iter_mut().skip(d + 1) {
            *o = false;
        }
    }
    out
}

fn pct(used: f64, limit: f64) -> f64 {
    if limit > 0.0 {
        used / limit
    } else {
        0.0
    }
}

fn tail(r: &GaugeRow, o: &TreeGaugeOpts, show_limit: bool) -> String {
    let used = o.unit.fmt(r.used);
    match r.limit.map(clean).filter(|l| *l > 0.0) {
        Some(l) if show_limit => format!(" {:.0}% of {}", pct(clean(r.used), l) * 100.0, o.unit.fmt(l)),
        Some(l) => format!(" {:.0}%", pct(clean(r.used), l) * 100.0),
        None => format!(" {used}"),
    }
}

/// Plans the columns for `area`: label column as wide as the widest indented label (capped), then the
/// gauge; narrow areas drop the ETA, then "of <limit>", then shrink the bar (min 4 cells), then drop it.
pub fn layout(rows: &[GaugeRow], area: Rect, opts: &TreeGaugeOpts, ascii: bool) -> TreeGaugeLayout {
    let g = guides(rows, ascii);
    let w = area.width as usize;
    let h = area.height as usize;
    let want_label = rows
        .iter()
        .zip(&g)
        .map(|(r, s)| 2 + width(s) + width(&r.label))
        .max()
        .unwrap_or(0);
    let tail_w = |show_limit: bool| {
        rows.iter()
            .map(|r| width(&tail(r, opts, show_limit)))
            .max()
            .unwrap_or(0)
    };
    let eta_w = rows
        .iter()
        .filter_map(|r| r.eta.as_ref())
        .map(|e| width(e) + 2)
        .max()
        .unwrap_or(0);
    let any_limit = rows.iter().any(|r| r.limit.is_some_and(|l| clean(l) > 0.0));
    // label: at least 12 cells (or what it needs), at most 40 % of the width
    let label_w = want_label.min((w * 2 / 5).max(12)).min(w);
    let mut plan = (0usize, false, false);
    for (show_limit, show_eta) in [(true, true), (true, false), (false, false)] {
        // label, gap, `[`, the closing tick, the text, `]`
        let fixed = label_w + 1 + 3 + tail_w(show_limit) + if show_eta { eta_w } else { 0 };
        let room = w.saturating_sub(fixed);
        if room >= 8 || (!show_limit && room >= 4) {
            plan = (room.min(24), show_limit, show_eta);
            break;
        }
    }
    if !any_limit {
        plan.0 = 0;
    }
    let (bar_w, show_limit, show_eta) = plan;
    let (visible, more) = if rows.len().saturating_sub(opts.offset) <= h {
        ((opts.offset.min(rows.len())..rows.len()).collect(), 0)
    } else if h == 0 {
        (Vec::new(), rows.len())
    } else {
        let shown = h - 1;
        let start = opts.offset.min(rows.len());
        let end = (start + shown).min(rows.len());
        ((start..end).collect(), rows.len() - (end - start))
    };
    TreeGaugeLayout {
        area,
        guides: g,
        label_w,
        bar_w,
        show_limit,
        show_eta,
        visible,
        more,
    }
}

/// Draws rows with their gauges.
pub fn render(
    rows: &[GaugeRow],
    area: Rect,
    opts: &TreeGaugeOpts,
    buf: &mut Buffer,
    v: &Viz,
) -> TreeGaugeLayout {
    let l = layout(rows, area, opts, v.ascii());
    if area.width == 0 || area.height == 0 {
        return l;
    }
    if rows.is_empty() {
        note(buf, area, v, "nothing to show");
        return l;
    }
    let fill_glyph = "|";
    let track = if v.ascii() { "." } else { "·" };
    let fore = if v.ascii() { "o" } else { "◇" };
    for (line, &i) in l.visible.iter().enumerate() {
        let r = &rows[i];
        let y = area.y as i32 + line as i32;
        let mut x = area.x as i32;
        let label_style = if r.selected {
            v.t("ui.selection")
        } else if r.reclaimable {
            v.t("ui.accent")
        } else {
            v.t("ui.text")
        };
        // the mark sits in a fixed first column, then the tree guides, then the label
        let mark = if r.selected {
            v.g.select
        } else if r.reclaimable {
            v.reclaim_mark()
        } else {
            " "
        };
        x = put(buf, area, x, y, &format!("{mark} "), label_style);
        x = put(buf, area, x, y, &l.guides[i], v.t("ui.faint"));
        let room = l.label_w.saturating_sub(2 + width(&l.guides[i]));
        put(buf, area, x, y, &v.fit(&r.label, room), label_style);
        x = area.x as i32 + l.label_w as i32 + 1;
        let limit = r.limit.map(clean).filter(|l| *l > 0.0);
        let used = clean(r.used);
        if let (Some(lim), true) = (limit, l.bar_w > 0) {
            let share = pct(used, lim);
            let bar_style = if share >= opts.crit {
                v.t("state.crit")
            } else if share >= opts.warn {
                v.t("state.warn")
            } else {
                v.t("chart.bar.fill")
            };
            let f = r.forecast.map(clean);
            let scale = lim.max(used).max(f.unwrap_or(0.0));
            let bw = l.bar_w;
            let cell = |val: f64| ((val / scale) * bw as f64).round() as usize;
            let filled = cell(used).min(bw);
            let f_at = f.map(|fv| cell(fv).saturating_sub(1).min(bw - 1));
            // the limit tick sits on the cell after the last one inside the limit; inside the bar (the
            // scale is past the limit) it never shares the forecast's cell
            let mut tick = ((lim / scale) * bw as f64).floor() as usize;
            if tick < bw && f_at == Some(tick) {
                tick = tick.saturating_sub(1);
            }
            x = put(buf, area, x, y, "[", v.t("ui.border"));
            for c in 0..bw {
                // the limit tick stays visible over an overfilled bar
                let (sym, st): (&str, Style) = if f_at == Some(c) && c >= filled {
                    (fore, v.t("ui.text"))
                } else if tick < bw && c == tick {
                    (if v.ascii() { "!" } else { "┃" }, v.t("ui.border.focus"))
                } else if c < filled {
                    (fill_glyph, bar_style)
                } else {
                    (track, v.t("chart.bar.track"))
                };
                x = put(buf, area, x, y, sym, st);
            }
            // the limit tick closes the bar when the scale is the limit; otherwise it is inside the bar
            let close = if tick >= bw { "|" } else { " " };
            x = put(buf, area, x, y, close, v.t("ui.border.focus"));
        } else if l.bar_w > 0 {
            x += l.bar_w as i32 + 2;
        }
        let t = tail(r, opts, l.show_limit);
        let text_style = if r.reclaimable {
            v.t("ui.accent")
        } else {
            v.t("text.number")
        };
        x = put(buf, area, x, y, &t, text_style);
        if l.show_eta {
            if let Some(e) = &r.eta {
                x = put(buf, area, x, y, &format!("  {e}"), v.t("state.warn"));
            }
        }
        if limit.is_some() && l.bar_w > 0 {
            put(buf, area, x, y, "]", v.t("ui.border"));
        }
    }
    if l.more > 0 {
        let y = area.y as i32 + l.visible.len() as i32;
        let s = format!("{} {} more", v.g.ellipsis, l.more);
        put(
            buf,
            area,
            area.x as i32,
            y,
            &v.clip(&s, area.width as usize),
            v.t("ui.muted"),
        );
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(depth: u8, label: &str) -> GaugeRow {
        GaugeRow {
            depth,
            label: label.into(),
            ..Default::default()
        }
    }

    #[test]
    fn tree_guides() {
        let rows = vec![
            row(0, "node"),
            row(1, "ns-a"),
            row(2, "pod-1"),
            row(3, "c1"),
            row(2, "pod-2"),
            row(1, "ns-b"),
            row(2, "pod-3"),
        ];
        let g = guides(&rows, false);
        assert_eq!(g, vec!["", "├ ", "│ ├ ", "│ │ └ ", "│ └ ", "└ ", "  └ "]);
        let a = guides(&rows, true);
        assert_eq!(a[3], "| | `-");
        assert!(guides(&[], false).is_empty());
    }

    #[test]
    fn plan_degrades_with_width() {
        let rows = vec![GaugeRow {
            depth: 0,
            label: "web-7f9c".into(),
            used: 1.24e9,
            limit: Some(2.0e9),
            eta: Some("~4 min".into()),
            ..Default::default()
        }];
        let o = TreeGaugeOpts::default();
        let wide = layout(&rows, Rect::new(0, 0, 120, 5), &o, false);
        assert!(wide.show_eta && wide.show_limit && wide.bar_w == 24);
        let mid = layout(&rows, Rect::new(0, 0, 40, 5), &o, false);
        assert!(mid.bar_w >= 4 && !mid.show_eta);
        let tiny = layout(&rows, Rect::new(0, 0, 10, 5), &o, false);
        assert_eq!(tiny.bar_w, 0);
        // rows past the height collapse into "N more"
        let many: Vec<GaugeRow> = (0..10).map(|i| row(0, &format!("r{i}"))).collect();
        let l = layout(&many, Rect::new(0, 0, 60, 4), &o, false);
        assert_eq!((l.visible.len(), l.more), (3, 7));
        assert_eq!(l.hit(1), Some(1));
        assert_eq!(l.hit(9), None);
    }
}
