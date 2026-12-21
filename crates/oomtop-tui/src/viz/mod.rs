//! Visualization widgets on a character grid (D3 techniques adapted to cells): squarified [`treemap`],
//! [`lifelines`] on a log-like time axis, stacked [`strata`] with a forecast region and a streamgraph
//! baseline, one-cell [`horizon`] charts, a client × server [`matrix`], a force-directed node-link
//! [`graph`] on a [`braille`] dot canvas, a [`tree_gauge`] and a pure [`motion`] helper for object constancy.
//!
//! Rules shared by every widget here:
//! - inputs are small plain structs (labels, numbers, flags, slices) — no `oomtop-core` snapshot types;
//! - layout is a pure function returning a layout struct (hit-testing lives there); drawing takes the
//!   layout and writes into a ratatui [`Buffer`] clipped to its area;
//! - foreground-only drawing with semantic tokens: every widget reads the same in the `terminal` theme,
//!   without color (`none`) and with ASCII glyphs; meaning is carried by texture, glyph, position and
//!   direct labels, the accent marks "reclaimable" and "selected" only;
//! - zero-size areas, empty data, NaN/negative values and single huge outliers never panic or overflow.

pub mod braille;
pub mod graph;
pub mod horizon;
pub mod lifelines;
pub mod matrix;
pub mod motion;
pub mod strata;
pub mod tree_gauge;
pub mod treemap;

use crate::render::{fit_with, Glyphs};
use crate::style::Palette;
use ratatui::buffer::Buffer;
use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What a widget needs to draw: the resolved palette and the glyph set.
#[derive(Debug, Clone, Copy)]
pub struct Viz<'a> {
    pub p: &'a Palette,
    pub g: &'a Glyphs,
}

impl<'a> Viz<'a> {
    pub fn new(p: &'a Palette, g: &'a Glyphs) -> Self {
        Viz { p, g }
    }

    /// Style of a semantic token.
    pub fn t(&self, token: &str) -> Style {
        self.p.token(token)
    }

    pub fn ascii(&self) -> bool {
        self.g.ascii
    }

    /// Truncates with the glyph set's ellipsis and pads to exactly `w` cells.
    pub fn fit(&self, s: &str, w: usize) -> String {
        fit_with(s, w, self.g.ellipsis)
    }

    /// Truncates with the ellipsis to at most `w` cells, without padding.
    pub fn clip(&self, s: &str, w: usize) -> String {
        if s.width() <= w {
            s.to_string()
        } else {
            fit_with(s, w, self.g.ellipsis).trim_end().to_string()
        }
    }

    /// Density ramp, `0` = blank … `4` = solid: ` ░▒▓█` / ` .:=#`.
    pub fn shade(&self, level: usize) -> &'static str {
        const U: [&str; 5] = [" ", "░", "▒", "▓", "█"];
        const A: [&str; 5] = [" ", ".", ":", "=", "#"];
        if self.g.ascii {
            A[level.min(4)]
        } else {
            U[level.min(4)]
        }
    }

    /// Lower block of `n` eighths (1..=8); `0` is a blank.
    pub fn eighth(&self, n: usize) -> &'static str {
        if n == 0 {
            " "
        } else {
            self.g.spark[(n - 1).min(7)]
        }
    }

    /// Marker that repeats the accent's "reclaimable" meaning as a glyph.
    pub fn reclaim_mark(&self) -> &'static str {
        if self.g.ascii {
            "@"
        } else {
            "↺"
        }
    }
}

/// How plain numbers are printed when the caller gives no text of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unit {
    /// Bytes, short IEC form ("3.4G").
    #[default]
    Bytes,
    /// A plain count ("1234", "12k").
    Count,
    /// A percentage of 100 ("62%").
    Percent,
}

impl Unit {
    pub fn fmt(self, v: f64) -> String {
        let v = clean(v);
        match self {
            Unit::Bytes => oomtop_core::units::format_bytes_short(v.min(u64::MAX as f64) as u64),
            Unit::Count => {
                if v >= 1e6 {
                    format!("{:.1}M", v / 1e6)
                } else if v >= 1e4 {
                    format!("{:.0}k", v / 1e3)
                } else {
                    format!("{v:.0}")
                }
            }
            Unit::Percent => format!("{v:.0}%"),
        }
    }
}

