//! Lifelines: one row per item from its start to now on a log-like time axis, with marks where the item
//! was active, then a value and a short status column.
//!
//! ```text
//!                      7d        1d        1h       10m  now
//! GradleDaemon            ├──▪▪──────────────────────────┤   3.1G  idle 19h
//! old-session      ├─▪▪▪▪──────────╳                          0B  ended 2h
//! ```
//!
//! Time is "seconds ago" (0 = now). Ticks are spaced evenly and the axis is piecewise-logarithmic
//! (`ln(1 + age)`) between them, so a week and the last ten minutes both get room. A start older than
//! the first tick is drawn with an open cap `◂` / `<` at the left edge. Alive items end at "now" with
//! `┤` / `|`; ended items close with `╳` / `x` where they ended.
//!
//! [`layout`] is pure (columns, axis, per-row spans and marks); [`render`] draws it.

use super::{note, put, set, width, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// When an item was active.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Activity {
    #[default]
    None,
    /// `(from, to)` in seconds ago (`from >= to`; the order is fixed if swapped).
    Intervals(Vec<(f64, f64)>),
    /// A coarse bitmap over the last `span_s` seconds, oldest bucket first.
    Bitmap { span_s: f64, bits: Vec<bool> },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lifeline {
    pub label: String,
    /// Seconds ago the item started.
    pub start_ago: f64,
    /// Seconds ago it ended; `None` = still alive.
    pub end_ago: Option<f64>,
    pub activity: Activity,
    /// Right-hand value text ("3.1G").
    pub value: String,
    /// Short status ("idle 19h").
    pub status: String,
    pub selected: bool,
    pub reclaimable: bool,
}

/// Axis ticks as `(seconds ago, label)`, oldest first; the last is usually `(0, "now")`.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeAxis {
    pub ticks: Vec<(f64, String)>,
}

impl Default for TimeAxis {
    /// `7d · 1d · 1h · 10m · now`.
    fn default() -> Self {
        TimeAxis::new(&[
            (7.0 * 86400.0, "7d"),
            (86400.0, "1d"),
            (3600.0, "1h"),
            (600.0, "10m"),
            (0.0, "now"),
        ])
    }
}

impl TimeAxis {
    pub fn new(ticks: &[(f64, &str)]) -> Self {
        let mut t: Vec<(f64, String)> = ticks
            .iter()
            .filter(|(a, _)| a.is_finite() && *a >= 0.0)
            .map(|(a, l)| (*a, l.to_string()))
            .collect();
        t.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        t.dedup_by(|a, b| a.0 == b.0);
        TimeAxis { ticks: t }
    }

    /// Position 0..=1 (0 = oldest tick, 1 = newest) of an age; clamped to the axis.
    pub fn pos(&self, age: f64) -> f64 {
        let t = &self.ticks;
        if t.len() < 2 {
            return 1.0;
        }
        let age = if age.is_finite() { age.max(0.0) } else { 0.0 };
        let f = |a: f64| (1.0 + a).ln();
        let seg = 1.0 / (t.len() - 1) as f64;
        if age >= t[0].0 {
            return 0.0;
        }
        if age <= t[t.len() - 1].0 {
            return 1.0;
        }
        for i in 0..t.len() - 1 {
            let (a0, a1) = (t[i].0, t[i + 1].0);
            if age <= a0 && age >= a1 {
                let span = f(a0) - f(a1);
                let k = if span > 0.0 { (f(a0) - f(age)) / span } else { 0.0 };
                return (i as f64 + k) * seg;
            }
        }
        1.0
    }

