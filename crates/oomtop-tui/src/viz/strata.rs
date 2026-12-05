//! Strata: a stacked area chart of N series over time, anchored at zero, with a ceiling line, an optional
//! margin band below it and a forecast to the right of "now" (the total's projected continuation toward
//! the ceiling, dotted, with an ETA label). Or, with [`Baseline::Silhouette`] / [`Baseline::Wiggle`], a
//! streamgraph (Byron & Wattenberg; `d3.stackOffsetSilhouette` / `d3.stackOffsetWiggle` with
//! `d3.stackOrderInsideOut`).
//!
//! ```text
//!                                         now     ~6 min
//! ──────────────────────────────────────────┆─────·── ceiling 24G
//! ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄▃▅▆▇┆··  margin 2.0G
//! ▒▒▒▒▒▒▒▒▒▒▒▒ Chrome ▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒┆
//! ████████████ sd-server █████████████████┆
//! ```
//!
//! Layers are told apart by texture (`█ ░ ▓ ▒` / `# : = %`, alternating bottom to top), by direct labels
//! on their bands and, for the ones too thin to label, by a legend row; color only repeats it (the
//! accent marks a reclaimable layer). The top edge of the stack has eighth-block resolution; boundaries
//! inside the stack are cell resolution (a cell belongs to the layer covering most of it).
//!
//! [`layout`] is pure and computes the whole cell grid, label positions and scale; [`render`] paints it.
//! [`brush_deltas`] answers "what changed over this window" for a selected time range.

