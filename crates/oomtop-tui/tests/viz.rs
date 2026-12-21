//! Snapshots of the `viz` widgets at 60/80/120/200 columns in 16-color, `none` and ASCII modes, with data
//! shaped like the recorded machine (site/data/snapshot.json: build daemons, Claude/Codex sessions,
//! Chrome, sd-server), edge cases (empty, one item, zero area, NaN, one huge outlier) and a frame-time
//! check for 300 items / 600 samples.
//!
//! Snapshot format as in `render.rs`: each screen line, then a line of per-cell style letters (`.` =
//! unstyled), legend at the bottom. ASCII snapshots are text only.

use oomtop_config::theme::terminal_theme;
use oomtop_tui::render::{Glyphs, ASCII, UNICODE};
use oomtop_tui::style::{ColorDepth, Palette};
use oomtop_tui::viz::horizon::{self, HorizonOpts};
use oomtop_tui::viz::lifelines::{self, Activity, Lifeline, LifelinesOpts};
use oomtop_tui::viz::matrix::{self, MatrixData, MatrixOpts};
use oomtop_tui::viz::strata::{self, Baseline, Forecast, Series, StrataOpts};
use oomtop_tui::viz::tree_gauge::{self, GaugeRow, TreeGaugeOpts};
use oomtop_tui::viz::treemap::{self, TreemapItem, TreemapOpts};
use oomtop_tui::viz::{Unit, Viz};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use std::collections::BTreeMap;
use std::time::Instant;

const G: f64 = 1024.0 * 1024.0 * 1024.0;
const M: f64 = 1024.0 * 1024.0;
const WIDTHS: [u16; 4] = [60, 80, 120, 200];

#[derive(Clone, Copy)]
enum Mode {
    C16,
    None,
    Ascii,
}

impl Mode {
    fn palette(self) -> Palette {
        let depth = match self {
            Mode::None => ColorDepth::None,
            _ => ColorDepth::Ansi16,
        };
        Palette::new(terminal_theme(), depth, false)
    }
    fn glyphs(self) -> &'static Glyphs {
        match self {
            Mode::Ascii => &ASCII,
            _ => &UNICODE,
        }
    }
}

fn style_name(s: Style) -> String {
    let mut parts = Vec::new();
    if let Some(fg) = s.fg {
        parts.push(format!("fg:{fg:?}"));
    }
    if let Some(bg) = s.bg {
        parts.push(format!("bg:{bg:?}"));
    }
    for (flag, name) in [
        (Modifier::BOLD, "bold"),
        (Modifier::DIM, "dim"),
        (Modifier::ITALIC, "italic"),
        (Modifier::UNDERLINED, "underline"),
        (Modifier::REVERSED, "reverse"),
    ] {
        if s.add_modifier.contains(flag) {
            parts.push(name.to_string());
        }
    }
    parts.join(" ")
}

fn styled(buf: &Buffer) -> String {
    let mut legend: BTreeMap<String, char> = BTreeMap::new();
    let letters: Vec<char> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        .chars()
        .collect();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let (mut text, mut codes, mut skip) = (String::new(), String::new(), 0usize);
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let sym = cell.symbol();
            text.push_str(sym);
            let w = unicode_width::UnicodeWidthStr::width(sym).max(1);
            skip = w - 1;
            let st = Style {
                fg: (cell.fg != Color::Reset).then_some(cell.fg),
                bg: (cell.bg != Color::Reset).then_some(cell.bg),
                add_modifier: cell.modifier,
                ..Style::default()
            };
            let name = style_name(st);
            let code = if name.is_empty() {
                '.'
            } else {
                let n = legend.len();
                *legend.entry(name).or_insert_with(|| letters[n % letters.len()])
            };
            for _ in 0..w {
                codes.push(code);
            }
        }
        out.push_str(text.trim_end());
        out.push('\n');
        out.push_str(codes.trim_end_matches('.'));
        out.push('\n');
    }
    out.push_str("--- legend\n");
    let mut inv: Vec<(char, String)> = legend.into_iter().map(|(k, v)| (v, k)).collect();
    inv.sort();
    for (c, name) in inv {
        out.push_str(&format!("{c} = {name}\n"));
    }
    out
}

