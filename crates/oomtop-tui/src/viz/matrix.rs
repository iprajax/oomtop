//! Adjacency matrix for a client × server graph (who talks to which model server / sandbox):
//!
//! ```text
//!                   A   B   C   Σ
//! Claude Code     ▓12 ░ 3   ·  15
//! Codex           ░ 2 ▒ 7   ·   9
//! total            14  10   0  24
//! A sd-server  B ollama  C lm-studio
//! ```
//!
//! Rows are clients, columns are servers indexed by letter with a legend below. Each cell shows a shade
//! (log scale of the count, `░▒▓█` / `.:=#`) plus the count when it fits in two digits; zero is a faint
//! `·`. Rows and columns are sorted by total (largest first) unless told otherwise, with totals on the
//! right and the bottom. When there is not enough room the smallest rows/columns merge into "other" (`+`).
//! The selection draws a crosshair: the row and the column in bold, the crossing cell in reverse.
//!
//! [`layout`] is pure (slots, merging, sums, hit-testing); [`render`] draws.

use super::{clean, note, put, width, Unit, Viz};
use crate::render::rjust;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatrixData {
    /// Clients (row labels).
    pub rows: Vec<String>,
    /// Servers (column labels).
    pub cols: Vec<String>,
    /// Sparse counts `(row, col, count)`; out-of-range indexes are ignored, duplicates add up.
    pub cells: Vec<(usize, usize, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatrixOpts {
    /// Selected `(row, col)` in input indexes.
    pub sel: Option<(usize, usize)>,
    /// Sort rows and columns by total, largest first (else the input order).
    pub sort: bool,
    pub unit: Unit,
}

impl Default for MatrixOpts {
    fn default() -> Self {
        MatrixOpts {
            sel: None,
            sort: true,
            unit: Unit::Count,
        }
    }
}

/// A shown row or column: one input entry, or several merged into "other".
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub label: String,
    /// Column key (`A`, `B`, … `+` for other); empty for rows.
    pub key: String,
    pub members: Vec<usize>,
    pub other: bool,
    pub total: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatrixLayout {
    pub area: Rect,
    pub label_w: u16,
    /// Width of one cell column.
    pub cell_w: u16,
    pub total_w: u16,
    pub rows: Vec<Slot>,
    pub cols: Vec<Slot>,
    /// `rows.len() × cols.len()` sums, row-major.
    pub grid: Vec<f64>,
    pub max: f64,
    pub grand_total: f64,
    /// Legend lines (`A sd-server  B ollama`).
    pub legend: Vec<String>,
    /// Selected `(row slot, col slot)`.
    pub sel: Option<(usize, usize)>,
}

const CELL_W: usize = 4;

fn key(i: usize) -> String {
    const K: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    match K.get(i) {
        Some(c) => (*c as char).to_string(),
        None => format!("{}", i - K.len()),
    }
}

/// Shade level 1..=4 of a positive count on a log scale up to `max`.
pub fn level(count: f64, max: f64) -> usize {
    if count <= 0.0 || max <= 0.0 {
        return 0;
    }
    let f = (1.0 + count).ln() / (1.0 + max).ln();
    (1 + (f * 3.0).round() as usize).clamp(1, 4)
}

/// Keeps the first `room` of `order` as their own slots; when they do not all fit, `room - 1` slots plus
/// one "other" slot.
fn slots(order: &[usize], labels: &[String], totals: &[f64], room: usize, cols: bool) -> Vec<Slot> {
    let mut out = Vec::new();
    if room == 0 || order.is_empty() {
        return out;
    }
    let own = if order.len() <= room {
        order.len()
    } else {
        room - 1
    };
    for (k, &i) in order.iter().take(own).enumerate() {
        out.push(Slot {
            label: labels[i].clone(),
            key: if cols { key(k) } else { String::new() },
            members: vec![i],
            other: false,
            total: totals[i],
        });
    }
    if own < order.len() {
        let members: Vec<usize> = order[own..].to_vec();
        out.push(Slot {
            label: format!("{} other", members.len()),
            key: if cols { "+".into() } else { String::new() },
            total: members.iter().map(|i| totals[*i]).sum(),
            members,
            other: true,
        });
    }
    out
}

/// Wraps `A label` legend entries into lines of at most `w` cells.
fn legend_lines(cols: &[Slot], w: usize, clip: &dyn Fn(&str, usize) -> String) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in cols {
        let e = clip(&format!("{} {}", c.key, c.label), w.max(1));
        if !cur.is_empty() && width(&cur) + 2 + width(&e) > w {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push_str("  ");
        }
        cur.push_str(&e);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Plans the matrix for `area`. `ellipsis` is used to clip legend entries.
pub fn layout(d: &MatrixData, area: Rect, opts: &MatrixOpts, ellipsis: &str) -> MatrixLayout {
    let mut out = MatrixLayout {
        area,
        cell_w: CELL_W as u16,
        ..Default::default()
    };
    let (nr, nc) = (d.rows.len(), d.cols.len());
    let (w, h) = (area.width as usize, area.height as usize);
    if nr == 0 || nc == 0 || h < 3 {
        return out;
    }
    let mut rt = vec![0.0; nr];
    let mut ct = vec![0.0; nc];
    for &(r, c, v) in &d.cells {
        if r < nr && c < nc {
            let v = clean(v);
            rt[r] += v;
            ct[c] += v;
        }
    }
    let mut ro: Vec<usize> = (0..nr).collect();
    let mut co: Vec<usize> = (0..nc).collect();
    if opts.sort {
        fn desc(t: &[f64]) -> impl Fn(&usize, &usize) -> std::cmp::Ordering + '_ {
            move |a, b| t[*b].partial_cmp(&t[*a]).unwrap_or(std::cmp::Ordering::Equal)
        }
        ro.sort_by(desc(&rt));
        co.sort_by(desc(&ct));
    }
    let grand: f64 = rt.iter().sum();
    let total_w = opts.unit.fmt(grand).len().max(3) + 1;
    let want_label = d.rows.iter().map(|r| width(r) + 2).max().unwrap_or(0).max(7);
    let label_w = want_label.min(24).min(w / 3).max(6.min(w));
    let col_room = w.saturating_sub(label_w + total_w) / CELL_W;
    if col_room == 0 {
        return out;
    }
    let cols = slots(&co, &d.cols, &ct, col_room, true);
    let clip = |s: &str, n: usize| crate::render::fit_with(s, n, ellipsis).trim_end().to_string();
    let mut legend = legend_lines(&cols, w, &clip);
    // header + total row + legend + grid rows; the legend gives way to at least two grid rows
    let min_grid = nr.min(2);
    let legend_room = h.saturating_sub(2 + min_grid);
    legend.truncate(legend_room);
    let grid_room = h - 2 - legend.len();
    let rows = slots(&ro, &d.rows, &rt, grid_room, false);
    let mut col_of = vec![usize::MAX; nc];
    for (k, s) in cols.iter().enumerate() {
        for m in &s.members {
            col_of[*m] = k;
        }
    }
    let mut row_of = vec![usize::MAX; nr];
    for (k, s) in rows.iter().enumerate() {
        for m in &s.members {
            row_of[*m] = k;
        }
    }
    let mut grid = vec![0.0; rows.len() * cols.len()];
    for &(r, c, v) in &d.cells {
        if r < nr && c < nc {
            grid[row_of[r] * cols.len() + col_of[c]] += clean(v);
        }
    }
    out.max = grid.iter().copied().fold(0.0, f64::max);
    out.sel = opts
        .sel
        .filter(|(r, c)| *r < nr && *c < nc)
        .map(|(r, c)| (row_of[r], col_of[c]));
    out.label_w = label_w as u16;
    out.total_w = total_w as u16;
    out.grid = grid;
    out.rows = rows;
    out.cols = cols;
    out.grand_total = grand;
    out.legend = legend;
    out
}

impl MatrixLayout {
    pub fn cell(&self, r: usize, c: usize) -> f64 {
        self.grid.get(r * self.cols.len() + c).copied().unwrap_or(0.0)
    }

    /// `(row slot, col slot)` under a screen cell; `(row, usize::MAX)` on a row label or total,
    /// `(usize::MAX, col)` on a column header or total.
    pub fn hit(&self, x: u16, y: u16) -> Option<(usize, usize)> {
        let a = self.area;
        if self.cols.is_empty() || x < a.x || y < a.y || x >= a.x + a.width || y >= a.y + a.height {
            return None;
        }
        let gx = x - a.x;
        let col = if gx >= self.label_w {
            let c = ((gx - self.label_w) / self.cell_w) as usize;
            if c < self.cols.len() {
                c
            } else {
                usize::MAX
            }
        } else {
            usize::MAX
        };
        let gy = (y - a.y) as usize;
        let row = if gy == 0 || gy > self.rows.len() + 1 {
            return if gy == 0 && col != usize::MAX {
                Some((usize::MAX, col))
            } else {
                None
            };
        } else if gy == self.rows.len() + 1 {
            usize::MAX
        } else {
            gy - 1
        };
        if row == usize::MAX && col == usize::MAX {
            return None;
        }
        Some((row, col))
    }

    /// Slot of input row / column.
    pub fn row_slot(&self, input_row: usize) -> Option<usize> {
        self.rows.iter().position(|s| s.members.contains(&input_row))
    }
    pub fn col_slot(&self, input_col: usize) -> Option<usize> {
        self.cols.iter().position(|s| s.members.contains(&input_col))
    }
}

/// `n` in at most `room` cells: the unit's own format, else a shorter count ("6k", "12M"); `None` when
/// nothing fits.
pub fn compact(n: f64, unit: Unit, room: usize) -> Option<String> {
    let t = unit.fmt(n);
    if width(&t) <= room {
        return Some(t);
    }
    if unit == Unit::Count {
        for (div, suffix) in [(1e3, "k"), (1e6, "M"), (1e9, "G")] {
            let t = format!("{:.0}{suffix}", clean(n) / div);
            if width(&t) <= room {
                return Some(t);
            }
        }
    }
    None
}

/// Draws a layout.
pub fn render(layout: &MatrixLayout, opts: &MatrixOpts, buf: &mut Buffer, v: &Viz) {
    let a = layout.area;
    if layout.rows.is_empty() || layout.cols.is_empty() {
        note(buf, a, v, "nothing to show");
        return;
    }
    let (lw, cw) = (layout.label_w as i32, layout.cell_w as i32);
    let (sr, sc) = layout.sel.unwrap_or((usize::MAX, usize::MAX));
    let x0 = a.x as i32;
    let y0 = a.y as i32;
    let tot_x = x0 + lw + cw * layout.cols.len() as i32;
    let sum_head = if v.ascii() { "sum" } else { "Σ" };
    // header
    for (c, s) in layout.cols.iter().enumerate() {
        let st = if c == sc {
            v.t("ui.selection")
        } else {
            v.t("text.label")
        };
        put(buf, a, x0 + lw + cw * c as i32 + cw - 1, y0, &s.key, st);
    }
    put(
        buf,
        a,
        tot_x,
        y0,
        &rjust(sum_head, layout.total_w as usize),
        v.t("text.label"),
    );
    let dot = if v.ascii() { "." } else { "·" };
    for (r, s) in layout.rows.iter().enumerate() {
        let y = y0 + 1 + r as i32;
        let (mark, st) = if r == sr {
            (v.g.select, v.t("ui.selection"))
        } else if s.other {
            (" ", v.t("ui.muted"))
        } else {
            (" ", v.t("ui.text"))
        };
        put(
            buf,
            a,
            x0,
            y,
            &v.fit(&format!("{mark} {}", s.label), lw as usize - 1),
            st,
        );
        for c in 0..layout.cols.len() {
            let n = layout.cell(r, c);
            let x = x0 + lw + cw * c as i32;
            let cross = r == sr || c == sc;
            let (shade_st, num_st) = if r == sr && c == sc {
                (v.t("ui.selection"), v.t("ui.selection"))
            } else if cross {
                (v.t("text.headline"), v.t("text.headline"))
            } else {
                (v.t("chart.bar.fill"), v.t("text.number"))
            };
            if n <= 0.0 {
                put(
                    buf,
                    a,
                    x + cw - 1,
                    y,
                    dot,
                    if cross { shade_st } else { v.t("ui.faint") },
                );
                continue;
            }
            let sh = v.shade(level(n, layout.max));
            let num = opts.unit.fmt(n);
            if width(&num) <= (cw - 2) as usize {
                put(buf, a, x + 1, y, sh, shade_st);
                put(buf, a, x + 2, y, &rjust(&num, (cw - 2) as usize), num_st);
            } else {
                put(buf, a, x + 1, y, &sh.repeat((cw - 1) as usize), shade_st);
            }
        }
        put(
            buf,
            a,
            tot_x,
            y,
            &rjust(&opts.unit.fmt(s.total), layout.total_w as usize),
            v.t("text.number"),
        );
    }
    let ty = y0 + 1 + layout.rows.len() as i32;
    put(buf, a, x0, ty, &v.fit("  total", lw as usize), v.t("text.label"));
    for (c, s) in layout.cols.iter().enumerate() {
        let st = if c == sc {
            v.t("text.headline")
        } else {
            v.t("text.number")
        };
        let room = (cw - 1) as usize;
        let t = compact(s.total, opts.unit, room)
            .unwrap_or_else(|| v.shade(level(s.total, layout.max)).repeat(room));
        put(buf, a, x0 + lw + cw * c as i32 + 1, ty, &rjust(&t, room), st);
    }
    put(
        buf,
        a,
        tot_x,
        ty,
        &rjust(&opts.unit.fmt(layout.grand_total), layout.total_w as usize),
        v.t("text.headline"),
    );
    for (i, l) in layout.legend.iter().enumerate() {
        put(buf, a, x0, ty + 1 + i as i32, l, v.t("ui.muted"));
    }
}

/// Layout + draw.
pub fn draw(d: &MatrixData, area: Rect, opts: &MatrixOpts, buf: &mut Buffer, v: &Viz) -> MatrixLayout {
    let l = layout(d, area, opts, v.g.ellipsis);
    render(&l, opts, buf, v);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(nr: usize, nc: usize) -> MatrixData {
        let mut cells = Vec::new();
        for r in 0..nr {
            for c in 0..nc {
                if (r + c) % 3 != 0 {
                    cells.push((r, c, ((r + 1) * (c + 2)) as f64));
                }
            }
        }
        MatrixData {
            rows: (0..nr).map(|i| format!("client{i}")).collect(),
            cols: (0..nc).map(|i| format!("server{i}")).collect(),
            cells,
        }
    }

    #[test]
    fn sums_merging_and_selection() {
        let d = data(30, 40);
        let total: f64 = d.cells.iter().map(|c| c.2).sum();
        let o = MatrixOpts {
            sel: Some((29, 39)),
            ..Default::default()
        };
        let l = layout(&d, Rect::new(0, 0, 60, 12), &o, "…");
        assert!(l.cols.last().unwrap().other && l.rows.last().unwrap().other);
        assert!(l.cols.len() * 4 + l.label_w as usize + l.total_w as usize <= 60);
        assert!(l.rows.len() + 2 + l.legend.len() <= 12);
        assert_eq!(l.grid.iter().sum::<f64>(), total, "merging keeps every count");
        assert_eq!(l.rows.iter().map(|s| s.total).sum::<f64>(), total);
        assert_eq!(l.cols.iter().map(|s| s.total).sum::<f64>(), total);
        assert_eq!(l.grand_total, total);
        // sorted largest first
        assert!(l
            .rows
            .windows(2)
            .take(l.rows.len() - 2)
            .all(|p| p[0].total >= p[1].total));
        // the biggest client is the last input row; the selection points into "other" or a slot
        assert_eq!(l.rows[0].members, vec![29]);
        assert_eq!(l.sel.map(|s| s.0), l.row_slot(29));
        // hit-testing
        let (x, y) = (l.label_w + 1, 1);
        assert_eq!(l.hit(x, y), Some((0, 0)));
        assert_eq!(l.hit(l.label_w + 4, 0), Some((usize::MAX, 1)));
        assert_eq!(l.hit(0, 0), None);
        assert_eq!(l.hit(200, 1), None);
        // everything fits when there is room
        let small = data(3, 3);
        let l = layout(&small, Rect::new(0, 0, 80, 10), &MatrixOpts::default(), "…");
        assert!(l.rows.iter().chain(&l.cols).all(|s| !s.other));
        assert_eq!(l.legend.len(), 1);
    }

    #[test]
    fn degenerate() {
        let o = MatrixOpts::default();
        assert!(layout(&MatrixData::default(), Rect::new(0, 0, 80, 10), &o, "…")
            .rows
            .is_empty());
        assert!(layout(&data(3, 3), Rect::new(0, 0, 80, 2), &o, "…")
            .rows
            .is_empty());
        assert!(layout(&data(3, 3), Rect::new(0, 0, 8, 10), &o, "…")
            .cols
            .is_empty());
        let mut d = data(2, 2);
        d.cells.push((9, 9, 5.0));
        d.cells.push((0, 0, f64::NAN));
        let l = layout(&d, Rect::new(0, 0, 80, 10), &o, "…");
        assert!(l.grid.iter().all(|v| v.is_finite()));
        assert_eq!(level(0.0, 10.0), 0);
        assert_eq!(level(1.0, 1e6), 1);
        assert_eq!(level(1e6, 1e6), 4);
        assert_eq!(compact(220.0, Unit::Count, 3).as_deref(), Some("220"));
        assert_eq!(compact(6084.0, Unit::Count, 3).as_deref(), Some("6k"));
        assert_eq!(compact(12_400_000.0, Unit::Count, 3).as_deref(), Some("12M"));
        assert_eq!(compact(3.0 * 1024.0 * 1024.0 * 1024.0, Unit::Bytes, 3), None);
    }
}
