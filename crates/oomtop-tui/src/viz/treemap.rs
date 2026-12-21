//! Squarified treemap (Bruls, Huizing, van Wijk — the algorithm behind `d3.treemapSquarify`) on a character
//! grid. Area = value; hatching density = staleness; the accent and a `↺` mark = reclaimable; neighbours
//! share their box-drawing borders. Items too small for a labelled tile are merged into an "N more" tile.
//!
//! [`layout`] is pure and returns a [`TreemapLayout`] with hit-testing ([`TreemapLayout::hit`]) and
//! neighbour navigation ([`TreemapLayout::neighbor`]); [`layout_zoom`] lays out one group's children on the
//! whole area; [`render`] draws a layout.
//!
//! Cells are about twice as tall as wide, so "square" is computed with [`TreemapOpts::cell_aspect`].

use super::braille::Braille;
use super::{clean, note, put, set, width, Unit, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::collections::HashMap;

/// One leaf of the treemap.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreemapItem {
    pub label: String,
    /// Size (bytes, usually). NaN, negative and zero values get no tile.
    pub value: f64,
    /// Text printed for the value; `None` formats `value` with [`TreemapOpts::unit`].
    pub text: Option<String>,
    /// Staleness 0..=1 (0 = active, 1 = idle for long): the tile's hatching density.
    pub stale: f64,
    pub reclaimable: bool,
    pub selected: bool,
    /// Parent for one nesting level; items with the same group are laid out inside one rectangle.
    pub group: Option<String>,
    /// What the item is made of (a group's processes: name, size), largest first: drawn as nested boxes
    /// in Braille under the tile's text when there are at least two and the tile has room.
    pub parts: Vec<(String, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreemapOpts {
    pub unit: Unit,
    /// Smallest tile interior, in cells; smaller items are merged into "N more".
    pub min_w: u16,
    pub min_h: u16,
    /// Height of a cell divided by its width (2.0 for common terminal fonts).
    pub cell_aspect: f64,
    /// Rounded corners (`╭╮╰╯`) instead of square ones.
    pub rounded: bool,
    /// Upper bound of tiles per level.
    pub max_tiles: usize,
}

impl Default for TreemapOpts {
    fn default() -> Self {
        TreemapOpts {
            unit: Unit::Bytes,
            min_w: 6,
            min_h: 1,
            cell_aspect: 2.0,
            rounded: true,
            max_tiles: 64,
        }
    }
}

/// One rectangle of the layout.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    /// Cells including the border; the border row/column is shared with the neighbours.
    pub rect: Rect,
    /// Indexes into the input slice: one for an item tile, all merged items for an "N more" tile.
    pub items: Vec<usize>,
    /// An "N more" bucket.
    pub more: bool,
    /// Sum of the items' values.
    pub value: f64,
    /// Index into [`TreemapLayout::groups`] when the tile sits inside a group rectangle.
    pub group: Option<usize>,
}

impl Tile {
    /// The cells inside the border.
    pub fn inner(&self) -> Rect {
        Rect {
            x: self.rect.x + 1,
            y: self.rect.y + 1,
            width: self.rect.width.saturating_sub(2),
            height: self.rect.height.saturating_sub(2),
        }
    }
}

/// A group rectangle (its children's tiles lie inside it).
#[derive(Debug, Clone, PartialEq)]
pub struct GroupTile {
    pub name: String,
    pub rect: Rect,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreemapLayout {
    pub area: Rect,
    pub tiles: Vec<Tile>,
    pub groups: Vec<GroupTile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Squarified layout of `values` (largest first works best) in a `w` × `h` rectangle, as
/// `[x0, y0, x1, y1]` per value. Areas are proportional to the values and fill the rectangle exactly.
/// Values must be positive; the caller filters.
pub fn squarify(values: &[f64], w: f64, h: f64) -> Vec<[f64; 4]> {
    squarify_impl(values, [0.0, 0.0, w, h], 1.0, false)
}

/// The algorithm, optionally snapped to integer coordinates as rows are placed (so every later row is laid
/// out in what is really left). `aspect` scales heights when judging squareness.
fn squarify_impl(vals: &[f64], rect: [f64; 4], aspect: f64, snap: bool) -> Vec<[f64; 4]> {
    let n = vals.len();
    let [mut x0, mut y0, x1, y1] = rect;
    let mut out = Vec::with_capacity(n);
    let mut rest: f64 = vals.iter().sum();
    let mut i = 0;
    while i < n {
        let w = (x1 - x0).max(0.0);
        let h = (y1 - y0).max(0.0);
        let (vw, vh) = (w, h * aspect);
        if rest <= 0.0 || w <= 0.0 || h <= 0.0 {
            for _ in i..n {
                out.push([x0, y0, x0, y0]);
            }
            break;
        }
        // visual area per unit of value in what is left
        let k = vw * vh / rest;
        // a column on the left when the rest is wide, a row on top when it is tall
        let vertical = vw >= vh;
        let side = if vertical { vh } else { vw };
        let s2 = side * side;
        let (mut j, mut sum, mut worst) = (i, 0.0f64, f64::INFINITY);
        let (mut mx, mut mn) = (0.0f64, f64::INFINITY);
        while j < n {
            let a = vals[j] * k;
            let (nsum, nmx, nmn) = (sum + a, mx.max(a), mn.min(a));
            let nworst = if nmn > 0.0 && nsum > 0.0 {
                (s2 * nmx / (nsum * nsum)).max(nsum * nsum / (s2 * nmn))
            } else {
                f64::INFINITY
            };
            if j > i && nworst > worst {
                break;
            }
            sum = nsum;
            mx = nmx;
            mn = nmn;
            worst = nworst;
            j += 1;
        }
        let avail = if vertical { w } else { h };
        let mut thick = if vertical { sum / side } else { sum / side / aspect };
        if j == n {
            thick = avail;
        } else if snap {
            thick = thick.round().max(1.0).min(avail);
        }
        let (a0, a1) = if vertical { (y0, y1) } else { (x0, x1) };
        let (mut acc, mut p) = (0.0, a0);
        for (t, v) in vals.iter().enumerate().take(j).skip(i) {
            acc += v * k;
            let mut q = a0 + (a1 - a0) * if sum > 0.0 { acc / sum } else { 1.0 };
            if snap {
                q = q.round();
            }
            if t == j - 1 {
                q = a1;
            }
            out.push(if vertical {
                [x0, p, x0 + thick, q]
            } else {
                [p, y0, q, y0 + thick]
            });
            p = q;
        }
        rest -= vals[i..j].iter().sum::<f64>();
        if vertical {
            x0 += thick;
        } else {
            y0 += thick;
        }
        i = j;
    }
    out
}

/// Border-line coordinates of a tile: `[x0, y0, x1, y1]`, inclusive; neighbours share a line.
type Lines = [i32; 4];

fn to_rect(l: Lines) -> Rect {
    Rect {
        x: l[0].max(0) as u16,
        y: l[1].max(0) as u16,
        width: (l[2] - l[0] + 1).max(0) as u16,
        height: (l[3] - l[1] + 1).max(0) as u16,
    }
}

/// Lays out the largest `k` of `vals` (sorted, largest first) plus one bucket for the rest, with the
/// largest `k` for which every tile keeps the minimum interior. Returns `k` and `k` rectangles followed by
/// the bucket's (when `k < vals.len()`). `None` when not even one tile fits.
fn fit_level(vals: &[f64], rect: Lines, opts: &TreemapOpts) -> Option<(usize, Vec<Lines>)> {
    let n = vals.len();
    let (min_w, min_h) = (opts.min_w as i32 + 1, opts.min_h as i32 + 1);
    let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
    if n == 0 || w < min_w || h < min_h {
        return None;
    }
    let cap = ((w / min_w) as usize * (h / min_h) as usize)
        .min(opts.max_tiles.max(1))
        .min(n);
    let frect = [rect[0] as f64, rect[1] as f64, rect[2] as f64, rect[3] as f64];
    let grid = (w as f64) * (h as f64);
    // Floors for the bucket's share of the area, tried in order: none, about two minimum tiles, then a
    // full strip along either side. Without them a tail of tiny items beside one huge outlier gets no
    // room and the outlier ends up swallowed by "N more".
    let shares = [
        0.0,
        2.0 * (min_w * min_h) as f64 / grid,
        (min_w as f64 * h as f64).min(min_h as f64 * w as f64) * 1.2 / grid,
        (min_w as f64 * h as f64).max(min_h as f64 * w as f64) * 1.2 / grid,
    ];
    let mut scratch: Vec<f64> = Vec::with_capacity(cap + 1);
    let mut try_share = |k: usize, share: f64| -> Option<Vec<Lines>> {
        let shown: f64 = vals[..k].iter().sum();
        let share = share.min(0.5);
        let floor = if k > 0 && k < n {
            shown * share / (1.0 - share)
        } else {
            0.0
        };
        let bucket: f64 = vals[k..].iter().sum::<f64>().max(floor);
        scratch.clear();
        scratch.extend_from_slice(&vals[..k]);
        // the bucket takes its place by size so the squarified order (largest first) holds
        let pos = if k < n {
            let pos = scratch.iter().position(|v| *v < bucket).unwrap_or(k);
            scratch.insert(pos, bucket);
            Some(pos)
        } else {
            None
        };
        let boxes = squarify_impl(&scratch, frect, opts.cell_aspect.max(0.1), true);
        let mut out: Vec<Lines> = Vec::with_capacity(boxes.len());
        let mut bucket_box = None;
        for (i, b) in boxes.iter().enumerate() {
            let l = [b[0] as i32, b[1] as i32, b[2] as i32, b[3] as i32];
            if l[2] - l[0] < min_w || l[3] - l[1] < min_h {
                return None;
            }
            if Some(i) == pos {
                bucket_box = Some(l);
            } else {
                out.push(l);
            }
        }
        out.extend(bucket_box);
        Some(out)
    };
    let mut attempt = |k: usize| -> Option<Vec<Lines>> {
        let tries = if k > 0 && k < n { &shares[..] } else { &shares[..1] };
        tries.iter().find_map(|s| try_share(k, *s))
    };
    // k = cap may leave no bucket; k = 0 is one bucket over the whole rectangle
    let mut best = (0, attempt(0)?);
    let (mut lo, mut hi) = (0usize, cap);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        match attempt(mid) {
            Some(r) => {
                best = (mid, r);
                lo = mid;
            }
            None => hi = mid - 1,
        }
    }
    Some(best)
}

struct Entry<'a> {
    name: Option<&'a str>,
    value: f64,
    /// Item indexes, largest first.
    items: Vec<usize>,
}

fn layout_of(
    items: &[TreemapItem],
    which: &[usize],
    grouped: bool,
    area: Rect,
    opts: &TreemapOpts,
) -> TreemapLayout {
    let mut out = TreemapLayout {
        area,
        ..Default::default()
    };
    if area.width < 2 || area.height < 2 {
        return out;
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for &i in which {
        let v = clean(items[i].value);
        if v <= 0.0 {
            continue;
        }
        match items[i].group.as_deref().filter(|_| grouped) {
            Some(g) => {
                let e = *by_name.entry(g).or_insert_with(|| {
                    entries.push(Entry {
                        name: Some(g),
                        value: 0.0,
                        items: Vec::new(),
                    });
                    entries.len() - 1
                });
                entries[e].value += v;
                entries[e].items.push(i);
            }
            None => entries.push(Entry {
                name: None,
                value: v,
                items: vec![i],
            }),
        }
    }
    let by_value = |a: &f64, b: &f64| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal);
    entries.sort_by(|a, b| by_value(&a.value, &b.value));
    for e in &mut entries {
        e.items
            .sort_by(|a, b| by_value(&clean(items[*a].value), &clean(items[*b].value)));
    }
    let rect: Lines = [
        area.x as i32,
        area.y as i32,
        area.x as i32 + area.width as i32 - 1,
        area.y as i32 + area.height as i32 - 1,
    ];
    let vals: Vec<f64> = entries.iter().map(|e| e.value).collect();
    let Some((k, boxes)) = fit_level(&vals, rect, opts) else {
        return out;
    };
    let sum_of = |idx: &[usize]| idx.iter().map(|i| clean(items[*i].value)).sum::<f64>();
    let bucket_tile = |idx: Vec<usize>, l: Lines, group: Option<usize>| Tile {
        rect: to_rect(l),
        value: sum_of(&idx),
        // a bucket of one is that item
        more: idx.len() != 1,
        items: idx,
        group,
    };
    for (e, l) in entries.iter().take(k).zip(&boxes) {
        if e.name.is_none() || e.items.len() == 1 {
            out.tiles.push(Tile {
                rect: to_rect(*l),
                items: e.items.clone(),
                more: false,
                value: e.value,
                group: None,
            });
            continue;
        }
        let g = out.groups.len();
        out.groups.push(GroupTile {
            name: e.name.unwrap_or_default().to_string(),
            rect: to_rect(*l),
            value: e.value,
        });
        let cvals: Vec<f64> = e.items.iter().map(|i| clean(items[*i].value)).collect();
        // the group's rectangle passed the minimum, so at least one bucket fits
        let Some((ck, cboxes)) = fit_level(&cvals, *l, opts) else {
            continue;
        };
        for (i, cl) in e.items.iter().take(ck).zip(&cboxes) {
            out.tiles.push(Tile {
                rect: to_rect(*cl),
                items: vec![*i],
                more: false,
                value: clean(items[*i].value),
                group: Some(g),
            });
        }
        if ck < e.items.len() {
            out.tiles
                .push(bucket_tile(e.items[ck..].to_vec(), cboxes[ck], Some(g)));
        }
    }
    if k < entries.len() {
        let rest: Vec<usize> = entries[k..]
            .iter()
            .flat_map(|e| e.items.iter().copied())
            .collect();
        out.tiles.push(bucket_tile(rest, boxes[k], None));
    }
    out
}

/// Lays out `items` in `area`: groups first (one rectangle per group, its children inside), ungrouped
/// items as their own rectangles.
pub fn layout(items: &[TreemapItem], area: Rect, opts: &TreemapOpts) -> TreemapLayout {
    let all: Vec<usize> = (0..items.len()).collect();
    layout_of(items, &all, true, area, opts)
}

/// Zoom: the children of `group` alone, on the whole `area`. Tile item indexes still refer to `items`.
pub fn layout_zoom(items: &[TreemapItem], group: &str, area: Rect, opts: &TreemapOpts) -> TreemapLayout {
    let which: Vec<usize> = (0..items.len())
        .filter(|i| items[*i].group.as_deref() == Some(group))
        .collect();
    layout_of(items, &which, false, area, opts)
}

impl TreemapLayout {
    /// Tile under a cell: the tile whose interior holds it, else (on a shared border) the first tile
    /// touching it.
    pub fn hit(&self, x: u16, y: u16) -> Option<usize> {
        let inside = |r: Rect| x >= r.x && y >= r.y && x - r.x < r.width && y - r.y < r.height;
        self.tiles
            .iter()
            .position(|t| inside(t.inner()))
            .or_else(|| self.tiles.iter().position(|t| inside(t.rect)))
    }

    /// The tile holding input item `item` (alone or merged into "N more").
    pub fn tile_of(&self, item: usize) -> Option<usize> {
        self.tiles.iter().position(|t| t.items.contains(&item))
    }

    /// The tile of the first item flagged `selected`.
    pub fn selected(&self, items: &[TreemapItem]) -> Option<usize> {
        self.tiles.iter().position(|t| {
            !t.more
                && t.items
                    .iter()
                    .any(|i| items.get(*i).is_some_and(|it| it.selected))
        })
    }

    /// The tile to move to from tile `from`: among the tiles sharing its border on that side, the one
    /// facing the middle of `from` (else the one sharing the longest stretch). `None` at the edge.
    pub fn neighbor(&self, from: usize, dir: Dir) -> Option<usize> {
        let t = self.tiles.get(from)?.rect;
        let lines = |r: Rect| {
            (
                r.x as i32,
                r.y as i32,
                r.x as i32 + r.width as i32 - 1,
                r.y as i32 + r.height as i32 - 1,
            )
        };
        let (x0, y0, x1, y1) = lines(t);
        let mut best: Option<(i32, usize)> = None;
        for (i, c) in self.tiles.iter().enumerate() {
            if i == from {
                continue;
            }
            let (cx0, cy0, cx1, cy1) = lines(c.rect);
            let (touches, a0, a1, b0, b1) = match dir {
                Dir::Right => (cx0 == x1, y0, y1, cy0, cy1),
                Dir::Left => (cx1 == x0, y0, y1, cy0, cy1),
                Dir::Down => (cy0 == y1, x0, x1, cx0, cx1),
                Dir::Up => (cy1 == y0, x0, x1, cx0, cx1),
            };
            let overlap = a1.min(b1) - a0.max(b0);
            if !touches || overlap <= 0 {
                continue;
            }
            let mid = (a0 + a1) / 2;
            let score = overlap + if b0 <= mid && mid <= b1 { 100_000 } else { 0 };
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| i)
    }
}

const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;
const GROUP: u8 = 16;
const SELECTED: u8 = 32;

fn junction(bits: u8, ascii: bool, rounded: bool) -> &'static str {
    const BOX: [&str; 16] = [
        " ", "╵", "╷", "│", "╴", "┘", "┐", "┤", "╶", "└", "┌", "├", "─", "┴", "┬", "┼",
    ];
    let b = bits & 15;
    if ascii {
        return match b {
            0 => " ",
            1..=3 => "|",
            4 | 8 | 12 => "-",
            _ => "+",
        };
    }
    if rounded {
        match b {
            5 => return "╯",
            6 => return "╮",
            9 => return "╰",
            10 => return "╭",
            _ => {}
        }
    }
    BOX[b as usize]
}