    /// Inverse of [`TimeAxis::pos`]: the age at position 0..=1.
    pub fn age_at(&self, p: f64) -> f64 {
        let t = &self.ticks;
        if t.len() < 2 {
            return 0.0;
        }
        let p = p.clamp(0.0, 1.0) * (t.len() - 1) as f64;
        let i = (p.floor() as usize).min(t.len() - 2);
        let k = p - i as f64;
        let f = |a: f64| (1.0 + a).ln();
        let (a0, a1) = (f(t[i].0), f(t[i + 1].0));
        (a0 + (a1 - a0) * k).exp() - 1.0
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LifelinesOpts {
    pub axis: TimeAxis,
    /// Label column width; `None` = widest label, capped at a third of the width.
    pub label_w: Option<u16>,
}

/// One laid-out row.
#[derive(Debug, Clone, PartialEq)]
pub struct LifeRow {
    /// Index into the input.
    pub item: usize,
    pub y: u16,
    /// Plot columns (absolute x) of the start and end cap; `open` = started before the axis.
    pub x0: u16,
    pub x1: u16,
    pub open: bool,
    pub ended: bool,
    /// Absolute x of active cells, sorted, unique.
    pub marks: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LifelinesLayout {
    pub area: Rect,
    pub label_w: u16,
    /// Plot columns (absolute x, width).
    pub plot_x: u16,
    pub plot_w: u16,
    pub value_w: u16,
    pub status_w: u16,
    /// Tick label positions: (absolute x of the tick, label).
    pub ticks: Vec<(u16, String)>,
    pub rows: Vec<LifeRow>,
    /// Items not shown (the last line says "N more").
    pub more: usize,
}

impl LifelinesLayout {
    /// The item on screen row `y`.
    pub fn hit(&self, _x: u16, y: u16) -> Option<usize> {
        self.rows.iter().find(|r| r.y == y).map(|r| r.item)
    }

    /// Plot column of an age (absolute x), `None` without a plot.
    pub fn x_of(&self, axis: &TimeAxis, age: f64) -> Option<u16> {
        if self.plot_w == 0 {
            return None;
        }
        let p = axis.pos(age);
        Some(self.plot_x + (p * (self.plot_w - 1) as f64).round() as u16)
    }

    /// Age under plot column `x` (absolute), for a hover readout.
    pub fn age_at(&self, axis: &TimeAxis, x: u16) -> Option<f64> {
        if self.plot_w == 0 || x < self.plot_x || x >= self.plot_x + self.plot_w {
            return None;
        }
        let p = if self.plot_w == 1 {
            1.0
        } else {
            (x - self.plot_x) as f64 / (self.plot_w - 1) as f64
        };
        Some(axis.age_at(p))
    }
}

fn intervals(a: &Activity) -> Vec<(f64, f64)> {
    match a {
        Activity::None => Vec::new(),
        Activity::Intervals(v) => v
            .iter()
            .filter(|(f, t)| f.is_finite() && t.is_finite())
            .map(|(f, t)| (f.max(*t).max(0.0), f.min(*t).max(0.0)))
            .collect(),
        Activity::Bitmap { span_s, bits } => {
            let n = bits.len();
            if n == 0 || !span_s.is_finite() || *span_s <= 0.0 {
                return Vec::new();
            }
            let step = span_s / n as f64;
            let mut out = Vec::new();
            let mut i = 0;
            while i < n {
                if !bits[i] {
                    i += 1;
                    continue;
                }
                let s = i;
                while i < n && bits[i] {
                    i += 1;
                }
                out.push((span_s - s as f64 * step, span_s - i as f64 * step));
            }
            out
        }
    }
}

/// Lays out `items` (already in the caller's order) in `area`: an axis row, then one row per item; when
/// they do not fit, the last line is "N more". Narrow areas drop the status column, then the value.
pub fn layout(items: &[Lifeline], area: Rect, opts: &LifelinesOpts) -> LifelinesLayout {
    let mut out = LifelinesLayout {
        area,
        ..Default::default()
    };
    if area.width < 4 || area.height < 2 || items.is_empty() {
        return out;
    }
    let w = area.width as usize;
    let lab = |i: &Lifeline| width(&i.label) + 2;
    let label_w = opts
        .label_w
        .map(|v| v as usize)
        .unwrap_or_else(|| items.iter().map(lab).max().unwrap_or(0).min(24))
        .min(w / 3)
        .max(4.min(w));
    let mut value_w = items.iter().map(|i| width(&i.value)).max().unwrap_or(0);
    let mut status_w = items.iter().map(|i| width(&i.status)).max().unwrap_or(0).min(14);
    let gaps = |v: usize, s: usize| (if v > 0 { v + 1 } else { 0 }) + if s > 0 { s + 2 } else { 0 };
    // the plot wants at least 16 cells (8 at the very least)
    if w < label_w + 16 + gaps(value_w, status_w) {
        status_w = 0;
    }
    if w < label_w + 8 + gaps(value_w, status_w) {
        value_w = 0;
    }
    let plot_w = w.saturating_sub(label_w + gaps(value_w, status_w) + 1);
    if plot_w < 2 {
        return out;
    }
    out.label_w = label_w as u16;
    out.plot_x = area.x + label_w as u16;
    out.plot_w = plot_w as u16;
    out.value_w = value_w as u16;
    out.status_w = status_w as u16;
    // tick labels: first left-aligned, last right-aligned, the others centred; skipped when they collide
    let mut next_free = out.plot_x as usize;
    let n = opts.axis.ticks.len();
    for (k, (age, label)) in opts.axis.ticks.iter().enumerate() {
        let x = out.x_of(&opts.axis, *age).unwrap_or(out.plot_x) as usize;
        let lw = width(label);
        let start = if k == 0 {
            x
        } else if k == n - 1 {
            (x + 1).saturating_sub(lw)
        } else {
            x.saturating_sub(lw / 2)
        };
        if start < next_free || start + lw > out.plot_x as usize + plot_w {
            continue;
        }
        out.ticks.push((x as u16, label.clone()));
        next_free = start + lw + 1;
    }
    let rows_room = area.height as usize - 1;
    let shown = if items.len() <= rows_room {
        items.len()
    } else {
        rows_room - 1
    };
    out.more = items.len() - shown;
    let oldest = opts.axis.ticks.first().map(|t| t.0).unwrap_or(0.0);
    for (k, it) in items.iter().take(shown).enumerate() {
        let start = if it.start_ago.is_finite() {
            it.start_ago.max(0.0)
        } else {
            0.0
        };
        let end = it
            .end_ago
            .map(|e| if e.is_finite() { e.clamp(0.0, start) } else { 0.0 });
        let x0 = out.x_of(&opts.axis, start).unwrap_or(out.plot_x);
        let x1 = out
            .x_of(&opts.axis, end.unwrap_or(0.0))
            .unwrap_or(out.plot_x)
            .max(x0);
        let mut marks: Vec<u16> = Vec::new();
        for (f, t) in intervals(&it.activity) {
            // only the part inside the item's life
            let f = f.min(start);
            let t = t.max(end.unwrap_or(0.0));
            if f < t {
                continue;
            }
            let (a, b) = (
                out.x_of(&opts.axis, f).unwrap_or(x0),
                out.x_of(&opts.axis, t).unwrap_or(x1),
            );
            marks.extend(a.max(x0)..=b.min(x1));
        }
        marks.sort_unstable();
        marks.dedup();
        out.rows.push(LifeRow {
            item: k,
            y: area.y + 1 + k as u16,
            x0,
            x1,
            open: start > oldest && oldest > 0.0,
            ended: end.is_some(),
            marks,
        });
    }
    out
}

/// Draws `layout` (made from the same `items` and `opts`).
pub fn render(items: &[Lifeline], layout: &LifelinesLayout, buf: &mut Buffer, v: &Viz) {
    let area = layout.area;
    if layout.plot_w == 0 {
        note(buf, area, v, "nothing to show");
        return;
    }
    let a = v.ascii();
    let (line, mark, cap_l, open_l, cap_alive, cap_end, grid) = if a {
        ("-", "=", "|", "<", "|", "x", ":")
    } else {
        ("─", "▪", "├", "◂", "┤", "╳", "┊")
    };
    let y0 = area.y as i32;
    for (x, label) in &layout.ticks {
        let lw = width(label) as i32;
        let first = layout.ticks.first().map(|t| t.0) == Some(*x) && *x == layout.plot_x;
        let last = *x + 1 == layout.plot_x + layout.plot_w;
        let start = if first {
            *x as i32
        } else if last {
            *x as i32 + 1 - lw
        } else {
            *x as i32 - lw / 2
        };
        put(buf, area, start, y0, label, v.t("text.label"));
    }
    let right = layout.plot_x as i32 + layout.plot_w as i32 + 1;
    for r in &layout.rows {
        let it = &items[r.item];
        let y = r.y as i32;
        // faint gridlines at the ticks where the row has no line
        for (x, _) in &layout.ticks {
            if *x < r.x0 || *x > r.x1 {
                set(buf, area, *x as i32, y, grid, v.t("ui.faint"));
            }
        }
        let (mark_sel, label_style) = if it.selected {
            (v.g.select, v.t("ui.selection"))
        } else if it.reclaimable {
            (v.reclaim_mark(), v.t("ui.accent"))
        } else if r.ended {
            (" ", v.t("ui.muted"))
        } else {
            (" ", v.t("ui.text"))
        };
        let label = v.fit(
            &format!("{mark_sel} {}", it.label),
            layout.label_w.saturating_sub(1) as usize,
        );
        put(buf, area, area.x as i32, y, &label, label_style);
        let line_style = if r.ended {
            v.t("ui.faint")
        } else {
            v.t("ui.border")
        };
        for x in r.x0..=r.x1 {
            set(buf, area, x as i32, y, line, line_style);
        }
        let mark_style = if it.reclaimable {
            v.t("ui.accent")
        } else {
            v.t("chart.spark")
        };
        for x in &r.marks {
            set(buf, area, *x as i32, y, mark, mark_style);
        }
        let cap_style = v.t("ui.text");
        set(
            buf,
            area,
            r.x0 as i32,
            y,
            if r.open { open_l } else { cap_l },
            cap_style,
        );
        if r.x1 > r.x0 || r.ended {
            set(
                buf,
                area,
                r.x1 as i32,
                y,
                if r.ended { cap_end } else { cap_alive },
                if r.ended { v.t("ui.muted") } else { cap_style },
            );
        }
        let mut x = right;
        if layout.value_w > 0 {
            let s = crate::render::rjust(&it.value, layout.value_w as usize);
            let st = if it.reclaimable {
                v.t("ui.accent")
            } else {
                v.t("text.number")
            };
            x = put(buf, area, x, y, &s, st) + 2;
        }
        if layout.status_w > 0 {
            put(
                buf,
                area,
                x,
                y,
                &v.clip(&it.status, layout.status_w as usize),
                v.t("ui.muted"),
            );
        }
    }
    if layout.more > 0 {
        let y = layout.rows.last().map(|r| r.y as i32 + 1).unwrap_or(y0 + 1);
        let s = format!("  {} {} more", v.g.ellipsis, layout.more);
        put(
            buf,
            area,
            area.x as i32,
            y,
            &v.clip(&s, area.width as usize),
            v.t("ui.muted"),
        );
    }
}

/// Layout + draw; returns the layout for hit-testing.
pub fn draw(
    items: &[Lifeline],
    area: Rect,
    opts: &LifelinesOpts,
    buf: &mut Buffer,
    v: &Viz,
) -> LifelinesLayout {
    let l = layout(items, area, opts);
    render(items, &l, buf, v);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_is_monotonic_and_invertible() {
        let a = TimeAxis::default();
        assert_eq!(a.pos(1e9), 0.0);
        assert_eq!(a.pos(7.0 * 86400.0), 0.0);
        assert_eq!(a.pos(86400.0), 0.25);
        assert_eq!(a.pos(3600.0), 0.5);
        assert_eq!(a.pos(0.0), 1.0);
        assert_eq!(a.pos(f64::NAN), 1.0);
        let mut last = -1.0;
        for age in [1e7, 5e5, 1e5, 4e4, 3600.0, 1200.0, 600.0, 60.0, 1.0, 0.0] {
            let p = a.pos(age);
            assert!(p > last || (p == 0.0 && last == 0.0), "{age}: {p}");
            last = p;
            let back = a.age_at(p);
            if age <= 7.0 * 86400.0 {
                assert!((back - age).abs() <= 1e-6 * age.max(1.0), "{age} → {p} → {back}");
            }
        }
        // unsorted or degenerate ticks
        let b = TimeAxis::new(&[(0.0, "now"), (3600.0, "1h"), (f64::NAN, "x")]);
        assert_eq!(b.ticks.len(), 2);
        assert_eq!(b.pos(3600.0), 0.0);
        assert_eq!(TimeAxis::new(&[]).pos(5.0), 1.0);
    }

    #[test]
    fn rows_spans_and_marks() {
        let items = vec![
            Lifeline {
                label: "GradleDaemon".into(),
                start_ago: 2.0 * 86400.0,
                activity: Activity::Intervals(vec![(86400.0, 80000.0)]),
                value: "3.1G".into(),
                status: "idle 19h".into(),
                ..Default::default()
            },
            Lifeline {
                label: "old".into(),
                start_ago: 30.0 * 86400.0,
                end_ago: Some(7200.0),
                activity: Activity::Bitmap {
                    span_s: 86400.0,
                    bits: vec![true, false, false, true],
                },
                ..Default::default()
            },
        ];
        let o = LifelinesOpts::default();
        let l = layout(&items, Rect::new(0, 0, 80, 6), &o);
        assert_eq!(l.rows.len(), 2);
        assert_eq!(l.more, 0);
        let (r0, r1) = (&l.rows[0], &l.rows[1]);
        assert!(!r0.open && !r0.ended);
        assert_eq!(r0.x1, l.plot_x + l.plot_w - 1, "alive rows reach now");
        assert!(!r0.marks.is_empty() && r0.marks.iter().all(|m| *m >= r0.x0 && *m <= r0.x1));
        assert!(r1.open && r1.ended && r1.x0 == l.plot_x);
        assert!(r1.x1 < l.plot_x + l.plot_w - 1, "ended before now");
        // the 'now' bucket of the bitmap lies after the end: clipped away
        assert!(r1.marks.iter().all(|m| *m <= r1.x1));
        assert_eq!(l.ticks.first().map(|t| t.1.as_str()), Some("7d"));
        assert_eq!(l.hit(5, 1), Some(0));
        assert_eq!(l.hit(5, 0), None);
        assert!(l.age_at(&o.axis, l.plot_x).unwrap() >= 7.0 * 86400.0 - 1.0);
        // too many rows: N more
        let many: Vec<Lifeline> = (0..50)
            .map(|i| Lifeline {
                label: format!("s{i}"),
                start_ago: 100.0 * i as f64,
                ..Default::default()
            })
            .collect();
        let l = layout(&many, Rect::new(0, 0, 60, 10), &o);
        assert_eq!(l.rows.len(), 8);
        assert_eq!(l.more, 42);
        // degenerate
        assert_eq!(layout(&many, Rect::new(0, 0, 0, 0), &o).rows.len(), 0);
        assert_eq!(layout(&[], Rect::new(0, 0, 80, 10), &o).plot_w, 0);
        let narrow = layout(&items, Rect::new(0, 0, 24, 4), &o);
        assert_eq!(narrow.status_w, 0);
    }
}