fn text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Renders `f` at every width in `mode` and concatenates the dumps.
fn sweep(mode: Mode, height: u16, f: impl Fn(Rect, &mut Buffer, &Viz)) -> String {
    let p = mode.palette();
    let v = Viz::new(&p, mode.glyphs());
    let mut out = String::new();
    for w in WIDTHS {
        let area = Rect::new(0, 0, w, height);
        let mut buf = Buffer::empty(area);
        f(area, &mut buf, &v);
        out.push_str(&format!("=== {w} columns\n"));
        out.push_str(&match mode {
            Mode::Ascii => text(&buf),
            _ => styled(&buf),
        });
    }
    out
}

fn check_invariants(buf: &Buffer) {
    for c in buf.content() {
        assert_eq!(c.bg, Color::Reset, "never paints a background");
        assert!(
            !matches!(
                c.fg,
                Color::Blue | Color::Magenta | Color::LightBlue | Color::LightMagenta
            ),
            "no blue/purple"
        );
    }
}

// ---------------------------------------------------------------------------------------------- data

/// Footprints of the recorded machine (site/data/snapshot.json).
fn machine() -> Vec<(&'static str, f64, &'static str)> {
    vec![
        ("KotlinCompileDaemon", 3_602_812_360.0, "build daemons"),
        ("GradleDaemon", 3_372_044_272.0, "build daemons"),
        ("Claude", 2_248_127_424.0, ""),
        ("ChatGPT", 2_127_943_424.0, ""),
        ("Google Chrome", 2_080_290_432.0, ""),
        ("Codex", 842_258_256.0, "agents"),
        ("Terminal", 475_039_928.0, ""),
        ("Claude Code", 395_677_968.0, "agents"),
        ("Claude Code", 297_404_744.0, "agents"),
        ("Claude Code", 226_952_440.0, "agents"),
        ("Spotlight", 164_908_368.0, ""),
        ("loginwindow", 136_463_560.0, ""),
        ("Finder", 116_507_728.0, ""),
        ("WallpaperImageExtension", 107_479_760.0, ""),
        ("ControlCenter", 73_925_976.0, ""),
        ("MauiAUSP", 57_099_488.0, ""),
        ("mdworker_shared", 50_239_776.0, ""),
        ("Siri", 44_139_912.0, ""),
        ("NotificationCenter", 37_372_624.0, ""),
        ("contactsd", 31_113_960.0, ""),
        ("Dock", 30_033_072.0, ""),
        ("corespotlightd", 28_624_552.0, ""),
    ]
}

fn treemap_items() -> Vec<TreemapItem> {
    machine()
        .into_iter()
        .map(|(label, value, group)| TreemapItem {
            label: label.into(),
            value,
            text: None,
            stale: match label {
                "KotlinCompileDaemon" => 0.9,
                "GradleDaemon" => 0.7,
                "Spotlight" | "Finder" => 0.3,
                _ => 0.0,
            },
            reclaimable: group == "build daemons",
            selected: label == "Google Chrome",
            group: (!group.is_empty()).then(|| group.to_string()),
            parts: Vec::new(),
        })
        .collect()
}

