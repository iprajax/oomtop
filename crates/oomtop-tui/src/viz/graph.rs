//! Node-link graph on a Braille canvas (D3's force layout adapted to cells): nodes are circles whose area
//! follows their value, edges are lines between them, labels sit beside their node where they do not
//! collide with another label.
//!
//! The layout is Fruchterman–Reingold (repulsion between every pair, attraction along edges, a little
//! gravity to the centre, cooling temperature) from a fixed start on an ellipse, so the same input always
//! gives the same picture: snapshot tests stay stable and a refresh with the same nodes does not move them.
//! Radii are quantized, so a value that drifts a little between samples moves nothing either.
//!
//! Meaning never rests on color alone: a dashed edge and a `▲` mark "reachable from outside", the
//! selection glyph marks the selected node, a filled disc marks it too.

use super::braille::Braille;
use super::{put, width, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphNode {
    pub label: String,
    /// Size (bytes, usually): the circle's area. NaN / negative / zero draw the smallest circle.
    pub value: f64,
    /// Printed after the label ("9.9G"); `None` prints nothing.
    pub text: Option<String>,
    pub selected: bool,
    /// Warn mark (`▲` before the label, warn style): e.g. reachable from the network.
    pub warn: bool,
    /// Not a process group but a place (the network): a small fixed circle, label in warn style.
    pub place: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphEdge {
    pub a: usize,
    pub b: usize,
    /// e.g. connections; ≥ 3 draws a double line, ≥ 2 prints `×n` at the midpoint when there is room.
    pub weight: f64,
    /// Dashed, in warn style (e.g. "reachable from the network", not a live connection).
    pub dashed: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GraphLayout {
    pub area: Rect,
    /// Node centres, in dots (`2 ×` columns, `4 ×` rows from the area's top left).
    pub pos: Vec<(f64, f64)>,
    /// Radii, in dots.
    pub radius: Vec<f64>,
}

impl GraphLayout {
    /// The node whose circle (or label cell row) is under a cell, if any.
    pub fn hit(&self, col: u16, row: u16) -> Option<usize> {
        if col < self.area.x || row < self.area.y {
            return None;
        }
        let (x, y) = (
            (col - self.area.x) as f64 * 2.0 + 1.0,
            (row - self.area.y) as f64 * 4.0 + 2.0,
        );
        let dist = |i: usize| ((x - self.pos[i].0).powi(2) + (y - self.pos[i].1).powi(2)).sqrt();
        (0..self.pos.len().min(self.radius.len()))
            .filter(|&i| dist(i) <= self.radius[i] + 2.0)
            .min_by(|&a, &b| dist(a).total_cmp(&dist(b)))
    }
}

const ITERATIONS: usize = 240;
const GRAVITY: f64 = 6.0;

fn clean(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

/// Radii in dots: area ∝ value, between 2 and a size that suits the canvas, rounded to whole dots.
fn radii(nodes: &[GraphNode], w: f64, h: f64) -> Vec<f64> {
    let max_v = nodes.iter().map(|n| clean(n.value)).fold(0.0, f64::max);
    let r_max = (w.min(h) / 9.0).clamp(2.0, 9.0);
    nodes
        .iter()
        .map(|n| {
            if n.place || max_v <= 0.0 {
                return 2.0;
            }
            (2.0 + (r_max - 2.0) * (clean(n.value) / max_v).sqrt()).round()
        })
        .collect()
}

/// Lays the graph out in `area` (pure, deterministic).
pub fn layout(nodes: &[GraphNode], edges: &[GraphEdge], area: Rect) -> GraphLayout {
    let mut out = GraphLayout {
        area,
        ..Default::default()
    };
    let n = nodes.len();
    if n == 0 || area.width < 4 || area.height < 2 {
        return out;
    }
    let (w, h) = (area.width as f64 * 2.0, area.height as f64 * 4.0);
    let radius = radii(nodes, w, h);
    let (cx, cy) = (w / 2.0, h / 2.0);
    // Start on an ellipse in input order (the caller sorts), a fixed phase so nothing starts on an axis.
    let mut pos: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            if n == 1 {
                return (cx, cy);
            }
            let a = i as f64 / n as f64 * std::f64::consts::TAU + 0.4;
            (cx + 0.36 * w * a.cos(), cy + 0.36 * h * a.sin())
        })
        .collect();
    let k = (w * h / n as f64).sqrt() * 0.6;
    let valid: Vec<&GraphEdge> = edges
        .iter()
        .filter(|e| e.a < n && e.b < n && e.a != e.b)
        .collect();
    for it in 0..ITERATIONS {
        let temp = (w.min(h) / 6.0) * (1.0 - it as f64 / ITERATIONS as f64) + 0.5;
        let mut disp = vec![(0.0f64, 0.0f64); n];
        for i in 0..n {
            for j in i + 1..n {
                let (mut dx, mut dy) = (pos[i].0 - pos[j].0, pos[i].1 - pos[j].1);
                if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
                    // deterministic nudge for coincident nodes
                    dx = (i as f64 - j as f64) * 0.5;
                    dy = 0.3;
                }
                let dist = (dx * dx + dy * dy).sqrt();
                // distance between circle edges (plus a gap), so big circles keep their room
                let gap = (dist - radius[i] - radius[j] - 3.0).max(0.5);
                let f = k * k / gap / dist.max(1e-6);
                disp[i].0 += dx * f;
                disp[i].1 += dy * f;
                disp[j].0 -= dx * f;
                disp[j].1 -= dy * f;
            }
        }
        for e in &valid {
            let (dx, dy) = (pos[e.a].0 - pos[e.b].0, pos[e.a].1 - pos[e.b].1);
            let dist = (dx * dx + dy * dy).sqrt().max(1e-6);
            let f = dist / k;
            disp[e.a].0 -= dx * f;
            disp[e.a].1 -= dy * f;
            disp[e.b].0 += dx * f;
            disp[e.b].1 += dy * f;
        }
        for (i, p) in pos.iter_mut().enumerate() {
            // gravity (like an edge to the centre, per axis scaled to the area) keeps loose nodes and
            // the far ends of chains out of the corners
            let (gx, gy) = ((cx - p.0) / (w / 2.0).max(1.0), (cy - p.1) / (h / 2.0).max(1.0));
            let g = GRAVITY * k;
            let (dx, dy) = (
                disp[i].0 + gx * gx.abs() * g * w / h.max(1.0),
                disp[i].1 + gy * gy.abs() * g,
            );
            let len = (dx * dx + dy * dy).sqrt();
            if len > 0.0 {
                let step = len.min(temp);
                p.0 += dx / len * step;
                p.1 += dy / len * step;
            }
            let r = radius[i] + 1.0;
            p.0 = p.0.clamp(r, (w - 1.0 - r).max(r));
            p.1 = p.1.clamp(r, (h - 1.0 - r).max(r));
        }
    }
    out.pos = pos.into_iter().map(|(x, y)| (x.round(), y.round())).collect();
    out.radius = radius;
    out
}

/// Draws `layout` (made from the same `nodes` and `edges`): edges, then nodes, then labels.
pub fn render(nodes: &[GraphNode], edges: &[GraphEdge], layout: &GraphLayout, buf: &mut Buffer, v: &Viz) {
    let area = layout.area;
    if layout.pos.len() != nodes.len() || nodes.is_empty() {
        return;
    }
    let mut plain = Braille::new(area.width, area.height);
    let mut warn = Braille::new(area.width, area.height);
    let mut node_dots = Braille::new(area.width, area.height);
    let mut sel_dots = Braille::new(area.width, area.height);
    let p = &layout.pos;
    let r = &layout.radius;
    for e in edges {
        if e.a >= nodes.len() || e.b >= nodes.len() || e.a == e.b {
            continue;
        }
        let (dx, dy) = (p[e.b].0 - p[e.a].0, p[e.b].1 - p[e.a].1);
        let d = (dx * dx + dy * dy).sqrt();
        if d <= r[e.a] + r[e.b] + 1.0 {
            continue;
        }
        let (ux, uy) = (dx / d, dy / d);
        let (x0, y0) = (p[e.a].0 + ux * (r[e.a] + 1.0), p[e.a].1 + uy * (r[e.a] + 1.0));
        let (x1, y1) = (p[e.b].0 - ux * (r[e.b] + 1.0), p[e.b].1 - uy * (r[e.b] + 1.0));
        let layer = if e.dashed { &mut warn } else { &mut plain };
        layer.line(x0, y0, x1, y1, e.dashed);
        if e.weight >= 3.0 && !e.dashed {
            // a heavier link is a double line (offset by one dot across it)
            layer.line(x0 - uy, y0 + ux, x1 - uy, y1 + ux, false);
        }
    }
    for (i, n) in nodes.iter().enumerate() {
        let (x, y) = p[i];
        let layer = if n.selected { &mut sel_dots } else { &mut node_dots };
        if n.place {
            layer.circle(x, y, r[i]);
            continue;
        }
        layer.circle(x, y, r[i]);
        // a filled core: the selected node is filled entirely
        layer.disc(x, y, if n.selected { r[i] } else { (r[i] * 0.45).max(0.6) });
    }
    plain.draw(buf, area, v.t("ui.muted"));
    warn.draw(buf, area, v.t("state.warn"));
    node_dots.draw(buf, area, v.t("ui.text"));
    sel_dots.draw(buf, area, v.t("ui.accent"));

    // Labels: selected first, then largest first; each takes the first spot beside its circle that covers
    // no circle and no other label, preferring one that covers no edge either.
    let (aw, ah) = (area.width as usize, area.height as usize);
    let mut taken = vec![false; aw * ah];
    for (i, &(x, y)) in p.iter().enumerate() {
        let cols = ((x - r[i]) / 2.0).floor().max(0.0) as usize..=((x + r[i]) / 2.0).floor() as usize;
        for row in ((y - r[i]) / 4.0).floor().max(0.0) as usize..=((y + r[i]) / 4.0).floor() as usize {
            for col in cols.clone() {
                if row < ah && col < aw {
                    taken[row * aw + col] = true;
                }
            }
        }
    }
    let mut edge_cell = vec![false; aw * ah];
    for layer in [&plain, &warn] {
        for (col, row, _) in layer.cells() {
            if (row as usize) < ah && (col as usize) < aw {
                edge_cell[row as usize * aw + col as usize] = true;
            }
        }
    }
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by(|&a, &b| {
        nodes[b]
            .selected
            .cmp(&nodes[a].selected)
            .then(clean(nodes[b].value).total_cmp(&clean(nodes[a].value)))
    });
    let free = |taken: &[bool], col: i64, row: i64, len: usize| -> bool {
        if col < 0 || row < 0 || row as usize >= ah || col as usize + len > aw {
            return false;
        }
        (col as usize..col as usize + len).all(|c| !taken[row as usize * aw + c])
    };
    let clear = |col: i64, row: i64, len: usize| -> bool {
        (col.max(0) as usize..(col.max(0) as usize + len).min(aw))
            .all(|c| !edge_cell[row.max(0) as usize * aw + c])
    };
    for &i in &order {
        let n = &nodes[i];
        let mut head = String::new();
        if n.selected {
            head.push_str(v.g.select);
            head.push(' ');
        }
        if n.warn || n.place {
            head.push_str(v.g.warn);
            head.push(' ');
        }
        let value = n.text.clone().unwrap_or_default();
        let full = if value.is_empty() {
            format!("{head}{}", n.label)
        } else {
            format!("{head}{} {value}", n.label)
        };
        let short = format!("{head}{}", v.clip(&n.label, 14));
        let (x, y) = p[i];
        let (col, row) = ((x / 2.0).floor() as i64, (y / 4.0).floor() as i64);
        let rc = (r[i] / 2.0).ceil() as i64;
        let rr = (r[i] / 4.0).ceil() as i64;
        let mut placed = None;
        'search: for strict in [true, false] {
            for text in [full.as_str(), short.as_str()] {
                let len = width(text);
                let spots = [
                    (col + rc + 2, row),
                    (col - rc - 2 - len as i64, row),
                    (col - len as i64 / 2, row + rr + 1),
                    (col - len as i64 / 2, row - rr - 1),
                    (col + rc + 2, row - 1),
                    (col + rc + 2, row + 1),
                ];
                for (sc, sr) in spots {
                    if free(&taken, sc, sr, len) && (!strict || clear(sc, sr, len)) {
                        placed = Some((sc, sr, text.to_string(), len));
                        break 'search;
                    }
                }
            }
        }
        let Some((sc, sr, text, len)) = placed else {
            continue;
        };
        for c in sc as usize..sc as usize + len {
            taken[sr as usize * aw + c] = true;
        }
        let (lx, ly) = (area.x as i32 + sc as i32, area.y as i32 + sr as i32);
        let style = if n.selected {
            v.t("ui.selection")
        } else if n.warn || n.place {
            v.t("state.warn")
        } else {
            v.t("ui.text")
        };
        // label in its style, the value after it as a number
        let label_part = width(&text).min(width(&head) + width(&n.label));
        let (l, rest) = split_at_width(&text, label_part);
        let nx = put(buf, area, lx, ly, &l, style);
        if !rest.is_empty() {
            put(buf, area, nx, ly, &rest, v.t("text.number"));
        }
    }
    // connection counts at edge midpoints, where no label sits
    for e in edges {
        if e.weight < 2.0 || e.dashed || e.a >= nodes.len() || e.b >= nodes.len() {
            continue;
        }
        let (mx, my) = ((p[e.a].0 + p[e.b].0) / 2.0, (p[e.a].1 + p[e.b].1) / 2.0);
        let text = format!("×{}", e.weight.round() as u64);
        let (col, row) = ((mx / 2.0).floor() as i64, (my / 4.0).floor() as i64);
        if free(&taken, col, row, width(&text)) {
            put(
                buf,
                area,
                area.x as i32 + col as i32,
                area.y as i32 + row as i32,
                &text,
                v.t("text.number"),
            );
        }
    }
}

