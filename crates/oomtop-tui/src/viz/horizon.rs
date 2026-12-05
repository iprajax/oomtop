//! One-cell-high horizon chart (Heer, Kong, Agrawala; Reijner's "horizon graph") for an inline history
//! column, plus an optional 2–3 row ridgeline.
//!
//! The value range `0..=max` is cut into two bands. The first band is drawn as lower eighth blocks in the
//! muted token; values above it fold back to the bottom of the cell and are drawn, over the first band, in
//! the stronger `chart.spark.peak` token. Without color the two bands stay apart by attribute (dim vs
//! bold); [`HorizonOpts::mark_upper`] adds a glyph texture for terminals that drop attributes too.
//!
//! [`bands`] is the pure part (resampling + banding); [`render`] draws one row.

use super::{clean, resample, set, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// One cell of a horizon chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HorizonCell {
    /// 0 = no data (gap), 1 = first band, 2 = second band (the value is above `max / 2`).
    pub band: u8,
    /// Eighths filled inside the band, 0..=8 (0 with band 1 = a zero value).
    pub level: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HorizonOpts {
    /// Top of the scale; `None` uses the series maximum. Values above it clamp to a full second band.
    pub max: Option<f64>,
    /// A full second band is always drawn as the shade `▓` / `#` (a texture, not only a style). Set this to
    /// texture every second-band cell with `▒` / `:` as well, for terminals that drop dim and bold.
    pub mark_upper: bool,
}

/// Bands a series into `width` cells (resampled: bucket means when longer, interpolated when shorter).
/// NaN samples are gaps (band 0); negative values count as zero.
pub fn bands(values: &[f64], width: usize, max: Option<f64>) -> Vec<HorizonCell> {
    let pts = resample(values, width);
    let top = match max {
        Some(m) if m.is_finite() && m > 0.0 => m,
        _ => pts
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .map(clean)
            .fold(0.0, f64::max),
    };
    let half = top / 2.0;
    pts.into_iter()
        .map(|v| {
            if !v.is_finite() {
                return HorizonCell::default();
            }
            let v = clean(v);
            if half <= 0.0 {
                return HorizonCell { band: 1, level: 0 };
            }
            if v <= half {
                HorizonCell {
                    band: 1,
                    level: eighths(v / half),
                }
            } else {
                HorizonCell {
                    band: 2,
                    level: eighths((v - half) / half).max(1),
                }
            }
        })
        .collect()
}

/// `f` in 0..=1 → 0..=8 eighths; anything above zero shows at least one eighth.
fn eighths(f: f64) -> u8 {
    let f = f.clamp(0.0, 1.0);
    if f <= 0.0 {
        0
    } else {
        ((f * 8.0).round() as u8).clamp(1, 8)
    }
}

/// Draws the horizon chart on the first row of `area`.
pub fn render(values: &[f64], area: Rect, opts: &HorizonOpts, buf: &mut Buffer, v: &Viz) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let cells = bands(values, area.width as usize, opts.max);
    let (low, high) = (v.t("ui.muted"), v.t("chart.spark.peak"));
    let y = area.y as i32;
    for (i, c) in cells.iter().enumerate() {
        let x = area.x as i32 + i as i32;
        match c.band {
            0 => {}
            1 if c.level == 0 => set(buf, area, x, y, if v.ascii() { "_" } else { " " }, low),
            1 => set(buf, area, x, y, v.eighth(c.level as usize), low),
            _ => {
                let sym = if c.level >= 8 {
                    // a texture for the full second band: ▓, or # in ASCII (its shade ramp's "=" would
                    // read as lower than the first band's full "#")
                    if v.ascii() {
                        "#"
                    } else {
                        v.shade(3)
                    }
                } else if opts.mark_upper {
                    v.shade(2)
                } else {
                    v.eighth(c.level as usize)
                };
                set(buf, area, x, y, sym, high);
            }
        }
    }
}

/// The same cells as [`render`], as styled text (for table rows built from lines). Exactly `width` cells.
pub fn spans(values: &[f64], width: usize, opts: &HorizonOpts, v: &Viz) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
    let cells = bands(values, width, opts.max);
    let (low, high) = (v.t("ui.muted"), v.t("chart.spark.peak"));
    let mut out: Vec<Span<'static>> = Vec::with_capacity(cells.len());
    for c in cells {
        let (sym, style) = match c.band {
            0 => (" ", ratatui::style::Style::default()),
            1 if c.level == 0 => (if v.ascii() { "_" } else { " " }, low),
            1 => (v.eighth(c.level as usize), low),
            _ => {
                let sym = if c.level >= 8 {
                    if v.ascii() {
                        "#"
                    } else {
                        v.shade(3)
                    }
                } else if opts.mark_upper {
                    v.shade(2)
                } else {
                    v.eighth(c.level as usize)
                };
                (sym, high)
            }
        };
        // Merge runs of the same style into one span.
        match out.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(sym),
            _ => out.push(Span::styled(sym.to_string(), style)),
        }
    }
    out
}