fn lifeline_items() -> Vec<Lifeline> {
    let h = 3600.0;
    let d = 86400.0;
    vec![
        Lifeline {
            label: "GradleDaemon".into(),
            start_ago: 3.0 * d,
            activity: Activity::Intervals(vec![(3.0 * d, 2.9 * d), (1.2 * d, 1.1 * d), (20.0 * h, 19.0 * h)]),
            value: "3.1G".into(),
            status: "idle 19h".into(),
            reclaimable: true,
            ..Default::default()
        },
        Lifeline {
            label: "KotlinCompileDaemon".into(),
            start_ago: 3.0 * d,
            activity: Activity::Intervals(vec![(3.0 * d, 2.95 * d), (20.0 * h, 19.5 * h)]),
            value: "3.4G".into(),
            status: "idle 19h".into(),
            reclaimable: true,
            ..Default::default()
        },
        Lifeline {
            label: "Google Chrome".into(),
            start_ago: 12.0 * d,
            activity: Activity::Bitmap {
                span_s: d,
                bits: vec![
                    true, true, false, false, true, true, true, true, true, true, true, true,
                ],
            },
            value: "1.9G".into(),
            status: "active".into(),
            selected: true,
            ..Default::default()
        },
        Lifeline {
            label: "Claude Code".into(),
            start_ago: 5.0 * h,
            activity: Activity::Intervals(vec![(4.0 * h, 3.0 * h), (40.0 * 60.0, 0.0)]),
            value: "377M".into(),
            status: "working".into(),
            ..Default::default()
        },
        Lifeline {
            label: "Codex".into(),
            start_ago: 26.0 * h,
            activity: Activity::Intervals(vec![(25.0 * h, 24.0 * h), (2.0 * h, 1.5 * h)]),
            value: "803M".into(),
            status: "idle 1h".into(),
            ..Default::default()
        },
        Lifeline {
            label: "sd-server · qwen-image".into(),
            start_ago: 9.0 * h,
            end_ago: Some(2.0 * h),
            activity: Activity::Intervals(vec![(8.0 * h, 7.0 * h), (3.0 * h, 2.0 * h)]),
            value: "0B".into(),
            status: "ended 2h".into(),
            ..Default::default()
        },
        Lifeline {
            label: "Claude Code".into(),
            start_ago: 25.0 * 60.0,
            activity: Activity::Intervals(vec![(25.0 * 60.0, 0.0)]),
            value: "283M".into(),
            status: "working".into(),
            ..Default::default()
        },
    ]
}

fn wave(n: usize, base: f64, amp: f64, period: f64, phase: f64) -> Vec<f64> {
    (0..n)
        .map(|i| base + amp * ((i as f64 / period + phase) * std::f64::consts::TAU).sin())
        .collect()
}

fn strata_series(n: usize) -> Vec<Series> {
    let ramp: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 / n as f64;
            if t < 0.4 {
                0.0
            } else {
                (9.9 * G * ((t - 0.4) / 0.3)).min(9.9 * G)
            }
        })
        .collect();
    let mut s = vec![
        Series {
            label: "KotlinCompileDaemon".into(),
            values: vec![3.4 * G; n],
            reclaimable: true,
            ..Default::default()
        },
        Series {
            label: "GradleDaemon".into(),
            values: vec![3.1 * G; n],
            reclaimable: true,
            ..Default::default()
        },
        Series {
            label: "Claude".into(),
            values: wave(n, 2.1 * G, 0.15 * G, 40.0, 0.0),
            ..Default::default()
        },
        Series {
            label: "Google Chrome".into(),
            values: wave(n, 1.9 * G, 0.4 * G, 25.0, 0.3),
            selected: true,
            ..Default::default()
        },
        Series {
            label: "sd-server".into(),
            values: ramp,
            ..Default::default()
        },
        Series {
            label: "Codex".into(),
            values: wave(n, 0.8 * G, 0.1 * G, 30.0, 0.5),
            ..Default::default()
        },
    ];
    for (k, name) in ["Terminal", "Spotlight", "Finder", "Dock"].iter().enumerate() {
        s.push(Series {
            label: name.to_string(),
            values: wave(n, (400.0 - 80.0 * k as f64) * M, 20.0 * M, 50.0, k as f64 * 0.2),
            ..Default::default()
        });
    }
    s
}

fn strata_opts() -> StrataOpts {
    StrataOpts {
        ceiling: Some(24.0 * G),
        margin: Some(2.0 * G),
        forecast: Some(Forecast {
            totals: vec![22.9 * G, 23.4 * G, 23.9 * G, 24.4 * G, 24.9 * G],
            eta: Some("full ~6 min".into()),
            width: 0.25,
        }),
        brush: Some((80, 110)),
        ..Default::default()
    }
}