/// Hatching level 0..=3 for a staleness 0..=1.
pub fn hatch_level(stale: f64) -> usize {
    let s = if stale.is_finite() {
        stale.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if s < 0.15 {
        0
    } else if s < 0.5 {
        1
    } else if s < 0.85 {
        2
    } else {
        3
    }
}

/// Draws `layout` (made from the same `items`).
pub fn render(items: &[TreemapItem], layout: &TreemapLayout, opts: &TreemapOpts, buf: &mut Buffer, v: &Viz) {
    let area = layout.area;
    if layout.tiles.is_empty() {
        note(buf, area, v, "nothing to show");
        return;
    }
    let (aw, ah) = (area.width as usize, area.height as usize);
    let mut bits = vec![0u8; aw * ah];
    let mut edge = |r: Rect, flag: u8| {
        if r.width < 2 || r.height < 2 || r.x < area.x || r.y < area.y {
            return;
        }
        let (x0, y0) = ((r.x - area.x) as usize, (r.y - area.y) as usize);
        let (x1, y1) = (x0 + r.width as usize - 1, y0 + r.height as usize - 1);
        if x1 >= aw || y1 >= ah {
            return;
        }
        for x in x0..=x1 {
            for y in [y0, y1] {
                let b = &mut bits[y * aw + x];
                *b |= flag | if x > x0 { LEFT } else { 0 } | if x < x1 { RIGHT } else { 0 };
            }
        }
        for y in y0..=y1 {
            for x in [x0, x1] {
                let b = &mut bits[y * aw + x];
                *b |= flag | if y > y0 { UP } else { 0 } | if y < y1 { DOWN } else { 0 };
            }
        }
    };
    for g in &layout.groups {
        edge(g.rect, GROUP);
    }
    let is_selected = |t: &Tile| {
        !t.more
            && t.items
                .iter()
                .any(|i| items.get(*i).is_some_and(|it| it.selected))
    };
    for t in &layout.tiles {
        edge(t.rect, if is_selected(t) { SELECTED } else { 0 });
    }
    let (border, group_border, sel_border) = (v.t("ui.border"), v.t("ui.border.focus"), v.t("ui.accent"));
    for y in 0..ah {
        for x in 0..aw {
            let b = bits[y * aw + x];
            if b & 15 == 0 {
                continue;
            }
            let style = if b & SELECTED != 0 {
                sel_border
            } else if b & GROUP != 0 {
                group_border
            } else {
                border
            };
            set(
                buf,
                area,
                area.x as i32 + x as i32,
                area.y as i32 + y as i32,
                junction(b, v.ascii(), opts.rounded),
                style,
            );
        }
    }
    let hatch = v.t("state.stale");
    for t in &layout.tiles {
        let inner = t.inner();
        if inner.width == 0 || inner.height == 0 {
            continue;
        }
        let item = if t.more {
            None
        } else {
            t.items.first().and_then(|i| items.get(*i))
        };
        let level = item.map(|it| hatch_level(it.stale)).unwrap_or(0);
        // nested boxes for the parts, under the two text rows; hatching shows inside them
        let text_rows = inner.height.min(2);
        let nest = Rect::new(
            inner.x,
            inner.y + text_rows,
            inner.width,
            inner.height - text_rows,
        );
        let parts = match item {
            // in ASCII the outlines would be rows of dots: the tile's own text says enough
            Some(it) if !v.ascii() => nested(&it.parts, nest, opts.unit),
            _ => Nested::default(),
        };
        if level > 0 || !parts.dots.is_empty() {
            let shade = v.shade(level);
            for y in inner.y..inner.y + inner.height {
                for x in inner.x..inner.x + inner.width {
                    let (sym, style) = match parts.dots.at(x - inner.x, y.wrapping_sub(nest.y)) {
                        Some(ch) if y >= nest.y => (ch.to_string(), v.t("ui.border")),
                        _ if level > 0 => (shade.to_string(), hatch),
                        _ => continue,
                    };
                    set(buf, inner, x as i32, y as i32, &sym, style);
                }
            }
        }
        for (r, label) in &parts.labels {
            let room = r.width as usize;
            let text = v.clip(label, room);
            put(buf, *r, r.x as i32, r.y as i32, &text, v.t("ui.muted"));
        }
        let iw = inner.width as usize;
        let selected = is_selected(t);
        let reclaimable = item.is_some_and(|it| it.reclaimable);
        let (label, value) = match item {
            Some(it) => (
                it.label.clone(),
                it.text.clone().unwrap_or_else(|| opts.unit.fmt(it.value)),
            ),
            // The tail of small items can outweigh any single tile; say that none of them matters on its
            // own: how many, their total, and the largest one (inputs are sorted largest first).
            None => {
                let biggest = t.items.iter().map(|&i| items[i].value).fold(0.0, f64::max);
                let n = t.items.len();
                // the longest label that fits whole: a clipped "2 sma…" says less than "+2"
                let label = [format!("{n} smaller"), format!("{n} more"), format!("+{n}")]
                    .into_iter()
                    .find(|l| width(l) <= iw)
                    .unwrap_or_else(|| format!("+{n}"));
                (
                    label,
                    format!("{} · each ≤ {}", opts.unit.fmt(t.value), opts.unit.fmt(biggest)),
                )
            }
        };
        let mut prefix = String::new();
        if selected {
            prefix.push_str(v.g.select);
            prefix.push(' ');
        }
        if reclaimable {
            prefix.push_str(v.reclaim_mark());
            prefix.push(' ');
        }
        if width(&prefix) + 3 > iw {
            prefix.clear();
        }
        let label_style = if selected {
            v.t("ui.selection")
        } else if reclaimable {
            v.t("ui.accent")
        } else if item.is_none() {
            v.t("ui.muted")
        } else {
            v.t("ui.text")
        };
        let value_style = if reclaimable {
            v.t("ui.accent")
        } else {
            v.t("text.number")
        };
        // one blank after a text keeps the hatching off its last letter
        let pad = |s: String| if level > 0 && width(&s) < iw { s + " " } else { s };
        let head = format!("{prefix}{label}");
        let (x, y) = (inner.x as i32, inner.y as i32);
        if inner.height >= 2 {
            put(buf, inner, x, y, &pad(v.clip(&head, iw)), label_style);
            let long = format!("{value} reclaimable");
            let second = if reclaimable && width(&long) <= iw {
                long
            } else {
                value
            };
            // a bucket's "total · each ≤ max" falls back to the total when narrow
            let second = if width(&second) > iw && item.is_none() {
                opts.unit.fmt(t.value)
            } else {
                second
            };
            if width(&second) <= iw {
                put(buf, inner, x, y + 1, &pad(second), value_style);
            }
        } else if width(&head) + 1 + width(&value) <= iw {
            let nx = put(buf, inner, x, y, &format!("{head} "), label_style);
            put(buf, inner, nx, y, &pad(value), value_style);
        } else {
            put(buf, inner, x, y, &pad(v.clip(&head, iw)), label_style);
        }
    }
    // group names sit on the group's top border
    for g in &layout.groups {
        let room = (g.rect.width as usize).saturating_sub(4);
        if room < 4 {
            continue;
        }
        let name = v.clip(&g.name, room);
        let with_value = format!("{name} {}", opts.unit.fmt(g.value));
        let text = if width(&with_value) <= room {
            with_value
        } else {
            name
        };
        put(
            buf,
            g.rect,
            g.rect.x as i32 + 1,
            g.rect.y as i32,
            &format!(" {text} "),
            v.t("text.label"),
        );
    }
}

/// Nested boxes for a tile's parts: Braille outlines (a 1-dot gap between neighbours) and the labels that
/// fit inside them.
#[derive(Debug, Default)]
struct Nested {
    dots: Braille,
    labels: Vec<(Rect, String)>,
}

/// At most this many parts get their own box; the rest share one.
const MAX_PARTS: usize = 12;

fn nested(parts: &[(String, f64)], area: Rect, unit: Unit) -> Nested {
    let mut out = Nested::default();
    let mut vals: Vec<(String, f64)> = parts
        .iter()
        .filter(|(_, v)| v.is_finite() && *v > 0.0)
        .cloned()
        .collect();
    // Only draw nested Braille process sub-boxes inside roomy tiles (>= 16×4 cells), keeping narrow 60/80-col
    // maps and tiny side tiles clean.
    if vals.len() < 2 || area.width < 16 || area.height < 4 {
        return out;
    }
    vals.sort_by(|a, b| b.1.total_cmp(&a.1));
    if vals.len() > MAX_PARTS {
        let rest: f64 = vals[MAX_PARTS - 1..].iter().map(|(_, v)| *v).sum();
        let n = vals.len() - (MAX_PARTS - 1);
        vals.truncate(MAX_PARTS - 1);
        vals.push((format!("+{n}"), rest));
    }
    let mut dots = Braille::new(area.width, area.height);
    let (w, h) = dots.dots();
    let sizes: Vec<f64> = vals.iter().map(|(_, v)| *v).collect();
    for ((name, value), [x0, y0, x1, y1]) in
        vals.iter()
            .zip(squarify_impl(&sizes, [0.0, 0.0, w, h], 1.0, false))
    {
        let (a, b, c, d) = (
            x0.round() as i64 + 1,
            y0.round() as i64 + 1,
            x1.round() as i64 - 1,
            y1.round() as i64 - 1,
        );
        if c - a < 3 || d - b < 3 {
            // Skip tiny helper processes rather than plotting a stray single Braille dot artifact.
            continue;
        }
        dots.rect(a, b, c - 1, d - 1);
        // a label on the first cell row wholly inside the outline
        let row = (b + 1 + 3) / 4;
        let (col0, col1) = ((a + 1 + 1) / 2, (c - 1) / 2);
        if row * 4 + 3 < d - 1 && col1 - col0 >= 3 {
            let size = unit.fmt(*value);
            let with_size = format!("{name} {size}");
            let at = |r: i64| Rect::new(area.x + col0 as u16, area.y + r as u16, (col1 - col0) as u16, 1);
            if width(&with_size) <= (col1 - col0) as usize {
                out.labels.push((at(row), with_size));
            } else {
                out.labels.push((at(row), name.clone()));
                // the size on the next row when that row is inside the outline too
                if (row + 1) * 4 + 3 < d - 1 && width(&size) <= (col1 - col0) as usize {
                    out.labels.push((at(row + 1), size));
                }
            }
        }
    }
    out.dots = dots;
    out
}

/// Layout + draw in one call; returns the layout for hit-testing and navigation.
pub fn draw(
    items: &[TreemapItem],
    area: Rect,
    opts: &TreemapOpts,
    buf: &mut Buffer,
    v: &Viz,
) -> TreemapLayout {
    let l = layout(items, area, opts);
    render(items, &l, opts, buf, v);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, value: f64) -> TreemapItem {
        TreemapItem {
            label: label.into(),
            value,
            ..Default::default()
        }
    }

    #[test]
    fn squarify_areas_sum_and_stay_square() {
        // the example of the paper: 6 6 4 3 2 2 1 in a 6 × 4 rectangle
        let vals = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let r = squarify(&vals, 6.0, 4.0);
        assert_eq!(r.len(), vals.len());
        let mut total = 0.0;
        for (b, v) in r.iter().zip(&vals) {
            let (w, h) = (b[2] - b[0], b[3] - b[1]);
            assert!((w * h - v).abs() < 1e-9, "area {} for value {v}", w * h);
            assert!(b[0] >= -1e-9 && b[1] >= -1e-9 && b[2] <= 6.0 + 1e-9 && b[3] <= 4.0 + 1e-9);
            total += w * h;
        }
        assert!((total - 24.0).abs() < 1e-9);
        // first row of the paper: the two 6s side by side in a 3-wide column, each 3 × 2
        assert!((r[0][2] - r[0][0] - 3.0).abs() < 1e-9 && (r[0][3] - r[0][1] - 2.0).abs() < 1e-9);
        let worst = r
            .iter()
            .map(|b| {
                let (w, h) = (b[2] - b[0], b[3] - b[1]);
                (w / h).max(h / w)
            })
            .fold(0.0, f64::max);
        // the paper's own result ends with the 1 in a 0.6 × 1.67 strip (ratio 2.78)
        assert!(worst < 2.8, "worst aspect ratio {worst}");
        // a slice-and-dice layout of the same data has a 6 × 1/6 sliver: squarify must do far better
        let equal = squarify(&[1.0; 16], 8.0, 8.0);
        assert!(equal.iter().all(|b| ((b[2] - b[0]) - (b[3] - b[1])).abs() < 1e-9));
    }

    #[test]
    fn cells_are_covered_once_and_areas_follow_values() {
        let items: Vec<TreemapItem> = [3600.0, 3370.0, 2250.0, 2130.0, 2080.0, 840.0, 475.0, 400.0]
            .iter()
            .enumerate()
            .map(|(i, v)| item(&format!("item{i}"), *v))
            .collect();
        let area = Rect::new(3, 2, 100, 30);
        let l = layout(&items, area, &TreemapOpts::default());
        assert_eq!(l.tiles.len(), items.len(), "everything fits at 100 × 30");
        // every interior cell belongs to exactly one tile; tiles stay inside the area
        let mut seen = std::collections::HashSet::new();
        for t in &l.tiles {
            let r = t.rect;
            assert!(r.x >= area.x && r.y >= area.y);
            assert!(r.x + r.width <= area.x + area.width && r.y + r.height <= area.y + area.height);
            let inner = t.inner();
            assert!(inner.width >= 6 && inner.height >= 1);
            for y in inner.y..inner.y + inner.height {
                for x in inner.x..inner.x + inner.width {
                    assert!(seen.insert((x, y)), "cell {x},{y} in two tiles");
                }
            }
        }
        // line-coordinate areas sum to the area and follow the values within snapping error
        let total: f64 = items.iter().map(|i| i.value).sum();
        let grid = (99 * 29) as f64;
        let mut sum = 0.0;
        for t in &l.tiles {
            let a = (t.rect.width - 1) as f64 * (t.rect.height - 1) as f64;
            sum += a;
            let want = t.value / total * grid;
            assert!((a - want).abs() <= 0.25 * want + 12.0, "area {a}, want {want}");
        }
        assert_eq!(sum, grid);
        // visually square-ish: cells are twice as tall as wide
        for t in l.tiles.iter().take(5) {
            let (w, h) = ((t.rect.width - 1) as f64, (t.rect.height - 1) as f64 * 2.0);
            assert!((w / h).max(h / w) < 3.0, "{:?}", t.rect);
        }
    }

    #[test]
    fn small_items_merge_into_more() {
        let mut items: Vec<TreemapItem> = (0..300)
            .map(|i| item(&format!("p{i}"), 1000.0 / (i + 1) as f64))
            .collect();
        items[7].value = f64::NAN;
        items[8].value = -4.0;
        items[9].value = 0.0;
        let l = layout(&items, Rect::new(0, 0, 80, 20), &TreemapOpts::default());
        let more: Vec<&Tile> = l.tiles.iter().filter(|t| t.more).collect();
        assert_eq!(more.len(), 1);
        let shown: usize = l.tiles.iter().filter(|t| !t.more).count();
        assert!(shown >= 5, "{shown} tiles");
        assert_eq!(
            shown + more[0].items.len(),
            297,
            "NaN, negative and zero get no tile"
        );
        assert!(l
            .tiles
            .iter()
            .all(|t| t.inner().width >= 6 && t.inner().height >= 1));
        assert_eq!(l.tile_of(0), Some(0));
        assert_eq!(l.tile_of(299), l.tiles.iter().position(|t| t.more));
        assert_eq!(l.tile_of(7), None);
        // one huge outlier: the rest still gets a bucket, nothing overflows
        let mut out = vec![item("huge", 1e18)];
        out.extend((0..20).map(|i| item(&format!("s{i}"), 1.0)));
        let l = layout(&out, Rect::new(0, 0, 60, 10), &TreemapOpts::default());
        assert_eq!(
            l.tiles.len(),
            2,
            "the outlier keeps its own tile beside the bucket"
        );
        assert!(!l.tiles[0].more && l.tiles[0].items == vec![0]);
        assert!(l.tiles[1].more && l.tiles[1].items.len() == 20);
        assert!(l
            .tiles
            .iter()
            .all(|t| t.rect.x + t.rect.width <= 60 && t.rect.y + t.rect.height <= 10));
    }

    #[test]
    fn degenerate_areas_and_data() {
        let items = vec![item("a", 2.0), item("b", 1.0)];
        for (w, h) in [(0, 0), (1, 1), (5, 1), (3, 3), (7, 2), (200, 1)] {
            let l = layout(&items, Rect::new(0, 0, w, h), &TreemapOpts::default());
            assert!(l.tiles.is_empty(), "{w}x{h}");
            assert_eq!(l.hit(0, 0), None);
        }
        assert!(layout(&[], Rect::new(0, 0, 80, 24), &TreemapOpts::default())
            .tiles
            .is_empty());
        let zero = vec![item("z", 0.0), item("n", f64::NAN)];
        assert!(layout(&zero, Rect::new(0, 0, 80, 24), &TreemapOpts::default())
            .tiles
            .is_empty());
        // one item takes the whole area and is not a bucket
        let l = layout(&items[..1], Rect::new(0, 0, 40, 10), &TreemapOpts::default());
        assert_eq!(l.tiles.len(), 1);
        assert!(!l.tiles[0].more);
        assert_eq!(l.tiles[0].rect, Rect::new(0, 0, 40, 10));
        // the smallest area that holds one tile
        let l = layout(&items, Rect::new(0, 0, 8, 3), &TreemapOpts::default());
        assert_eq!(l.tiles.len(), 1);
        assert!(l.tiles[0].more && l.tiles[0].items.len() == 2);
    }

    #[test]
    fn hit_testing_and_neighbours() {
        let items: Vec<TreemapItem> = [8.0, 6.0, 4.0, 3.0, 2.0, 1.0]
            .iter()
            .enumerate()
            .map(|(i, v)| item(&format!("i{i}"), *v))
            .collect();
        let l = layout(&items, Rect::new(0, 0, 80, 24), &TreemapOpts::default());
        assert_eq!(l.tiles.len(), 6);
        for (i, t) in l.tiles.iter().enumerate() {
            let c = t.inner();
            assert_eq!(l.hit(c.x, c.y), Some(i));
            assert_eq!(l.hit(c.x + c.width - 1, c.y + c.height - 1), Some(i));
        }
        assert!(l.hit(0, 0).is_some(), "a border cell resolves to a tile");
        assert_eq!(l.hit(80, 0), None);
        // moving right then left from the biggest tile comes back; edges return None
        assert_eq!(l.neighbor(0, Dir::Left), None);
        assert_eq!(l.neighbor(0, Dir::Up), None);
        let right = l.neighbor(0, Dir::Right).expect("a tile to the right");
        assert_eq!(l.neighbor(right, Dir::Left), Some(0));
        // every tile is reachable from the first one
        let mut reach = vec![false; l.tiles.len()];
        let mut stack = vec![0];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut reach[i], true) {
                continue;
            }
            for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                stack.extend(l.neighbor(i, d));
            }
        }
        assert!(reach.iter().all(|r| *r), "{reach:?}");
        assert_eq!(l.neighbor(99, Dir::Left), None);
    }

    #[test]
    fn groups_nest_and_zoom() {
        let mut items = vec![item("solo", 5.0)];
        for (i, v) in [4.0, 3.0, 2.0].iter().enumerate() {
            let mut it = item(&format!("d{i}"), *v);
            it.group = Some("daemons".into());
            items.push(it);
        }
        items[2].selected = true;
        let l = layout(&items, Rect::new(0, 0, 80, 20), &TreemapOpts::default());
        assert_eq!(l.groups.len(), 1);
        assert_eq!(l.groups[0].value, 9.0);
        let g = l.groups[0].rect;
        let kids: Vec<&Tile> = l.tiles.iter().filter(|t| t.group == Some(0)).collect();
        assert_eq!(kids.len(), 3);
        for k in &kids {
            assert!(k.rect.x >= g.x && k.rect.y >= g.y);
            assert!(k.rect.x + k.rect.width <= g.x + g.width && k.rect.y + k.rect.height <= g.y + g.height);
        }
        assert_eq!(l.selected(&items), l.tile_of(2));
        let z = layout_zoom(
            &items,
            "daemons",
            Rect::new(0, 0, 80, 20),
            &TreemapOpts::default(),
        );
        assert_eq!(z.tiles.len(), 3);
        assert!(z.groups.is_empty());
        assert_eq!(z.tiles[0].items, vec![1], "indexes still refer to the input");
        assert!(
            layout_zoom(&items, "nope", Rect::new(0, 0, 80, 20), &TreemapOpts::default())
                .tiles
                .is_empty()
        );
    }

    #[test]
    fn hatching_levels() {
        assert_eq!(hatch_level(0.0), 0);
        assert_eq!(hatch_level(0.3), 1);
        assert_eq!(hatch_level(0.6), 2);
        assert_eq!(hatch_level(1.0), 3);
        assert_eq!(hatch_level(9.0), 3);
        assert_eq!(hatch_level(f64::NAN), 0);
        assert_eq!(hatch_level(-1.0), 0);
    }
}