/// Ridgeline variant: a plain area chart `area.height` rows high (eighth-block resolution on the top
/// edge), scaled to `max` (or the series maximum).
pub fn render_ridge(values: &[f64], area: Rect, max: Option<f64>, buf: &mut Buffer, v: &Viz) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let pts = resample(values, area.width as usize);
    let top = match max {
        Some(m) if m.is_finite() && m > 0.0 => m,
        _ => pts.iter().copied().filter(|x| x.is_finite()).fold(0.0, f64::max),
    };
    let rows = area.height as usize;
    let style = v.t("chart.spark");
    for (i, p) in pts.iter().enumerate() {
        if !p.is_finite() || top <= 0.0 {
            continue;
        }
        let e = ((clean(*p) / top).clamp(0.0, 1.0) * (rows * 8) as f64).round() as usize;
        let x = area.x as i32 + i as i32;
        for r in 0..rows {
            let fill = e.saturating_sub(r * 8).min(8);
            if fill == 0 {
                break;
            }
            let y = area.y as i32 + (rows - 1 - r) as i32;
            set(buf, area, x, y, v.eighth(fill), style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_draw_the_same_cells_as_render() {
        use crate::render::UNICODE;
        use crate::style::{ColorDepth, Palette};
        let p = Palette::new(oomtop_config::theme::terminal_theme(), ColorDepth::Ansi16, false);
        let v = Viz::new(&p, &UNICODE);
        let vals = [0.0, 1.0, 3.0, 5.0, 8.0, 10.0, f64::NAN, 4.0];
        let opts = HorizonOpts::default();
        let area = Rect::new(0, 0, 8, 1);
        let mut buf = Buffer::empty(area);
        render(&vals, area, &opts, &mut buf, &v);
        let from_spans: Vec<(String, ratatui::style::Style)> = spans(&vals, 8, &opts, &v)
            .into_iter()
            .flat_map(|s| {
                let st = s.style;
                s.content
                    .chars()
                    .map(move |ch| (ch.to_string(), st))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(from_spans.len(), 8);
        for (x, (sym, st)) in from_spans.iter().enumerate() {
            let cell = &buf[(x as u16, 0)];
            assert_eq!(cell.symbol(), sym, "cell {x}");
            if sym != " " {
                assert_eq!(cell.fg, st.fg.unwrap_or(ratatui::style::Color::Reset), "cell {x}");
            }
        }
    }

    #[test]
    fn banding() {
        let c = bands(&[0.0, 2.5, 5.0, 7.5, 10.0, f64::NAN, -3.0, 99.0], 8, Some(10.0));
        assert_eq!(c[0], HorizonCell { band: 1, level: 0 });
        assert_eq!(c[1], HorizonCell { band: 1, level: 4 });
        assert_eq!(c[2], HorizonCell { band: 1, level: 8 });
        assert_eq!(c[3], HorizonCell { band: 2, level: 4 });
        assert_eq!(c[4], HorizonCell { band: 2, level: 8 });
        assert_eq!(c[5].band, 0, "NaN is a gap");
        assert_eq!(c[6], HorizonCell { band: 1, level: 0 }, "negative counts as zero");
        assert_eq!(c[7], HorizonCell { band: 2, level: 8 }, "clamped");
        // a tiny positive value still shows
        assert_eq!(bands(&[0.001], 1, Some(10.0))[0].level, 1);
        // auto max: the largest value fills the second band
        let a = bands(&[1.0, 4.0], 2, None);
        assert_eq!(a[1], HorizonCell { band: 2, level: 8 });
        assert_eq!(a[0], HorizonCell { band: 1, level: 4 });
        // all zero / empty / zero width
        assert!(bands(&[0.0, 0.0], 3, None)
            .iter()
            .all(|c| c.band == 1 && c.level == 0));
        assert!(bands(&[], 4, None).iter().all(|c| c.band == 0));
        assert!(bands(&[1.0], 0, None).is_empty());
        // resampling to any width
        let long: Vec<f64> = (0..600).map(|i| i as f64).collect();
        assert_eq!(bands(&long, 37, None).len(), 37);
    }
}