fn matrix_data() -> MatrixData {
    let rows = [
        "Claude Code",
        "Codex",
        "Cursor",
        "open-webui",
        "curl",
        "Claude",
        "python3 bench.py",
    ];
    let cols = [
        "sd-server",
        "ollama",
        "llama-server",
        "lm-studio",
        "mcp-fs",
        "mcp-git",
        "vllm",
    ];
    let cells = vec![
        (0, 4, 14.0),
        (0, 5, 9.0),
        (0, 1, 3.0),
        (1, 4, 6.0),
        (1, 1, 1.0),
        (2, 2, 4.0),
        (2, 4, 2.0),
        (3, 1, 220.0),
        (4, 0, 2.0),
        (5, 5, 1.0),
        (5, 4, 3.0),
        (6, 2, 37.0),
        (6, 6, 5.0),
        (6, 3, 1.0),
    ];
    MatrixData {
        rows: rows.iter().map(|s| s.to_string()).collect(),
        cols: cols.iter().map(|s| s.to_string()).collect(),
        cells,
    }
}

fn gauge_rows() -> Vec<GaugeRow> {
    let r = |depth: u8, label: &str, used: f64, limit: Option<f64>| GaugeRow {
        depth,
        label: label.into(),
        used,
        limit,
        ..Default::default()
    };
    let mut rows = vec![
        r(0, "node lima-oomtop", 2.1 * G, Some(3.0 * G)),
        r(1, "kube-system", 410.0 * M, None),
        r(2, "coredns-5d78c", 38.0 * M, Some(170.0 * M)),
        r(1, "studio", 1.5 * G, Some(2.5 * G)),
        r(2, "web-7f9c", 1.24 * G, Some(2.0 * G)),
        r(3, "nginx", 92.0 * M, Some(512.0 * M)),
        r(3, "app", 1.15 * G, Some(1.5 * G)),
        r(2, "worker-0", 300.0 * M, Some(256.0 * M)),
    ];
    rows[4].forecast = Some(1.8 * G);
    rows[4].eta = Some("~4 min".into());
    rows[6].forecast = Some(1.6 * G);
    rows[6].eta = Some("~9 min".into());
    rows[6].selected = true;
    rows[7].eta = Some("over".into());
    rows[7].reclaimable = true;
    rows
}

// ------------------------------------------------------------------------------------------- drawers

fn draw_treemap(area: Rect, buf: &mut Buffer, v: &Viz) {
    treemap::draw(&treemap_items(), area, &TreemapOpts::default(), buf, v);
}

fn draw_lifelines(area: Rect, buf: &mut Buffer, v: &Viz) {
    lifelines::draw(&lifeline_items(), area, &LifelinesOpts::default(), buf, v);
}

fn draw_strata(area: Rect, buf: &mut Buffer, v: &Viz) {
    strata::draw(&strata_series(120), area, &strata_opts(), buf, v);
}

fn draw_horizon(area: Rect, buf: &mut Buffer, v: &Viz) {
    let series: Vec<(&str, Vec<f64>)> = vec![
        ("sd-server", strata_series(120)[4].values.clone()),
        ("Google Chrome", wave(120, 1.9, 0.8, 25.0, 0.3)),
        ("Claude", wave(120, 2.1, 0.15, 40.0, 0.0)),
        ("swap used", (0..120).map(|i| (i as f64 / 30.0).powi(2)).collect()),
        (
            "gaps",
            (0..120)
                .map(|i| {
                    if (40..60).contains(&i) {
                        f64::NAN
                    } else {
                        (i % 17) as f64
                    }
                })
                .collect(),
        ),
    ];
    let lw = 16u16.min(area.width / 3);
    let hw = (area.width - lw).min(48);
    for (k, (label, vals)) in series.iter().enumerate() {
        let y = area.y + k as u16;
        let s = v.fit(label, lw as usize - 1);
        buf.set_string(area.x, y, s, v.t("ui.text"));
        horizon::render(
            vals,
            Rect::new(area.x + lw, y, hw, 1),
            &HorizonOpts::default(),
            buf,
            v,
        );
    }
    let y = area.y + series.len() as u16 + 1;
    if area.height > y - area.y + 2 {
        buf.set_string(
            area.x,
            y,
            v.fit("ridge (3 rows)", lw as usize - 1),
            v.t("ui.muted"),
        );
        horizon::render_ridge(&series[1].1, Rect::new(area.x + lw, y, hw, 3), None, buf, v);
    }
}