/// Splits `s` after `w` display columns.
fn split_at_width(s: &str, w: usize) -> (String, String) {
    let mut acc = 0;
    for (i, ch) in s.char_indices() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if acc + cw > w {
            return (s[..i].to_string(), s[i..].to_string());
        }
        acc += cw;
    }
    (s.to_string(), String::new())
}

/// Layout + render in one call; returns the layout for hit-testing.
pub fn draw(nodes: &[GraphNode], edges: &[GraphEdge], area: Rect, buf: &mut Buffer, v: &Viz) -> GraphLayout {
    let l = layout(nodes, edges, area);
    render(nodes, edges, &l, buf, v);
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(label: &str, value: f64) -> GraphNode {
        GraphNode {
            label: label.into(),
            value,
            ..Default::default()
        }
    }

    fn sample() -> (Vec<GraphNode>, Vec<GraphEdge>) {
        let nodes = vec![
            node("sd-server", 9.9e9),
            node("Claude Code · 3f2a", 1.1e9),
            node("Claude Code · d4e5", 0.4e9),
            node("ssh", 1e7),
            GraphNode {
                label: "network".into(),
                place: true,
                ..Default::default()
            },
        ];
        let edges = vec![
            GraphEdge {
                a: 1,
                b: 0,
                weight: 1.0,
                dashed: false,
            },
            GraphEdge {
                a: 2,
                b: 0,
                weight: 3.0,
                dashed: false,
            },
            GraphEdge {
                a: 4,
                b: 0,
                weight: 1.0,
                dashed: true,
            },
        ];
        (nodes, edges)
    }

    #[test]
    fn layout_is_deterministic_and_inside_the_area() {
        let (nodes, edges) = sample();
        let area = Rect::new(3, 2, 60, 20);
        let a = layout(&nodes, &edges, area);
        let b = layout(&nodes, &edges, area);
        assert_eq!(a, b);
        for ((x, y), r) in a.pos.iter().zip(&a.radius) {
            assert!(*x - r >= 0.0 && *x + r < 120.0, "x {x} r {r}");
            assert!(*y - r >= 0.0 && *y + r < 80.0, "y {y} r {r}");
        }
        assert!(a.radius[0] > a.radius[3], "area follows the value");
    }

    #[test]
    fn linked_nodes_end_closer_than_unlinked_ones() {
        let (nodes, edges) = sample();
        let l = layout(&nodes, &edges, Rect::new(0, 0, 80, 24));
        let d = |i: usize, j: usize| {
            let (a, b) = (l.pos[i], l.pos[j]);
            ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
        };
        assert!(
            d(1, 0) < d(1, 3),
            "client near its server: {} vs {}",
            d(1, 0),
            d(1, 3)
        );
        assert!(d(2, 0) < d(2, 3));
    }

    #[test]
    fn circles_do_not_overlap() {
        let (nodes, edges) = sample();
        let l = layout(&nodes, &edges, Rect::new(0, 0, 80, 24));
        for i in 0..nodes.len() {
            for j in i + 1..nodes.len() {
                let (a, b) = (l.pos[i], l.pos[j]);
                let d = ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
                assert!(d > l.radius[i] + l.radius[j], "{i} and {j}: {d}");
            }
        }
    }

    #[test]
    fn degenerate_inputs_never_panic() {
        assert!(layout(&[], &[], Rect::new(0, 0, 40, 10)).pos.is_empty());
        let one = layout(&[node("a", f64::NAN)], &[], Rect::new(0, 0, 40, 10));
        assert_eq!(one.pos.len(), 1);
        let bad_edges = [GraphEdge {
            a: 0,
            b: 7,
            weight: f64::INFINITY,
            dashed: false,
        }];
        let two = layout(
            &[node("a", -1.0), node("b", 0.0)],
            &bad_edges,
            Rect::new(0, 0, 2, 1),
        );
        assert!(two.pos.is_empty(), "too small to draw");
        let l = layout(
            &[node("a", 1.0), node("a", 1.0)],
            &bad_edges,
            Rect::new(0, 0, 40, 10),
        );
        assert!(l.pos.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
    }

    #[test]
    fn hit_finds_the_node_under_a_cell() {
        let (nodes, edges) = sample();
        let area = Rect::new(10, 5, 80, 24);
        let l = layout(&nodes, &edges, area);
        let (x, y) = l.pos[0];
        let (col, row) = (area.x + (x / 2.0) as u16, area.y + (y / 4.0) as u16);
        assert_eq!(l.hit(col, row), Some(0));
        assert_eq!(l.hit(0, 0), None);
    }
}