/// NaN, infinities and negatives become 0: a widget never lays out a non-finite size.
pub fn clean(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

/// Resamples a series to exactly `width` points: bucket means when there are more samples than cells,
/// linear interpolation when there are fewer. NaN samples are gaps: they are skipped inside a bucket and a
/// bucket with nothing else stays NaN.
pub fn resample(values: &[f64], width: usize) -> Vec<f64> {
    let n = values.len();
    if width == 0 {
        return Vec::new();
    }
    if n == 0 {
        return vec![f64::NAN; width];
    }
    if n == width {
        return values.to_vec();
    }
    let mut out = Vec::with_capacity(width);
    if n > width {
        for c in 0..width {
            let a = c * n / width;
            let b = (((c + 1) * n) / width).max(a + 1).min(n);
            let (mut sum, mut k) = (0.0, 0usize);
            for v in &values[a..b] {
                if v.is_finite() {
                    sum += *v;
                    k += 1;
                }
            }
            out.push(if k == 0 { f64::NAN } else { sum / k as f64 });
        }
    } else {
        for c in 0..width {
            let pos = if width == 1 {
                (n - 1) as f64
            } else {
                c as f64 * (n - 1) as f64 / (width - 1) as f64
            };
            let i = (pos.floor() as usize).min(n - 1);
            let j = (i + 1).min(n - 1);
            let f = pos - i as f64;
            let (a, b) = (values[i], values[j]);
            out.push(match (a.is_finite(), b.is_finite()) {
                (true, true) => a + (b - a) * f,
                (true, false) => a,
                (false, true) => b,
                _ => f64::NAN,
            });
        }
    }
    out
}

/// Display width of a string in cells.
pub(crate) fn width(s: &str) -> usize {
    s.width()
}

/// Overwrites a cell: the new symbol and style replace what was drawn before (ratatui's `set_style` only
/// patches, so a dim hatch under a label would leak into it). A painted background is kept.
fn overwrite(cell: &mut Cell, sym: &str, style: Style) {
    cell.set_symbol(sym);
    cell.fg = Color::Reset;
    cell.modifier = Modifier::empty();
    cell.set_style(style);
}

/// Sets one cell when `(x, y)` lies inside `clip` and the buffer.
pub(crate) fn set(buf: &mut Buffer, clip: Rect, x: i32, y: i32, sym: &str, style: Style) {
    if x < clip.x as i32
        || y < clip.y as i32
        || x >= clip.x as i32 + clip.width as i32
        || y >= clip.y as i32 + clip.height as i32
    {
        return;
    }
    if let Some(cell) = buf.cell_mut((x as u16, y as u16)) {
        overwrite(cell, sym, style);
    }
}

/// Writes `s` from `(x, y)` rightwards, clipped to `clip` (cells left of it are skipped, wide characters
/// that would straddle the right edge are dropped). Returns the x after the last written cell.
pub(crate) fn put(buf: &mut Buffer, clip: Rect, x: i32, y: i32, s: &str, style: Style) -> i32 {
    let right = clip.x as i32 + clip.width as i32;
    let mut cx = x;
    if y < clip.y as i32 || y >= clip.y as i32 + clip.height as i32 {
        return cx;
    }
    let mut tmp = [0u8; 4];
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0) as i32;
        if w == 0 {
            continue;
        }
        if cx + w > right {
            break;
        }
        if cx >= clip.x as i32 {
            if let Some(cell) = buf.cell_mut((cx as u16, y as u16)) {
                overwrite(cell, ch.encode_utf8(&mut tmp), style);
            }
            for k in 1..w {
                if let Some(cell) = buf.cell_mut(((cx + k) as u16, y as u16)) {
                    overwrite(cell, "", style);
                }
            }
        }
        cx += w;
    }
    cx
}

/// A one-line muted note for empty data ("nothing to show"), when the area can hold it.
pub(crate) fn note(buf: &mut Buffer, area: Rect, v: &Viz, text: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let s = v.clip(text, area.width as usize);
    put(buf, area, area.x as i32, area.y as i32, &s, v.t("ui.muted"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_means_and_interpolates() {
        assert_eq!(resample(&[1.0, 3.0, 5.0, 7.0], 2), vec![2.0, 6.0]);
        assert_eq!(resample(&[0.0, 10.0], 3), vec![0.0, 5.0, 10.0]);
        assert_eq!(resample(&[4.0], 3), vec![4.0, 4.0, 4.0]);
        assert!(resample(&[], 2).iter().all(|v| v.is_nan()));
        assert!(resample(&[1.0], 0).is_empty());
        let gaps = resample(&[f64::NAN, 2.0, f64::NAN, f64::NAN], 2);
        assert_eq!(gaps[0], 2.0);
        assert!(gaps[1].is_nan());
        // every sample lands in exactly one bucket, whatever the ratio
        let v: Vec<f64> = (0..600).map(|i| i as f64).collect();
        for w in [1usize, 7, 59, 200, 599] {
            let r = resample(&v, w);
            assert_eq!(r.len(), w);
            assert!(r.windows(2).all(|p| p[0] < p[1]));
        }
    }

    #[test]
    fn units_and_clean() {
        assert_eq!(Unit::Bytes.fmt(3.0 * 1024.0 * 1024.0 * 1024.0), "3.0G");
        assert_eq!(Unit::Count.fmt(12_400.0), "12k");
        assert_eq!(Unit::Count.fmt(7.0), "7");
        assert_eq!(Unit::Percent.fmt(61.6), "62%");
        assert_eq!(Unit::Bytes.fmt(f64::NAN), "0B");
        assert_eq!(clean(f64::INFINITY), 0.0);
        assert_eq!(clean(-1.0), 0.0);
    }
}