fn draw_matrix(area: Rect, buf: &mut Buffer, v: &Viz) {
    let o = MatrixOpts {
        sel: Some((0, 4)),
        ..Default::default()
    };
    matrix::draw(&matrix_data(), area, &o, buf, v);
}

fn draw_gauges(area: Rect, buf: &mut Buffer, v: &Viz) {
    tree_gauge::render(&gauge_rows(), area, &TreeGaugeOpts::default(), buf, v);
}

macro_rules! widget_snapshots {
    ($name:ident, $height:expr, $draw:expr) => {
        mod $name {
            use super::*;
            #[test]
            fn c16() {
                insta::assert_snapshot!(sweep(Mode::C16, $height, $draw));
            }
            #[test]
            fn none() {
                insta::assert_snapshot!(sweep(Mode::None, $height, $draw));
            }
            #[test]
            fn ascii() {
                insta::assert_snapshot!(sweep(Mode::Ascii, $height, $draw));
            }
        }
    };
}

widget_snapshots!(treemap_snap, 16, draw_treemap);
widget_snapshots!(lifelines_snap, 9, draw_lifelines);
widget_snapshots!(strata_snap, 14, draw_strata);
widget_snapshots!(horizon_snap, 9, draw_horizon);
widget_snapshots!(matrix_snap, 11, draw_matrix);
widget_snapshots!(tree_gauge_snap, 9, draw_gauges);