use super::{clean, note, put, resample, set, width, Unit, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Series {
    pub label: String,
    /// Samples, oldest first; every series is expected to have the same length (shorter ones are
    /// treated as missing at the end). NaN = no data (stacked as zero).
    pub values: Vec<f64>,
    pub reclaimable: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Baseline {
    /// Stacked from zero (the default; ceiling, margin and forecast apply).
    #[default]
    Zero,
    /// Streamgraph centred on zero (`d3.stackOffsetSilhouette`), layers ordered inside-out.
    Silhouette,
    /// Streamgraph minimising weighted wiggle (`d3.stackOffsetWiggle`), layers ordered inside-out.
    Wiggle,
}

/// Projection of the total after "now".
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Forecast {
    /// Projected totals at evenly spaced points from now to the forecast horizon.
    pub totals: Vec<f64>,
    /// Label for the crossing of the ceiling ("~6 min"); drawn over the crossing or at the end.
    pub eta: Option<String>,
    /// Share of the plot width given to the forecast, 0.1..=0.5 (0 = 0.25).
    pub width: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StrataOpts {
    pub baseline: Baseline,
    pub ceiling: Option<f64>,
    /// Height of the margin band below the ceiling (its lower edge is a dashed line).
    pub margin: Option<f64>,
    pub forecast: Option<Forecast>,
    /// Most layers drawn; the smallest (by mean) are merged into "other".
    pub max_layers: usize,
    /// Selected sample range `start..end` (indexes into the series values).
    pub brush: Option<(usize, usize)>,
    pub unit: Unit,
}

impl Default for StrataOpts {
    fn default() -> Self {
        StrataOpts {
            baseline: Baseline::Zero,
            ceiling: None,
            margin: None,
            forecast: None,
            max_layers: 6,
            brush: None,
            unit: Unit::Bytes,
        }
    }
}

/// A drawn layer: one series or the "other" bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub label: String,
    /// Input series indexes (several for "other").
    pub members: Vec<usize>,
    pub other: bool,
    pub reclaimable: bool,
    pub selected: bool,
    /// Texture index (position in the stack, bottom first).
    pub texture: usize,
    /// Value at "now" (last sample).
    pub last: f64,
}

/// What one plot cell shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cell {
    #[default]
    Empty,
    /// Filled by layer `n` (index into [`StrataLayout::layers`]).
    Fill(u8),
    /// Top edge: layer `n`, `eighths` (1..=7) filled from the bottom of the cell.
    Edge(u8, u8),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StrataLayout {
    pub area: Rect,
    /// Plot rectangle (without the annotation and legend rows).
    pub plot: Rect,
    /// Annotation row ("now", ETA, brush), if any.
    pub notes_y: Option<u16>,
    /// Legend row, if any.
    pub legend_y: Option<u16>,
    /// History columns (the first `hist_w` plot columns); then a "now" divider and the forecast.
    pub hist_w: u16,
    pub fore_w: u16,
    pub layers: Vec<Layer>,
    /// Stacked bounds per history column per layer, `(lo, hi)` in value units.
    pub bounds: Vec<Vec<(f64, f64)>>,
    /// Value range of the plot (bottom, top).
    pub vmin: f64,
    pub vmax: f64,
    /// Plot cells, row-major from the top row, `plot.width × plot.height`.
    pub cells: Vec<Cell>,
    /// Label placements `(x, y, text, layer)`.
    pub labels: Vec<(u16, u16, String, usize)>,
    /// Plot rows of the ceiling and margin lines.
    pub ceiling_y: Option<u16>,
    pub margin_y: Option<u16>,
    /// Forecast dots `(x, y)`, and the column where the forecast first reaches the ceiling.
    pub forecast: Vec<(u16, u16)>,
    pub crossing_x: Option<u16>,
    /// Brush columns (absolute x, inclusive).
    pub brush_x: Option<(u16, u16)>,
    /// Samples per series (for [`StrataLayout::sample_at`]).
    pub samples: usize,
}

impl StrataLayout {
    pub fn cell(&self, x: u16, y: u16) -> Cell {
        let p = self.plot;
        if x < p.x || y < p.y || x >= p.x + p.width || y >= p.y + p.height {
            return Cell::Empty;
        }
        self.cells[(y - p.y) as usize * p.width as usize + (x - p.x) as usize]
    }

    /// Layer under a screen cell.
    pub fn hit(&self, x: u16, y: u16) -> Option<usize> {
        match self.cell(x, y) {
            Cell::Fill(l) | Cell::Edge(l, _) => Some(l as usize),
            Cell::Empty => None,
        }
    }

    /// Sample index under history column `x` (absolute), for a hover readout or a brush.
    pub fn sample_at(&self, x: u16) -> Option<usize> {
        let (n, w) = (self.samples, self.hist_w as usize);
        if n == 0 || w == 0 || x < self.plot.x || x >= self.plot.x + self.hist_w {
            return None;
        }
        let c = (x - self.plot.x) as usize;
        Some(if n > w {
            c * n / w
        } else if w == 1 {
            n - 1
        } else {
            ((c * (n - 1)) as f64 / (w - 1) as f64).round() as usize
        })
    }

    /// History column (absolute x) of sample `i`.
    pub fn x_of_sample(&self, i: usize) -> Option<u16> {
        let (n, w) = (self.samples, self.hist_w as usize);
        if n == 0 || w == 0 {
            return None;
        }
        let i = i.min(n - 1);
        let c = if n > w {
            i * w / n
        } else if n == 1 {
            w - 1
        } else {
            ((i * (w - 1)) as f64 / (n - 1) as f64).round() as usize
        };
        Some(self.plot.x + c.min(w - 1) as u16)
    }
}

/// Change of one series over a brushed window.
#[derive(Debug, Clone, PartialEq)]
pub struct BrushDelta {
    pub series: usize,
    pub label: String,
    pub from: f64,
    pub to: f64,
    pub delta: f64,
}

/// Per-series change over samples `start..end` (first finite value at or after `start` to the last finite
/// value before `end`), largest absolute change first. Series without data in the window are left out.
pub fn brush_deltas(series: &[Series], start: usize, end: usize) -> Vec<BrushDelta> {
    let (a, b) = (start.min(end), start.max(end));
    let mut out: Vec<BrushDelta> = series
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let w = s.values.get(a..b.min(s.values.len()))?;
            let from = *w.iter().find(|v| v.is_finite())?;
            let to = *w.iter().rev().find(|v| v.is_finite())?;
            Some(BrushDelta {
                series: i,
                label: s.label.clone(),
                from,
                to,
                delta: to - from,
            })
        })
        .collect();
    out.sort_by(|x, y| {
        y.delta
            .abs()
            .partial_cmp(&x.delta.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

fn mean(v: &[f64]) -> f64 {
    let (s, n) = v
        .iter()
        .filter(|x| x.is_finite())
        .fold((0.0, 0usize), |(s, n), x| (s + clean(*x), n + 1));
    if n == 0 {
        0.0
    } else {
        s / n as f64
    }
}

/// `d3.stackOrderInsideOut`: by the index of each layer's peak, alternately onto the top and the bottom
/// so the earliest peaks sit in the middle. Returns the stack order (bottom first).
pub fn inside_out(cols: &[Vec<f64>]) -> Vec<usize> {
    let peak = |v: &Vec<f64>| {
        v.iter()
            .enumerate()
            .fold(
                (0usize, f64::NEG_INFINITY),
                |b, (i, x)| if *x > b.1 { (i, *x) } else { b },
            )
            .0
    };
    let mut order: Vec<usize> = (0..cols.len()).collect();
    order.sort_by_key(|i| peak(&cols[*i]));
    let (mut top, mut bottom) = (0.0, 0.0);
    let (mut tops, mut bottoms) = (Vec::new(), Vec::new());
    for j in order {
        let s: f64 = cols[j].iter().sum();
        if top < bottom {
            top += s;
            tops.push(j);
        } else {
            bottom += s;
            bottoms.push(j);
        }
    }
    bottoms.reverse();
    bottoms.extend(tops);
    bottoms
}

/// Baseline per column for already ordered layers `v[layer][col]`.
pub fn baseline(v: &[Vec<f64>], kind: Baseline) -> Vec<f64> {
    let m = v.first().map(|s| s.len()).unwrap_or(0);
    match kind {
        Baseline::Zero => vec![0.0; m],
        Baseline::Silhouette => (0..m)
            .map(|j| -v.iter().map(|s| s[j]).sum::<f64>() / 2.0)
            .collect(),
        Baseline::Wiggle => {
            // d3.stackOffsetWiggle, with the inner sum over lower layers kept as a running total
            let mut base = vec![0.0; m];
            let mut y = 0.0;
            for j in 1..m {
                let (mut s1, mut s2, mut below) = (0.0, 0.0, 0.0);
                for s in v {
                    let (now, prev) = (s[j], s[j - 1]);
                    let dv = now - prev;
                    let s3 = dv / 2.0 + below;
                    s1 += now;
                    s2 += s3 * now;
                    below += dv;
                }
                if s1 != 0.0 {
                    y -= s2 / s1;
                }
                base[j] = y;
            }
            base
        }
    }
}

const TEX_U: [&str; 4] = ["█", "░", "▓", "▒"];
const TEX_A: [&str; 4] = ["#", ":", "=", "%"];

fn texture(i: usize, ascii: bool) -> &'static str {
    if ascii {
        TEX_A[i % 4]
    } else {
        TEX_U[i % 4]
    }
}

/// Lays out `series` in `area`. The bottom row is a legend for layers too thin to label (from 5 rows);
/// when every layer is labelled on its band the row goes to the plot instead.
pub fn layout(series: &[Series], area: Rect, opts: &StrataOpts) -> StrataLayout {
    let l = layout_impl(series, area, opts, true);
    if l.legend_y.is_none() && area.height >= 5 && !l.layers.is_empty() {
        return layout_impl(series, area, opts, false);
    }
    l
}

fn layout_impl(series: &[Series], area: Rect, opts: &StrataOpts, allow_legend: bool) -> StrataLayout {
    let mut out = StrataLayout {
        area,
        ..Default::default()
    };
    let samples = series.iter().map(|s| s.values.len()).max().unwrap_or(0);
    if area.width < 4 || area.height < 2 || samples == 0 {
        return out;
    }
    out.samples = samples;
    let zero = opts.baseline == Baseline::Zero;
    let plot_w = area.width;
    // forecast columns (+1 for the "now" divider) only from 20 columns and when stacking from zero
    let fc = opts
        .forecast
        .as_ref()
        .filter(|f| zero && !f.totals.is_empty() && plot_w >= 20);
    // rows: annotations ("now", ETA, brush) on top from 4 rows when there is any, a legend at the bottom
    // from 5 rows (dropped when every layer is labelled on its band)
    let notes = area.height >= 4 && (fc.is_some() || opts.brush.is_some());
    let legend = allow_legend && area.height >= 5;
    let top = area.y + notes as u16;
    let rows = area.height - notes as u16 - legend as u16;
    let fore_w = fc
        .map(|f| {
            let frac = if f.width > 0.0 {
                f.width.clamp(0.1, 0.5)
            } else {
                0.25
            };
            ((plot_w as f64 * frac).round() as u16).max(3)
        })
        .unwrap_or(0);
    let hist_w = plot_w - fore_w - if fore_w > 0 { 1 } else { 0 };
    out.hist_w = hist_w;
    out.fore_w = fore_w;
    out.notes_y = notes.then_some(area.y);
    // layers: largest means keep their own layer, the rest merge into "other"
    let max_layers = opts.max_layers.max(1).min((rows as usize).max(2));
    let mut rank: Vec<usize> = (0..series.len()).collect();
    let means: Vec<f64> = series.iter().map(|s| mean(&s.values)).collect();
    rank.sort_by(|a, b| {
        means[*b]
            .partial_cmp(&means[*a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let own_n = if series.len() <= max_layers {
        series.len()
    } else {
        max_layers - 1
    };
    let mut own: Vec<usize> = rank[..own_n].to_vec();
    own.sort_unstable(); // caller's order for the stack
    let rest: Vec<usize> = rank[own_n..].to_vec();
    let w = hist_w as usize;
    let fill = |s: &Series| -> Vec<f64> {
        let mut v = s.values.clone();
        v.resize(samples, f64::NAN);
        resample(&v, w).into_iter().map(clean).collect()
    };
    let mut cols: Vec<Vec<f64>> = Vec::with_capacity(own.len() + 1);
    let mut layers: Vec<Layer> = Vec::with_capacity(own.len() + 1);
    let last_of = |s: &Series| {
        s.values
            .iter()
            .rev()
            .find(|v| v.is_finite())
            .copied()
            .map(clean)
            .unwrap_or(0.0)
    };
    for &i in &own {
        cols.push(fill(&series[i]));
        layers.push(Layer {
            label: series[i].label.clone(),
            members: vec![i],
            other: false,
            reclaimable: series[i].reclaimable,
            selected: series[i].selected,
            texture: 0,
            last: last_of(&series[i]),
        });
    }
    if !rest.is_empty() {
        let mut sum = vec![0.0; w];
        for &i in &rest {
            for (a, b) in sum.iter_mut().zip(fill(&series[i])) {
                *a += b;
            }
        }
        cols.push(sum);
        layers.push(Layer {
            label: if rest.len() == 1 {
                series[rest[0]].label.clone()
            } else {
                format!("{} other", rest.len())
            },
            other: rest.len() > 1,
            reclaimable: false,
            selected: false,
            texture: 0,
            last: rest.iter().map(|i| last_of(&series[*i])).sum(),
            members: rest,
        });
    }
    if !zero {
        let order = inside_out(&cols);
        cols = order.iter().map(|i| cols[*i].clone()).collect();
        layers = order.iter().map(|i| layers[*i].clone()).collect();
    }
    for (k, l) in layers.iter_mut().enumerate() {
        l.texture = k;
    }
    let base = baseline(&cols, opts.baseline);
    let mut bounds = vec![Vec::with_capacity(cols.len()); w];
    let (mut vmin, mut vmax) = (f64::INFINITY, f64::NEG_INFINITY);
    for (j, b) in bounds.iter_mut().enumerate() {
        let mut y = base.get(j).copied().unwrap_or(0.0);
        vmin = vmin.min(y);
        for c in &cols {
            let hi = y + c[j];
            b.push((y, hi));
            y = hi;
        }
        vmax = vmax.max(y);
    }
    let fpts: Vec<f64> = fc
        .map(|f| resample(&f.totals, fore_w as usize))
        .unwrap_or_default();
    if zero {
        vmin = 0.0;
        for v in opts.ceiling.iter().chain(fpts.iter()) {
            if v.is_finite() {
                vmax = vmax.max(*v);
            }
        }
    }
    if !vmax.is_finite() || !vmin.is_finite() || vmax <= vmin {
        vmin = if vmin.is_finite() { vmin } else { 0.0 };
        vmax = vmin + 1.0;
    }
    out.vmin = vmin;
    out.vmax = vmax;
    let rows_e = rows as f64 * 8.0;
    let e = |v: f64| (((v - vmin) / (vmax - vmin)).clamp(0.0, 1.0) * rows_e).round() as i32;
    let (pw, ph) = (plot_w as usize, rows as usize);
    let mut cells = vec![Cell::Empty; pw * ph];
    let mut lo = vec![0i32; layers.len()];
    let mut hi = vec![0i32; layers.len()];
    for (j, b) in bounds.iter().enumerate() {
        for (k, (l, h)) in b.iter().enumerate() {
            lo[k] = e(*l);
            hi[k] = e(*h);
        }
        let (bottom, topv) = (lo.first().copied().unwrap_or(0), hi.last().copied().unwrap_or(0));
        for r in 0..ph {
            let (c0, c1) = (r as i32 * 8, r as i32 * 8 + 8);
            let mut best: Option<(i32, usize)> = None;
            let mut cover = 0;
            for k in 0..layers.len() {
                let o = hi[k].min(c1) - lo[k].max(c0);
                if o > 0 {
                    cover += o;
                    if best.is_none_or(|(bo, _)| o >= bo) {
                        best = Some((o, k));
                    }
                }
            }
            let Some((_, maj)) = best else { continue };
            let idx = (ph - 1 - r) * pw + j;
            if topv > c0 && topv < c1 && bottom <= c0 {
                // the top edge of the stack: eighth resolution, in the style of the layer on top
                let k = (0..layers.len())
                    .rev()
                    .find(|k| hi[*k] > lo[*k] && hi[*k] > c0)
                    .unwrap_or(maj);
                cells[idx] = Cell::Edge(k as u8, (topv - c0) as u8);
            } else if cover >= 4 {
                cells[idx] = Cell::Fill(maj as u8);
            }
        }
    }
    // labels: on the longest horizontal run of a layer's own cells, newest side on ties
    let mut labels = Vec::new();
    let mut unlabelled = Vec::new();
    for (k, l) in layers.iter().enumerate() {
        let mut best: Option<(usize, usize, usize)> = None; // (len, row, end)
        for r in 0..ph {
            let mut run = 0;
            for j in 0..w {
                if cells[r * pw + j] == Cell::Fill(k as u8) {
                    run += 1;
                    if best.is_none_or(|(b, _, _)| run >= b) {
                        best = Some((run, r, j));
                    }
                } else {
                    run = 0;
                }
            }
        }
        let with_value = format!("{} {}", l.label, opts.unit.fmt(l.last));
        let text = match best {
            Some((len, _, _)) if width(&with_value) + 2 <= len => Some(with_value),
            Some((len, _, _)) if width(&l.label) + 2 <= len => Some(l.label.clone()),
            _ => None,
        };
        match (text, best) {
            (Some(t), Some((len, r, end))) => {
                let tw = width(&t) + 2;
                let start = end + 1 - len + (len - tw) / 2;
                labels.push((area.x + start as u16, top + r as u16, format!(" {t} "), k));
            }
            _ => unlabelled.push(k),
        }
    }
    out.legend_y = (legend && !unlabelled.is_empty()).then_some(area.y + area.height - 1);
    out.plot = Rect::new(area.x, top, plot_w, rows);
    if zero {
        let row_of = |v: f64| -> u16 {
            let ev = e(v);
            let r = ((ev - 1).max(0) / 8).min(rows as i32 - 1);
            top + (rows as i32 - 1 - r) as u16
        };
        if let Some(c) = opts.ceiling.filter(|c| c.is_finite() && *c > 0.0) {
            out.ceiling_y = Some(row_of(c));
            if let Some(m) = opts.margin.filter(|m| m.is_finite() && *m > 0.0 && *m < c) {
                let my = row_of(c - m);
                if Some(my) != out.ceiling_y {
                    out.margin_y = Some(my);
                }
            }
        }
        if fore_w > 0 {
            let fx0 = area.x + hist_w + 1;
            for (i, v) in fpts.iter().enumerate() {
                if !v.is_finite() {
                    continue;
                }
                out.forecast.push((fx0 + i as u16, row_of(clean(*v))));
                if out.crossing_x.is_none() && opts.ceiling.is_some_and(|c| *v >= c) {
                    out.crossing_x = Some(fx0 + i as u16);
                }
            }
        }
    }
    if let (Some((s, en)), true) = (opts.brush, notes) {
        let (a, b) = (s.min(en), s.max(en).saturating_sub(1).max(s.min(en)));
        if a < samples {
            if let (Some(x0), Some(x1)) = (out.x_of_sample(a), out.x_of_sample(b)) {
                out.brush_x = Some((x0, x1.max(x0)));
            }
        }
    }
    out.layers = layers;
    out.bounds = bounds;
    out.cells = cells;
    out.labels = labels;
    out
}

/// Draws a layout made from the same `series` and `opts`.
pub fn render(layout: &StrataLayout, opts: &StrataOpts, buf: &mut Buffer, v: &Viz) {
    let area = layout.area;
    let p = layout.plot;
    if p.width == 0 || p.height == 0 || layout.layers.is_empty() {
        note(buf, area, v, "no history yet");
        return;
    }
    let a = v.ascii();
    let layer_style = |k: usize| {
        let l = &layout.layers[k];
        if l.reclaimable {
            v.t("ui.accent")
        } else if l.texture.is_multiple_of(2) {
            v.t("chart.bar.fill")
        } else {
            v.t("ui.muted")
        }
    };
    // guide lines first, so the stack and the labels draw over them
    let empty_at = |x: u16, y: u16| layout.cell(x, y) == Cell::Empty;
    if let Some(my) = layout.margin_y {
        for x in p.x..p.x + p.width {
            // ASCII alternates "- " so the margin never reads as the ceiling's "---"
            if empty_at(x, my) && (!a || (x - p.x).is_multiple_of(2)) {
                set(
                    buf,
                    area,
                    x as i32,
                    my as i32,
                    if a { "-" } else { "┄" },
                    v.t("state.warn"),
                );
            }
        }
    }
    if let Some(cy) = layout.ceiling_y {
        for x in p.x..p.x + p.width {
            if empty_at(x, cy) {
                set(
                    buf,
                    area,
                    x as i32,
                    cy as i32,
                    if a { "-" } else { "─" },
                    v.t("state.crit"),
                );
            }
        }
    }
    if layout.fore_w > 0 {
        let dx = p.x + layout.hist_w;
        for y in p.y..p.y + p.height {
            set(
                buf,
                area,
                dx as i32,
                y as i32,
                if a { ":" } else { "┆" },
                v.t("ui.faint"),
            );
        }
    }
    for y in 0..p.height {
        for x in 0..p.width {
            let (ax, ay) = (p.x + x, p.y + y);
            match layout.cells[y as usize * p.width as usize + x as usize] {
                Cell::Empty => {}
                Cell::Fill(k) => {
                    let k = k as usize;
                    set(
                        buf,
                        area,
                        ax as i32,
                        ay as i32,
                        texture(layout.layers[k].texture, a),
                        layer_style(k),
                    );
                }
                // ASCII has no eighth blocks (its spark ramp would read as layer textures): half a cell
                // or more takes the layer's texture, less stays blank
                Cell::Edge(k, n) if a => {
                    if n >= 4 {
                        let k = k as usize;
                        set(
                            buf,
                            area,
                            ax as i32,
                            ay as i32,
                            texture(layout.layers[k].texture, a),
                            layer_style(k),
                        );
                    }
                }
                Cell::Edge(k, n) => set(
                    buf,
                    area,
                    ax as i32,
                    ay as i32,
                    v.eighth(n as usize),
                    layer_style(k as usize),
                ),
            }
        }
    }
    for (x, y) in &layout.forecast {
        set(
            buf,
            area,
            *x as i32,
            *y as i32,
            if a { "." } else { "·" },
            v.t("ui.text"),
        );
    }
    for (x, y, t, k) in &layout.labels {
        let l = &layout.layers[*k];
        // a marked label is one glyph wider: it starts one cell earlier
        let (t, x) = if l.selected {
            (format!("{}{t}", v.g.select), x.saturating_sub(1).max(p.x))
        } else if l.reclaimable {
            (format!("{}{t}", v.reclaim_mark()), x.saturating_sub(1).max(p.x))
        } else {
            (t.clone(), *x)
        };
        let st = if l.selected {
            v.t("ui.selection")
        } else if l.reclaimable {
            v.t("ui.accent")
        } else {
            v.t("ui.text")
        };
        put(buf, area, x as i32, *y as i32, &t, st);
    }
    // line labels at the left end when the cells there are empty (the forecast side keeps its dots),
    // else at the right end
    let right = (p.x + p.width) as i32;
    let line_label = |buf: &mut Buffer, y: u16, text: String, st| {
        let w = width(&text) as u16 + 1;
        if w + 2 > p.width {
            return;
        }
        if (p.x..p.x + w + 1).all(|x| empty_at(x, y)) {
            put(buf, area, p.x as i32, y as i32, &format!("{text} "), st);
        } else {
            put(buf, area, right - w as i32, y as i32, &format!(" {text}"), st);
        }
    };
    if let (Some(cy), Some(c)) = (layout.ceiling_y, opts.ceiling) {
        line_label(
            buf,
            cy,
            format!("ceiling {}", opts.unit.fmt(c)),
            v.t("state.crit"),
        );
    }
    if let (Some(my), Some(m)) = (layout.margin_y, opts.margin) {
        line_label(buf, my, format!("margin {}", opts.unit.fmt(m)), v.t("state.warn"));
    }
    if let Some(ny) = layout.notes_y {
        let ny = ny as i32;
        if let Some((b0, b1)) = layout.brush_x {
            let (l, m, r) = if a { ("|", "-", "|") } else { ("├", "─", "┤") };
            for x in b0..=b1 {
                set(buf, area, x as i32, ny, m, v.t("ui.accent"));
            }
            set(buf, area, b0 as i32, ny, l, v.t("ui.accent"));
            set(buf, area, b1 as i32, ny, r, v.t("ui.accent"));
        }
        if layout.fore_w > 0 {
            let dx = (p.x + layout.hist_w) as i32;
            put(buf, area, dx - 1, ny, "now", v.t("text.label"));
            if let Some(eta) = opts.forecast.as_ref().and_then(|f| f.eta.as_ref()) {
                let mark = if a { "v" } else { "▾" };
                let text = format!("{mark} {eta}");
                let tw = width(&text) as i32;
                let x = layout
                    .crossing_x
                    .map(|c| c as i32)
                    .unwrap_or(right - tw)
                    .min(right - tw)
                    .max(dx + 3);
                put(buf, area, x, ny, &text, v.t("state.crit"));
            }
        }
    }
    if let Some(ly) = layout.legend_y {
        let mut x = area.x as i32;
        let labelled: Vec<usize> = layout.labels.iter().map(|l| l.3).collect();
        for (k, l) in layout.layers.iter().enumerate().rev() {
            if labelled.contains(&k) {
                continue;
            }
            let entry = format!("{} {} ", l.label, opts.unit.fmt(l.last));
            if x + 2 + width(&entry) as i32 > right {
                break;
            }
            x = put(buf, area, x, ly as i32, texture(l.texture, a), layer_style(k));
            x = put(buf, area, x + 1, ly as i32, &entry, v.t("ui.muted")) + 1;
        }
    }
}

/// Layout + draw.
pub fn draw(series: &[Series], area: Rect, opts: &StrataOpts, buf: &mut Buffer, v: &Viz) -> StrataLayout {
    let l = layout(series, area, opts);
    render(&l, opts, buf, v);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(label: &str, values: Vec<f64>) -> Series {
        Series {
            label: label.into(),
            values,
            ..Default::default()
        }
    }

    #[test]
    fn zero_stack_sums_to_total() {
        let series = vec![
            s("a", (0..50).map(|i| i as f64).collect()),
            s("b", vec![10.0; 50]),
            s("c", (0..50).map(|i| (50 - i) as f64).collect()),
        ];
        let l = layout(&series, Rect::new(0, 0, 50, 12), &StrataOpts::default());
        assert_eq!(l.hist_w, 50);
        for (j, b) in l.bounds.iter().enumerate() {
            assert_eq!(b[0].0, 0.0, "anchored at zero");
            for k in 1..b.len() {
                assert_eq!(b[k].0, b[k - 1].1, "layers touch");
            }
            let total: f64 = series.iter().map(|s| s.values[j]).sum();
            assert!((b[2].1 - total).abs() < 1e-9);
        }
        // every column is filled from the bottom row up to an edge or the top
        let p = l.plot;
        for x in 0..p.width {
            let bottom = l.cell(x, p.y + p.height - 1);
            assert!(
                matches!(bottom, Cell::Fill(_) | Cell::Edge(..)),
                "{x}: {bottom:?}"
            );
        }
    }

    #[test]
    fn stream_baselines() {
        let series: Vec<Series> = (0..5)
            .map(|k| {
                s(
                    &format!("s{k}"),
                    (0..40).map(|i| ((i + k * 7) % 13) as f64 + 1.0).collect(),
                )
            })
            .collect();
        let o = StrataOpts {
            baseline: Baseline::Silhouette,
            ..Default::default()
        };
        let l = layout(&series, Rect::new(0, 0, 40, 14), &o);
        for b in &l.bounds {
            let (bot, top) = (b[0].0, b[b.len() - 1].1);
            assert!((bot + top).abs() < 1e-9, "silhouette is symmetric: {bot} {top}");
        }
        // inside-out puts the earliest peak in the middle and keeps every layer
        let mut order = inside_out(&[vec![0.0, 0.0, 9.0], vec![9.0, 0.0, 0.0], vec![0.0, 9.0, 0.0]]);
        assert_eq!(order[1], 1, "{order:?}");
        order.sort_unstable();
        assert_eq!(order, vec![0, 1, 2]);
        // wiggle: starts at zero, stacking still sums to the total, and moves less than zero-baseline
        let w = StrataOpts {
            baseline: Baseline::Wiggle,
            ..Default::default()
        };
        let l = layout(&series, Rect::new(0, 0, 40, 14), &w);
        assert_eq!(l.bounds[0][0].0, 0.0);
        let wig = |b: &Vec<Vec<(f64, f64)>>| {
            b.windows(2)
                .map(|p| {
                    p[0].iter()
                        .zip(&p[1])
                        .map(|(a, c)| (c.1 + c.0 - a.1 - a.0).abs() / 2.0)
                        .sum::<f64>()
                })
                .sum::<f64>()
        };
        let z = layout(&series, Rect::new(0, 0, 40, 14), &StrataOpts::default());
        assert!(
            wig(&l.bounds) <= wig(&z.bounds) + 1e-9,
            "{} vs {}",
            wig(&l.bounds),
            wig(&z.bounds)
        );
        // a mirrored pair under wiggle: the baseline drifts so that both layers' midlines stay flat
        let pair = [vec![1.0, 2.0, 3.0], vec![3.0, 2.0, 1.0]];
        let base = baseline(&pair, Baseline::Wiggle);
        assert_eq!(base, vec![0.0, -0.5, -1.0]);
        for j in 0..3 {
            assert!((base[j] + pair[0][j] / 2.0 - 0.5).abs() < 1e-9);
            assert!((base[j] + pair[0][j] + pair[1][j] / 2.0 - 2.5).abs() < 1e-9);
        }
    }

    #[test]
    fn merging_forecast_and_ceiling() {
        let mut series: Vec<Series> = (0..300)
            .map(|k| {
                s(
                    &format!("p{k}"),
                    (0..600)
                        .map(|i| (k as f64 + 1.0) * (1.0 + i as f64 / 600.0))
                        .collect(),
                )
            })
            .collect();
        series[3].values[10] = f64::NAN;
        series[4].values = vec![1e15; 600]; // one huge outlier
        let o = StrataOpts {
            ceiling: Some(3e15),
            margin: Some(5e14),
            forecast: Some(Forecast {
                totals: vec![1.2e15, 2e15, 3.1e15],
                eta: Some("~6 min".into()),
                width: 0.25,
            }),
            ..Default::default()
        };
        let l = layout(&series, Rect::new(0, 0, 80, 16), &o);
        assert_eq!(l.layers.len(), 6);
        let other = l.layers.iter().find(|l| l.other).expect("other");
        assert_eq!(other.members.len(), 295);
        assert_eq!(l.layers.iter().map(|l| l.members.len()).sum::<usize>(), 300);
        assert_eq!(l.fore_w, 20);
        assert_eq!(l.hist_w, 59);
        assert!(l.ceiling_y.is_some() && l.margin_y.is_some());
        assert!(l.crossing_x.is_some());
        assert_eq!(l.forecast.len(), 20);
        assert!(
            l.labels.iter().any(|t| t.2.contains("p4")),
            "the outlier is labelled"
        );
        // brush deltas: sorted by size, NaN skipped
        let d = brush_deltas(&series, 0, 600);
        assert_eq!(d.len(), 300);
        assert!(d.windows(2).all(|p| p[0].delta.abs() >= p[1].delta.abs()));
        assert_eq!(d[d.len() - 1].delta, 0.0, "the flat outlier changed least");
        assert!(brush_deltas(&series, 700, 900).is_empty());
        // sample ↔ column mapping round-trips at the ends
        assert_eq!(l.sample_at(l.plot.x), Some(0));
        assert_eq!(l.x_of_sample(599), Some(l.plot.x + l.hist_w - 1));
        assert_eq!(l.sample_at(l.plot.x + l.hist_w), None);
    }

    #[test]
    fn degenerate() {
        let o = StrataOpts::default();
        assert!(layout(&[], Rect::new(0, 0, 80, 10), &o).layers.is_empty());
        assert!(layout(&[s("a", vec![])], Rect::new(0, 0, 80, 10), &o)
            .layers
            .is_empty());
        assert!(layout(&[s("a", vec![1.0])], Rect::new(0, 0, 0, 0), &o)
            .layers
            .is_empty());
        let l = layout(&[s("a", vec![f64::NAN, f64::NAN])], Rect::new(0, 0, 10, 3), &o);
        assert!(l.cells.iter().all(|c| *c == Cell::Empty));
        let l = layout(&[s("a", vec![0.0, 0.0])], Rect::new(0, 0, 10, 3), &o);
        assert!(l.vmax > l.vmin);
        let one = layout(&[s("a", vec![5.0])], Rect::new(0, 0, 10, 3), &o);
        assert_eq!(one.hit(0, one.plot.y + one.plot.height - 1), Some(0));
    }
}
