//! A Braille dot canvas: every cell holds 2 × 4 dots, so lines, circles and nested rectangles are drawn at
//! 2× the horizontal and 4× the vertical resolution of the character grid (the same trick as D3 renders
//! in a terminal; a dot is about square in common fonts). Pure until [`Braille::draw`], which merges the
//! dots into a buffer: a cell that already holds Braille keeps its dots (layers add up), any other symbol
//! (a label) is left alone. With ASCII glyphs the renderer turns Braille into `.` (see `render::asciify`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

const BASE: u32 = 0x2800;

/// Dot (col, row) inside a cell → bit, per the Unicode Braille pattern numbering.
const BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Braille {
    w: usize,
    h: usize,
    cells: Vec<u8>,
}

impl Braille {
    /// A canvas of `w` × `h` cells (`2w` × `4h` dots).
    pub fn new(w: u16, h: u16) -> Self {
        let (w, h) = (w as usize, h as usize);
        Braille {
            w,
            h,
            cells: vec![0; w * h],
        }
    }

    /// Size in dots.
    pub fn dots(&self) -> (f64, f64) {
        ((self.w * 2) as f64, (self.h * 4) as f64)
    }

    pub fn is_empty(&self) -> bool {
        self.cells.iter().all(|b| *b == 0)
    }