#[test]
fn streamgraph_120() {
    let p = Mode::C16.palette();
    let v = Viz::new(&p, &UNICODE);
    let mut out = String::new();
    for b in [Baseline::Silhouette, Baseline::Wiggle] {
        let area = Rect::new(0, 0, 120, 14);
        let mut buf = Buffer::empty(area);
        let o = StrataOpts {
            baseline: b,
            ..Default::default()
        };
        strata::draw(&strata_series(120), area, &o, &mut buf, &v);
        check_invariants(&buf);
        out.push_str(&format!("=== {b:?}\n{}", text(&buf)));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn edge_cases() {
    let p = Mode::C16.palette();
    let v = Viz::new(&p, &UNICODE);
    let mut out = String::new();
    let mut case = |name: &str, w: u16, h: u16, f: &dyn Fn(Rect, &mut Buffer, &Viz)| {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        f(area, &mut buf, &v);
        out.push_str(&format!("=== {name} ({w}x{h})\n{}", text(&buf)));
    };
    case("treemap empty", 40, 3, &|a, b, v| {
        treemap::draw(&[], a, &TreemapOpts::default(), b, v);
    });
    case("treemap one item", 30, 4, &|a, b, v| {
        let it = TreemapItem {
            label: "sd-server".into(),
            value: 9.9 * G,
            ..Default::default()
        };
        treemap::draw(&[it], a, &TreemapOpts::default(), b, v);
    });
    case("treemap huge outlier", 60, 6, &|a, b, v| {
        let mut items = vec![TreemapItem {
            label: "runaway".into(),
            value: 1e18,
            ..Default::default()
        }];
        items.extend((0..40).map(|i| TreemapItem {
            label: format!("p{i}"),
            value: if i == 3 { f64::NAN } else { 1e6 },
            ..Default::default()
        }));
        treemap::draw(&items, a, &TreemapOpts::default(), b, v);
    });
    case("lifelines empty", 40, 3, &|a, b, v| {
        lifelines::draw(&[], a, &LifelinesOpts::default(), b, v);
    });
    case("lifelines narrow", 24, 4, &|a, b, v| {
        lifelines::draw(&lifeline_items(), a, &LifelinesOpts::default(), b, v);
    });
    case("strata empty", 40, 3, &|a, b, v| {
        strata::draw(&[], a, &StrataOpts::default(), b, v);
    });
    case("strata one sample", 20, 4, &|a, b, v| {
        let s = Series {
            label: "a".into(),
            values: vec![5.0],
            ..Default::default()
        };
        strata::draw(&[s], a, &StrataOpts::default(), b, v);
    });
    case("strata tiny", 10, 2, &|a, b, v| {
        strata::draw(&strata_series(50), a, &strata_opts(), b, v);
    });
    case("horizon empty and NaN", 20, 2, &|a, b, v| {
        horizon::render(&[], Rect::new(0, 0, 20, 1), &HorizonOpts::default(), b, v);
        horizon::render(
            &[f64::NAN, 1.0, f64::INFINITY, 2.0],
            Rect::new(0, 1, 20, 1),
            &HorizonOpts::default(),
            b,
            v,
        );
        let _ = a;
    });
    case("matrix empty", 40, 3, &|a, b, v| {
        matrix::draw(&MatrixData::default(), a, &MatrixOpts::default(), b, v);
    });
    case("matrix crowded", 60, 7, &|a, b, v| {
        let d = MatrixData {
            rows: (0..40).map(|i| format!("client-{i}")).collect(),
            cols: (0..40).map(|i| format!("server-{i}")).collect(),
            cells: (0..40)
                .flat_map(|r| (0..40).map(move |c| (r, c, ((r * c) % 13) as f64)))
                .collect(),
        };
        matrix::draw(&d, a, &MatrixOpts::default(), b, v);
    });
    case("tree_gauge empty", 40, 2, &|a, b, v| {
        tree_gauge::render(&[], a, &TreeGaugeOpts::default(), b, v);
    });
    case("tree_gauge short", 60, 3, &|a, b, v| {
        tree_gauge::render(&gauge_rows(), a, &TreeGaugeOpts::default(), b, v);
    });
    // zero-size areas must not panic
    for (w, h) in [(0, 0), (0, 5), (5, 0), (1, 1)] {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 2));
        treemap::draw(&treemap_items(), area, &TreemapOpts::default(), &mut buf, &v);
        lifelines::draw(&lifeline_items(), area, &LifelinesOpts::default(), &mut buf, &v);
        strata::draw(&strata_series(30), area, &strata_opts(), &mut buf, &v);
        horizon::render(&[1.0, 2.0], area, &HorizonOpts::default(), &mut buf, &v);
        horizon::render_ridge(&[1.0, 2.0], area, None, &mut buf, &v);
        matrix::draw(&matrix_data(), area, &MatrixOpts::default(), &mut buf, &v);
        tree_gauge::render(&gauge_rows(), area, &TreeGaugeOpts::default(), &mut buf, &v);
    }
    insta::assert_snapshot!(out);
}

#[test]
fn styles_follow_the_terminal_theme() {
    let p = Mode::C16.palette();
    let v = Viz::new(&p, &UNICODE);
    for w in WIDTHS {
        let area = Rect::new(0, 0, w, 16);
        let fs: [fn(Rect, &mut Buffer, &Viz); 6] = [
            draw_treemap,
            draw_lifelines,
            draw_strata,
            draw_horizon,
            draw_matrix,
            draw_gauges,
        ];
        for f in fs {
            let mut buf = Buffer::empty(area);
            f(area, &mut buf, &v);
            check_invariants(&buf);
        }
    }
    // without color nothing carries a color at all
    let p = Mode::None.palette();
    let v = Viz::new(&p, &ASCII);
    let area = Rect::new(0, 0, 120, 16);
    let mut buf = Buffer::empty(area);
    draw_strata(area, &mut buf, &v);
    assert!(buf
        .content()
        .iter()
        .all(|c| c.fg == Color::Reset && c.bg == Color::Reset));
    assert!(
        buf.content().iter().all(|c| c.symbol().is_ascii()),
        "ASCII mode is ASCII"
    );
}

/// Layout + draw for 300 items / 600 samples at 200 × 50. The 5 ms budget is asserted in release builds
/// (`cargo test --release -p oomtop-tui --test viz frame_budget -- --nocapture` prints the numbers).
#[test]
fn frame_budget() {
    let p = Mode::C16.palette();
    let v = Viz::new(&p, &UNICODE);
    let area = Rect::new(0, 0, 200, 50);
    let items: Vec<TreemapItem> = (0..300)
        .map(|i| TreemapItem {
            label: format!("process-{i}"),
            value: 1e9 / (i as f64 + 1.0),
            stale: (i % 10) as f64 / 10.0,
            group: (i % 7 == 0).then(|| format!("g{}", i % 3)),
            ..Default::default()
        })
        .collect();
    let series: Vec<Series> = (0..300)
        .map(|k| Series {
            label: format!("s{k}"),
            values: wave(600, 1e8 * (k as f64 + 1.0), 1e7, 50.0, k as f64 * 0.1),
            ..Default::default()
        })
        .collect();
    let lives: Vec<Lifeline> = (0..300)
        .map(|k| Lifeline {
            label: format!("item-{k}"),
            start_ago: 600.0 * k as f64,
            activity: Activity::Bitmap {
                span_s: 86400.0,
                bits: (0..600).map(|i| (i + k) % 7 < 2).collect(),
            },
            value: "1.0G".into(),
            status: "idle 3h".into(),
            ..Default::default()
        })
        .collect();
    let md = MatrixData {
        rows: (0..300).map(|i| format!("c{i}")).collect(),
        cols: (0..300).map(|i| format!("s{i}")).collect(),
        cells: (0..300)
            .flat_map(|r| (0..10).map(move |c| (r, (r * 7 + c) % 300, (c + 1) as f64)))
            .collect(),
    };
    let gauges: Vec<GaugeRow> = (0..300)
        .map(|i| GaugeRow {
            depth: (i % 4) as u8,
            label: format!("node-{i}"),
            used: 1e8 * (i % 9) as f64,
            limit: Some(1e9),
            forecast: Some(1.1e9),
            eta: Some("~4 min".into()),
            ..Default::default()
        })
        .collect();
    let time = |name: &str, f: &mut dyn FnMut(&mut Buffer)| -> f64 {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let mut buf = Buffer::empty(area);
            let t = Instant::now();
            f(&mut buf);
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        println!("{name:<12} {best:7.3} ms");
        best
    };
    let times = [
        time("treemap", &mut |b| {
            treemap::draw(&items, area, &TreemapOpts::default(), b, &v);
        }),
        time("strata", &mut |b| {
            strata::draw(&series, area, &strata_opts(), b, &v);
        }),
        time("lifelines", &mut |b| {
            lifelines::draw(&lives, area, &LifelinesOpts::default(), b, &v);
        }),
        time("horizon x50", &mut |b| {
            for (k, s) in series.iter().take(50).enumerate() {
                horizon::render(
                    &s.values,
                    Rect::new(0, k as u16, 200, 1),
                    &HorizonOpts::default(),
                    b,
                    &v,
                );
            }
        }),
        time("matrix", &mut |b| {
            matrix::draw(&md, area, &MatrixOpts::default(), b, &v);
        }),
        time("tree_gauge", &mut |b| {
            tree_gauge::render(&gauges, area, &TreeGaugeOpts::default(), b, &v);
        }),
    ];
    if !cfg!(debug_assertions) {
        for t in times {
            assert!(t < 5.0, "{t} ms over the 5 ms frame budget");
        }
    }
    let _ = Unit::Bytes;
}