    /// Sets one dot; outside the canvas is ignored.
    pub fn set(&mut self, x: i64, y: i64) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.w * 2 || y >= self.h * 4 {
            return;
        }
        self.cells[(y / 4) * self.w + x / 2] |= BITS[x % 2][y % 4];
    }

    /// A straight line (DDA, one dot per step). `dash`: 3 dots on, 2 off.
    pub fn line(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, dash: bool) {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return;
        }
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as usize;
        for i in 0..=steps {
            if dash && i % 5 >= 3 {
                continue;
            }
            let t = i as f64 / steps as f64;
            self.set(
                (x0 + (x1 - x0) * t).round() as i64,
                (y0 + (y1 - y0) * t).round() as i64,
            );
        }
    }

    /// A circle outline of radius `r` dots (a single dot below radius 1).
    pub fn circle(&mut self, cx: f64, cy: f64, r: f64) {
        if !(cx.is_finite() && cy.is_finite() && r.is_finite()) {
            return;
        }
        if r < 1.0 {
            self.set(cx.round() as i64, cy.round() as i64);
            return;
        }
        let n = ((r * 8.0).ceil() as usize).max(8);
        for i in 0..n {
            let a = i as f64 / n as f64 * std::f64::consts::TAU;
            self.set(
                (cx + r * a.cos()).round() as i64,
                (cy + r * a.sin()).round() as i64,
            );
        }
    }

    /// A filled disc of radius `r` dots.
    pub fn disc(&mut self, cx: f64, cy: f64, r: f64) {
        if !(cx.is_finite() && cy.is_finite() && r.is_finite()) || r < 0.0 {
            return;
        }
        let (x0, x1) = ((cx - r).floor() as i64, (cx + r).ceil() as i64);
        let (y0, y1) = ((cy - r).floor() as i64, (cy + r).ceil() as i64);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (dx, dy) = (x as f64 - cx, y as f64 - cy);
                if dx * dx + dy * dy <= r * r + 0.25 {
                    self.set(x, y);
                }
            }
        }
    }

    /// A rectangle outline over the dots `x0..=x1`, `y0..=y1`.
    pub fn rect(&mut self, x0: i64, y0: i64, x1: i64, y1: i64) {
        for x in x0..=x1 {
            self.set(x, y0);
            self.set(x, y1);
        }
        for y in y0..=y1 {
            self.set(x0, y);
            self.set(x1, y);
        }
    }

    /// The character of one cell, if it holds a dot.
    pub fn at(&self, col: u16, row: u16) -> Option<char> {
        let (c, r) = (col as usize, row as usize);
        if c >= self.w || r >= self.h || self.cells[r * self.w + c] == 0 {
            return None;
        }
        char::from_u32(BASE + self.cells[r * self.w + c] as u32)
    }

    /// The cells that hold at least one dot, as `(col, row, char)`.
    pub fn cells(&self) -> impl Iterator<Item = (u16, u16, char)> + '_ {
        self.cells
            .iter()
            .enumerate()
            .filter(|(_, b)| **b != 0)
            .map(|(i, b)| {
                let ch = char::from_u32(BASE + *b as u32).unwrap_or(' ');
                ((i % self.w) as u16, (i / self.w) as u16, ch)
            })
    }

    /// Merges the dots into `buf` at `area`'s top left, clipped to `area`, in `style`.
    pub fn draw(&self, buf: &mut Buffer, area: Rect, style: Style) {
        for (cx, cy, ch) in self.cells() {
            if cx >= area.width || cy >= area.height {
                continue;
            }
            let (x, y) = (area.x + cx, area.y + cy);
            if !buf.area.contains((x, y).into()) {
                continue;
            }
            let cell = &mut buf[(x, y)];
            let existing = cell.symbol().chars().next().unwrap_or(' ');
            let merged = if (0x2800..=0x28FF).contains(&(existing as u32)) {
                char::from_u32(existing as u32 | ch as u32).unwrap_or(ch)
            } else if existing == ' ' {
                ch
            } else {
                continue;
            };
            cell.set_char(merged).set_style(style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: &Braille) -> Vec<String> {
        let mut rows = vec![vec![' '; b.w]; b.h];
        for (x, y, ch) in b.cells() {
            rows[y as usize][x as usize] = ch;
        }
        rows.into_iter().map(|r| r.into_iter().collect()).collect()
    }

    #[test]
    fn dots_map_to_the_unicode_pattern() {
        let mut b = Braille::new(1, 1);
        b.set(0, 0);
        assert_eq!(text(&b), ["⠁"]);
        b.set(1, 3);
        assert_eq!(text(&b), ["⢁"]);
        for (x, y) in [(0, 1), (0, 2), (0, 3), (1, 0), (1, 1), (1, 2)] {
            b.set(x, y);
        }
        assert_eq!(text(&b), ["⣿"]);
    }

    #[test]
    fn out_of_range_and_nan_never_panic() {
        let mut b = Braille::new(2, 1);
        b.set(-1, 0);
        b.set(4, 0);
        b.set(0, 4);
        b.line(f64::NAN, 0.0, 3.0, 3.0, false);
        b.circle(1.0, 1.0, f64::INFINITY);
        b.disc(1.0, 1.0, -2.0);
        assert!(b.is_empty());
        let mut z = Braille::new(0, 0);
        z.line(0.0, 0.0, 10.0, 10.0, false);
        z.rect(0, 0, 5, 5);
        assert!(z.is_empty());
    }

    #[test]
    fn lines_rects_and_dashes() {
        let mut b = Braille::new(4, 1);
        b.line(0.0, 0.0, 7.0, 0.0, false);
        assert_eq!(text(&b), ["⠉⠉⠉⠉"]);
        let mut d = Braille::new(5, 1);
        d.line(0.0, 3.0, 9.0, 3.0, true);
        assert_eq!(text(&d), ["⣀⡀⢀⣀ "], "3 on, 2 off");
        let mut r = Braille::new(2, 1);
        r.rect(0, 0, 3, 3);
        assert_eq!(text(&r), ["⣏⣹"]);
    }

    #[test]
    fn draw_merges_braille_and_keeps_labels() {
        let area = Rect::new(0, 0, 3, 1);
        let mut buf = Buffer::empty(area);
        buf[(1, 0)].set_char('A');
        let mut a = Braille::new(3, 1);
        a.set(0, 0);
        a.set(2, 0);
        a.draw(&mut buf, area, Style::default());
        let mut b = Braille::new(3, 1);
        b.set(1, 3);
        b.set(3, 0);
        b.draw(&mut buf, area, Style::default());
        assert_eq!(buf[(0, 0)].symbol(), "⢁", "layers add up");
        assert_eq!(buf[(1, 0)].symbol(), "A", "a label is never drawn over");
    }
}
