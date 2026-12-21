//! Render snapshots (UX §8, CLAUDE.md "snapshot tests at 60/80/120/200 columns and in 16-color + none modes")
//! plus rendering invariants: the `terminal` theme never paints a background, no blue/purple, `none` mode has
//! no colors at all, no emoji, and the UX layer stays within its frame budget on a 700-process snapshot.
//!
//! Snapshot format: each screen line, followed by a style line where every cell carries a letter for its style
//! (`.` = unstyled); the legend at the bottom maps letters to styles. That keeps colors and attributes
//! reviewable in plain text.

use oomtop_config::keymap::{preset, Keymap};
use oomtop_config::theme::terminal_theme;
use oomtop_config::Config;
use oomtop_core::history::History;
use oomtop_tui::app::{App, RowKey};
use oomtop_tui::fixtures;
use oomtop_tui::render::{draw_with, Glyphs, ASCII, UNICODE};
use oomtop_tui::style::{ColorDepth, Palette};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::Terminal;
use std::collections::BTreeMap;

fn km() -> Keymap {
    preset("default").unwrap()
}

fn app_for(s: oomtop_core::Snapshot, w: u16, h: u16) -> App {
    let mut app = App::new(&Config::default());
    app.set_protect(fixtures::protect());
    app.area = Rect::new(0, 0, w, h);
    let hist = fixtures::history_for(&s, 30);
    app.update(s, &hist);
    app
}

fn press(app: &mut App, keys: &[&str]) {
    let k = km();
    for key in keys {
        let _ = app.on_key(key, &k);
    }
}

fn render(app: &App, w: u16, h: u16, depth: ColorDepth, g: &Glyphs) -> Buffer {
    let p = Palette::new(terminal_theme(), depth, false);
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| draw_with(f, app, &p, g, oomtop_config::model::Borders::Rounded))
        .unwrap();
    t.backend().buffer().clone()
}

fn style_name(s: Style) -> String {
    let mut parts = Vec::new();
    if let Some(fg) = s.fg {
        parts.push(format!("fg:{fg:?}"));
    }
    if let Some(bg) = s.bg {
        parts.push(format!("bg:{bg:?}"));
    }
    let m = s.add_modifier;
    for (flag, name) in [
        (Modifier::BOLD, "bold"),
        (Modifier::DIM, "dim"),
        (Modifier::ITALIC, "italic"),
        (Modifier::UNDERLINED, "underline"),
        (Modifier::REVERSED, "reverse"),
    ] {
        if m.contains(flag) {
            parts.push(name.to_string());
        }
    }
    parts.join(" ")
}

/// Text grid + per-cell style letters + legend.
fn styled(buf: &Buffer) -> String {
    let mut legend: BTreeMap<String, char> = BTreeMap::new();
    let letters: Vec<char> = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        .chars()
        .collect();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut text = String::new();
        let mut codes = String::new();
        let mut skip = 0usize;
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
            let st = Style::default()
                .fg(cell.fg)
                .bg(cell.bg)
                .add_modifier(cell.modifier);
            let st = Style {
                fg: (cell.fg != Color::Reset).then_some(cell.fg),
                bg: (cell.bg != Color::Reset).then_some(cell.bg),
                ..st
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
        let trimmed = codes.trim_end_matches('.');
        out.push_str(&format!("{trimmed}\n"));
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
        let mut line = String::new();
        for x in 0..buf.area.width {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Code points with a default emoji presentation (their width varies between terminals, UX §8).
fn is_emoji(ch: char) -> bool {
    let c = ch as u32;
    (0x1F000..=0x1FAFF).contains(&c)
        || [
            0x231A, 0x231B, 0x23E9, 0x23EA, 0x23EB, 0x23EC, 0x23F0, 0x23F3, 0x25FD, 0x25FE, 0x2614, 0x2615,
            0x267F, 0x2693, 0x26A1, 0x26AA, 0x26AB, 0x26BD, 0x26BE, 0x26C4, 0x26C5, 0x26CE, 0x26D4, 0x26EA,
            0x26F2, 0x26F3, 0x26F5, 0x26FA, 0x26FD, 0x2705, 0x270A, 0x270B, 0x2728, 0x274C, 0x274E, 0x2753,
            0x2754, 0x2755, 0x2757, 0x2795, 0x2796, 0x2797, 0x27B0, 0x27BF, 0x2B1B, 0x2B1C, 0x2B50, 0x2B55,
        ]
        .contains(&c)
        || (0x2648..=0x2653).contains(&c)
        || c == 0xFE0F
}

/// Invariants that hold for every frame.
fn check_invariants(buf: &Buffer, depth: ColorDepth) {
    for cell in buf.content() {
        assert!(
            cell.bg == Color::Reset,
            "terminal theme must never paint a background: {:?} at {:?}",
            cell.bg,
            cell.symbol()
        );
        assert!(
            !matches!(
                cell.fg,
                Color::Blue | Color::Magenta | Color::LightBlue | Color::LightMagenta
            ),
            "no blue/purple defaults: {:?} on {:?}",
            cell.fg,
            cell.symbol()
        );
        if depth == ColorDepth::None {
            assert_eq!(
                cell.fg,
                Color::Reset,
                "none mode has no colors: {:?}",
                cell.symbol()
            );
        }
        for ch in cell.symbol().chars() {
            assert!(!is_emoji(ch), "no emoji: {ch:?}");
            assert!(!ch.is_control(), "control character in a cell: {ch:?}");
        }
    }
}

fn snap(name: &str, app: &App, w: u16, h: u16, depth: ColorDepth, g: &Glyphs) {
    let buf = render(app, w, h, depth, g);
    check_invariants(&buf, depth);
    insta::assert_snapshot!(name, styled(&buf));
}

fn size_for(w: u16) -> u16 {
    match w {
        60 => 24,
        80 => 30,
        120 => 36,
        _ => 50,
    }
}

#[test]
fn home_at_all_widths_in_16_color_and_none() {
    for w in [60u16, 80, 120, 200] {
        let h = size_for(w);
        for (depth, tag) in [(ColorDepth::Ansi16, "16"), (ColorDepth::None, "none")] {
            let app = app_for(fixtures::motivating(), w, h);
            snap(&format!("home_{w}_{tag}"), &app, w, h, depth, &UNICODE);
        }
    }
}

#[test]
fn home_ascii_60() {
    let mut app = app_for(fixtures::motivating(), 60, 24);
    app.ascii = true;
    snap("home_60_ascii", &app, 60, 24, ColorDepth::None, &ASCII);
    let t = text(&render(&app, 60, 24, ColorDepth::None, &ASCII));
    assert!(t.is_ascii(), "--ascii renders ASCII only:\n{t}");
}

#[test]
fn calm_machine_80() {
    let app = app_for(fixtures::calm(), 80, 30);
    assert!(app.headline.text.starts_with("All good"), "{}", app.headline.text);
    snap("calm_80_16", &app, 80, 30, ColorDepth::Ansi16, &UNICODE);
}

/// Throttle mode moves thermals up (accelerator/power row right under the headline) and changes the headline.
#[test]
fn throttle_mode_wide() {
    let mut s = fixtures::calm();
    s.thermal.pressure = oomtop_core::Measured::exact(oomtop_core::ThermalPressure::Heavy, "notify");
    s.thermal.throttle_factor = oomtop_core::Measured::exact(0.45, "ioreport");
    let app = app_for(s, 160, 36);
    assert_eq!(app.mode, oomtop_core::modes::Mode::Throttle);
    assert!(
        app.headline.text.starts_with("Running at 45% speed"),
        "{}",
        app.headline.text
    );
    let t = text(&render(&app, 160, 36, ColorDepth::Ansi16, &UNICODE));
    let lines: Vec<&str> = t.lines().collect();
    // Meter block first (htop), then the headline, then — in Throttle mode — the accelerator/power row.
    let head = lines
        .iter()
        .position(|l| l.contains("Running at 45% speed"))
        .expect(&t);
    assert!(
        lines[head + 1].trim_start().starts_with("GPU "),
        "accelerators row moved up under the headline:\n{t}"
    );
    snap("throttle_160_16", &app, 160, 36, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn views_at_80_and_120() {
    for w in [80u16, 120] {
        let h = size_for(w);
        for (key, name) in [
            ("2", "processes"),
            ("3", "models"),
            ("4", "sandboxes"),
            ("5", "reclaim"),
        ] {
            let mut app = app_for(fixtures::motivating(), w, h);
            press(&mut app, &[key]);
            snap(
                &format!("{name}_{w}_16"),
                &app,
                w,
                h,
                ColorDepth::Ansi16,
                &UNICODE,
            );
        }
    }
}

fn timeline_app(w: u16, h: u16) -> App {
    let mut app = app_for(fixtures::motivating(), w, h);
    let mut hist = fixtures::history_for(&fixtures::motivating(), 30);
    for i in 1..=40u64 {
        let mut s = fixtures::motivating();
        s.taken_at_ms += i * 2000;
        let grow = (i * 30) << 20;
        s.memory.swap_used.value = Some((5u64 << 30) + grow);
        s.memory.available.value = s.memory.available.value.map(|v| v.saturating_sub(grow / 2));
        if i < 20 {
            s.groups.retain(|g| g.id != "daemon:kotlin");
        }
        hist.push_snapshot(&s);
        app.update(s, &hist);
    }
    app
}

#[test]
fn timeline_live_and_scrubbed() {
    let mut app = timeline_app(120, 36);
    press(&mut app, &["6"]);
    assert!(app
        .timeline
        .markers
        .iter()
        .any(|m| m.text == "KotlinCompileDaemon started"));
    assert!(app.timeline.markers.iter().any(|m| m.text.starts_with("swap +")));
    snap("timeline_120_live", &app, 120, 36, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["pageup"]);
    assert_eq!(app.timeline.scrub, Some(10));
    snap(
        "timeline_120_scrubbed",
        &app,
        120,
        36,
        ColorDepth::Ansi16,
        &UNICODE,
    );
    // ranked list as it was: Kotlin had not started yet 30 frames ago
    assert!(!app
        .rows
        .iter()
        .any(|r| r.key == RowKey::Past("daemon:kotlin".into())));
}

#[test]
fn overlays_and_modes() {
    let w = 120;
    let h = 36;
    let base = || app_for(fixtures::motivating(), w, h);
    let mut app = base();
    press(&mut app, &["?"]);
    snap("help_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    let mut app = base();
    let i = app
        .rows
        .iter()
        .position(|r| r.key == RowKey::Group("daemon:gradle".into()))
        .unwrap();
    for _ in 0..i {
        press(&mut app, &["j"]);
    }
    press(&mut app, &["i"]);
    snap("why_rank_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["esc", "x"]);
    snap("confirm_inline_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["n", "w"]);
    snap("focus_gradle_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["w", "c", "k", "c"]);
    snap("compare_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    let mut app = base();
    press(&mut app, &[":", "w", "h", "y", "enter"]);
    snap("why_slow_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    let mut app = base();
    press(&mut app, &[":"]);
    for ch in "headroom 13G".chars() {
        let k = if ch == ' ' {
            "space".to_string()
        } else {
            ch.to_string()
        };
        press(&mut app, &[&k]);
    }
    press(&mut app, &["enter"]);
    snap("headroom_answer_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    let mut app = base();
    press(&mut app, &["ctrl-k", "c", "l"]);
    snap("palette_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    let mut app = base();
    press(
        &mut app,
        &["/", "k", "i", "n", "d", ":", "d", "a", "e", "m", "o", "n"],
    );
    snap("filter_typing_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn details_overlay_in_standard_layout() {
    let mut app = app_for(fixtures::motivating(), 80, 30);
    press(&mut app, &["enter", "enter"]);
    assert_eq!(app.overlay, Some(oomtop_tui::app::Overlay::Details));
    snap("details_overlay_80", &app, 80, 30, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn expanded_members_wide() {
    let mut app = app_for(fixtures::motivating(), 200, 50);
    let i = app
        .rows
        .iter()
        .position(|r| r.key == RowKey::Group("app:google-chrome".into()))
        .unwrap();
    for _ in 0..i {
        press(&mut app, &["j"]);
    }
    press(&mut app, &["enter", "p"]);
    snap("expanded_pinned_200", &app, 200, 50, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn settings_screen() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("config.toml"),
        "# mine\n[appearance]\ndensity = \"compact\"\n[general]\nrefresh_ms = 3000\n",
    )
    .unwrap();
    let opts = oomtop_config::LoadOptions {
        config_dir: Some(d.path().to_path_buf()),
        system_dir: Some(std::path::PathBuf::new()),
        hostname: Some("air".into()),
        env: Some(vec![]),
        ..Default::default()
    };
    let loaded = oomtop_config::load_layered(&opts);
    let paths = oomtop_config::paths::ConfigPaths::new(std::path::Path::new("/home/me/.config/oomtop"));
    let mut model = oomtop_tui::settings_model(&loaded, &[], &paths, &paths.config_toml, "air");
    // the temp dir path must not leak into the golden
    for r in model.rows.iter_mut() {
        r.also_in.clear();
    }
    for w in [80u16, 140] {
        let h = 32;
        let mut app = app_for(fixtures::motivating(), w, h);
        app.show_settings(model.clone());
        let theme_row = app
            .settings
            .as_ref()
            .unwrap()
            .model
            .rows
            .iter()
            .position(|r| r.key == "appearance.theme")
            .unwrap();
        app.settings.as_mut().unwrap().selected = theme_row;
        press(&mut app, &["right"]);
        snap(&format!("settings_{w}"), &app, w, h, ColorDepth::Ansi16, &UNICODE);
    }
}

#[test]
fn every_width_from_60_to_300_renders_without_overflow() {
    let app = app_for(fixtures::motivating(), 60, 24);
    for w in (60u16..=300).step_by(7) {
        let mut a = app_for(fixtures::motivating(), w, 30);
        a.area = Rect::new(0, 0, w, 30);
        let buf = render(&a, w, 30, ColorDepth::Ansi16, &UNICODE);
        check_invariants(&buf, ColorDepth::Ansi16);
        let t = text(&buf);
        assert!(t.contains("oomtop"), "{w}");
        assert!(t.lines().count() == 30);
    }
    // tiny windows degrade to a message instead of panicking
    let buf = render(&app, 15, 4, ColorDepth::None, &UNICODE);
    assert!(text(&buf).contains("too small"));
}

/// UX §8 "units always shown": at standard widths the Models / Sandboxes tables drop whole low-priority
/// columns (endpoint, KV, device, runtime …) instead of clipping a value mid-number; MEM / HOST always stay.
#[test]
fn models_and_sandboxes_drop_whole_columns_never_clip_values() {
    let clipped = |tok: &str| {
        tok.starts_with(|c: char| c.is_ascii_digit()) && (tok.ends_with('.') || tok.ends_with('…'))
    };
    for w in (80u16..=139).step_by(3) {
        let h = size_for(w);
        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["3"]);
        let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
        let header = t
            .lines()
            .find(|l| l.contains("KIND") && l.contains("MODELS"))
            .unwrap_or_else(|| panic!("{w}: no models header\n{t}"));
        assert!(header.trim_end().ends_with("MEM"), "{w}: {header}");
        let row = t.lines().find(|l| l.contains("sdcpp")).unwrap();
        let last = row.split_whitespace().last().unwrap();
        assert!(
            last.ends_with('G') || last.ends_with('M') || last == "n/a",
            "{w}: {row}"
        );
        assert!(!row.split_whitespace().any(clipped), "{w}: {row}");

        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["4"]);
        let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
        let header = t
            .lines()
            .find(|l| l.contains("LABEL") && l.contains("HOST"))
            .unwrap_or_else(|| panic!("{w}: no sandboxes header\n{t}"));
        assert!(
            header.contains("GUEST") && header.contains("STARTED BY"),
            "{w}: {header}"
        );
        for row in t.lines().filter(|l| l.contains("vm") || l.contains("container")) {
            assert!(!row.split_whitespace().any(clipped), "{w}: {row}");
        }
    }
}

/// UX acceptance #6: with NO_COLOR at 80 columns every state is still distinguishable (glyph + word).
#[test]
fn no_color_states_are_distinguishable() {
    let app = app_for(fixtures::motivating(), 80, 30);
    let t = text(&render(&app, 80, 30, ColorDepth::None, &UNICODE));
    for needle in [
        "▲ Pressure",
        "▸",
        "idle 3h40m",
        "● reclaimable",
        "orphan",
        "≥1.5G",
        "protected",
    ] {
        assert!(t.contains(needle), "missing {needle:?} in:\n{t}");
    }
}

/// SPEC §14: UX layer ≤ 5 ms per frame (update = query + ranking; draw = layout + render) on ~700 processes.
#[test]
fn render_budget_700_processes() {
    let s = fixtures::large(700);
    let hist = fixtures::history_for(&s, 300);
    let mut app = App::new(&Config::default());
    app.set_protect(fixtures::protect());
    app.area = Rect::new(0, 0, 200, 50);
    app.update(s.clone(), &hist);
    let p = Palette::new(terminal_theme(), ColorDepth::Ansi16, false);
    let mut t = Terminal::new(TestBackend::new(200, 50)).unwrap();
    let n = 40u32;
    let mut update_total = std::time::Duration::ZERO;
    let mut draw_total = std::time::Duration::ZERO;
    for i in 0..n {
        let mut snap = s.clone();
        snap.taken_at_ms += (i as u64 + 1) * 2000;
        let t0 = std::time::Instant::now();
        app.update(snap, &hist);
        update_total += t0.elapsed();
        let t1 = std::time::Instant::now();
        t.draw(|f| draw_with(f, &app, &p, &UNICODE, oomtop_config::model::Borders::Rounded))
            .unwrap();
        draw_total += t1.elapsed();
    }
    // processes view (700 rows sorted) too
    press(&mut app, &["2"]);
    let t2 = std::time::Instant::now();
    for _ in 0..n {
        t.draw(|f| draw_with(f, &app, &p, &UNICODE, oomtop_config::model::Borders::Rounded))
            .unwrap();
    }
    let proc_draw = t2.elapsed() / n;
    // a named layout with custom expression columns and a split (UX §12.6)
    press(&mut app, &["1"]);
    app.set_layout(Some(llm_dev()));
    let t3 = std::time::Instant::now();
    for _ in 0..n {
        t.draw(|f| draw_with(f, &app, &p, &UNICODE, oomtop_config::model::Borders::Rounded))
            .unwrap();
    }
    let layout_draw = t3.elapsed() / n;
    let upd = update_total / n;
    let drw = draw_total / n;
    eprintln!(
        "700 processes, {} groups, 300 history points: update {:?}/refresh, draw {:?}/frame (home), {:?}/frame (processes), {:?}/frame (llm-dev layout){}",
        app.snapshot.groups.len(),
        upd,
        drw,
        proc_draw,
        layout_draw,
        if cfg!(debug_assertions) { " [debug build]" } else { " [release build]" }
    );
    let budget = if cfg!(debug_assertions) {
        std::time::Duration::from_millis(60)
    } else {
        std::time::Duration::from_millis(5)
    };
    assert!(drw < budget, "home draw {drw:?} ≥ {budget:?}");
    assert!(proc_draw < budget, "processes draw {proc_draw:?} ≥ {budget:?}");
    assert!(layout_draw < budget, "layout draw {layout_draw:?} ≥ {budget:?}");
    assert!(upd + drw < budget * 2, "update+draw {:?}", upd + drw);
}

#[test]
fn vim_chord_g_g() {
    let mut app = app_for(fixtures::motivating(), 120, 36);
    let vim = preset("vim").unwrap();
    for k in ["j", "j", "j"] {
        app.on_key(k, &vim);
    }
    assert_eq!(app.selected, 3);
    app.on_key("g", &vim);
    assert_eq!(app.selected, 3, "g alone waits for the chord");
    assert!(app.pending_chord.is_some());
    app.on_key("g", &vim);
    assert_eq!(app.selected, 0);
    app.on_key("G", &vim);
    assert_eq!(app.selected, app.rows.len() - 1);
    // unfinished chord + other key → dropped
    app.on_key("g", &vim);
    app.on_key("x", &vim);
    assert!(app.confirm.is_none() && app.pending_chord.is_none());
    let _ = History::default();
}

const LLM_DEV: &str = r#"
name = "llm-dev"
[wide]
rows = ["header", "your-things", { split = ["ranked:65%", "details:35%"] }]
[standard]
rows = ["headline", "cards", "ranked", "timeline"]
[columns.groups]
show  = ["name", "footprint", "gpu", "trend", "state", "mem_share", "because"]
width = { name = "flex", footprint = 9, gpu = 8, trend = 12 }
sort  = "footprint"
[columns.processes]
show = ["pid", "name", "footprint", "cpu", "cmdline"]
[[columns.custom]]
id = "mem_share"
title = "MEM%"
expr = "footprint / host.mem.total * 100"
format = "{:.0}%"
"#;

fn llm_dev() -> oomtop_tui::columns::ActiveLayout {
    let l = oomtop_config::layout::parse_layout(LLM_DEV, std::path::Path::new("llm-dev.toml")).unwrap();
    oomtop_tui::columns::ActiveLayout::new(l).unwrap()
}

/// UX §12.6: a named layout drives the Home slots (split ranked/details in wide, headline-only header and a
/// timeline slot in standard), the group/process columns and their titles, and custom expression columns.
#[test]
fn custom_layout_wide_and_standard() {
    let mut app = app_for(fixtures::motivating(), 160, 40);
    app.set_layout(Some(llm_dev()));
    let t = text(&render(&app, 160, 40, ColorDepth::Ansi16, &UNICODE));
    assert!(t.contains("MEM%"), "custom column title:\n{t}");
    assert!(t.contains("41%"), "sd-server share of RAM:\n{t}");
    assert!(t.contains("─ Details"), "details in the split:\n{t}");
    let ranked_line = t.lines().find(|l| l.contains("─ Ranked")).unwrap();
    assert!(ranked_line.contains("─ Details"), "side by side:\n{ranked_line}");
    snap("layout_llm_dev_160", &app, 160, 40, ColorDepth::Ansi16, &UNICODE);

    let mut app = app_for(fixtures::motivating(), 100, 30);
    app.set_layout(Some(llm_dev()));
    let t = text(&render(&app, 100, 30, ColorDepth::None, &UNICODE));
    assert!(!t.contains(" MEM ▕"), "standard rows have no meters:\n{t}");
    assert!(t.contains("Tight on memory"), "headline kept:\n{t}");
    assert!(
        t.contains("─ Timeline") && t.contains("AVAIL"),
        "timeline slot:\n{t}"
    );
    snap(
        "layout_llm_dev_100_none",
        &app,
        100,
        30,
        ColorDepth::None,
        &UNICODE,
    );

    // processes view with custom columns: command lines are redacted on screen
    let mut s = fixtures::motivating();
    if let Some(p) = s.processes.iter_mut().find(|p| p.id.pid == 4242) {
        p.cmdline.push("--api-key=sk-live-123456".into());
    }
    let mut app = app_for(s, 120, 30);
    app.set_layout(Some(llm_dev()));
    press(&mut app, &["2"]);
    let t = text(&render(&app, 120, 30, ColorDepth::Ansi16, &UNICODE));
    assert!(t.contains("CMDLINE"), "{t}");
    assert!(!t.contains("sk-live-123456"), "secrets never on screen:\n{t}");
}

/// `--ascii` guarantees an ASCII-only screen, the settings screen included.
#[test]
fn ascii_settings_screen_is_ascii_only() {
    let d = tempfile::tempdir().unwrap();
    let opts = oomtop_config::LoadOptions {
        config_dir: Some(d.path().to_path_buf()),
        system_dir: Some(std::path::PathBuf::new()),
        hostname: Some("air".into()),
        env: Some(vec![]),
        ..Default::default()
    };
    let loaded = oomtop_config::load_layered(&opts);
    let paths = oomtop_config::paths::ConfigPaths::new(d.path());
    let model = oomtop_tui::settings_model(&loaded, &[], &paths, &paths.config_toml, "air");
    let mut app = app_for(fixtures::motivating(), 140, 30);
    app.show_settings(model);
    let buf = render(&app, 140, 30, ColorDepth::None, &ASCII);
    for cell in buf.content() {
        assert!(cell.symbol().is_ascii(), "non-ASCII {:?}", cell.symbol());
    }
}

/// Throttle mode in the standard layout gets its own temps/power/clock row (UX §3), without duplicating the
/// GPU/CPU figures on the swap line.
#[test]
fn throttle_mode_standard_shows_thermal_row() {
    let mut s = fixtures::calm();
    s.thermal.pressure = oomtop_core::Measured::exact(oomtop_core::ThermalPressure::Heavy, "notify");
    s.thermal.throttle_factor = oomtop_core::Measured::exact(0.45, "ioreport");
    let app = app_for(s, 120, 36);
    let t = text(&render(&app, 120, 36, ColorDepth::Ansi16, &UNICODE));
    let lines: Vec<&str> = t.lines().collect();
    // The accelerator/thermal row ("GPU 58% …", not the "GPU[…]" meter) sits right under the headline.
    let row = lines
        .iter()
        .position(|l| l.trim_start().starts_with("GPU "))
        .expect(&t);
    let head = lines.iter().position(|l| l.contains("Running at")).expect(&t);
    assert!(row <= head + 2, "thermal row near the top:\n{t}");
    let swap = lines.iter().find(|l| l.contains("SWAP")).unwrap();
    assert!(!swap.contains("GPU"), "no duplicate GPU on the swap line: {swap}");
}

/// Details hints come from the active keymap (htop preset without `x`: stop is `k`); F-keys still work but no
/// longer take a bar of their own (one bar: the tab row).
#[test]
fn details_hints_follow_the_keymap_and_there_is_no_fkey_bar() {
    let mut app = app_for(fixtures::motivating(), 200, 50);
    let mut km = preset("htop").unwrap();
    for binds in km.contexts.values_mut() {
        binds.retain(|(k, _)| k != "x");
    }
    app.set_keymap(&km);
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    assert!(t.contains("[k] stop"), "details hints:\n{t}");
    assert!(
        !t.contains("F1Help") && !t.contains("F10Quit"),
        "no F-key bar:\n{t}"
    );
    press(&mut app, &["F8"]);
    assert_eq!(app.view, oomtop_tui::app::View::Reclaim, "F8 still opens Reclaim");
}

/// One bar: each tab says what its view holds (what can be freed, sandboxes and model servers found,
/// network exposure as a warning), `? help` follows the tabs when there is room, and a badged tab is
/// clickable as a whole.
#[test]
fn tabs_carry_badges_and_a_help_hint() {
    use unicode_width::UnicodeWidthStr;
    let mut app = tp_app(200, 40);
    let t = text(&render(&app, 200, 40, ColorDepth::None, &UNICODE));
    let tabs = t.lines().find(|l| l.contains("*1 Home")).expect(&t);
    assert!(tabs.contains("8 Network ▲1"), "{tabs}");
    assert!(tabs.contains("? help"), "{tabs}");
    let reclaim = tabs.find("5 Reclaim ").expect(tabs);
    assert!(
        tabs[reclaim + 10..].starts_with(|c: char| c.is_ascii_digit()),
        "an amount: {tabs}"
    );
    for w in [60u16, 80, 120] {
        let t = text(&render(&app, w, 30, ColorDepth::None, &UNICODE));
        let tabs = t.lines().find(|l| l.contains("*1 H")).expect(&t);
        assert!(tabs.width() <= w as usize && tabs.contains('▲'), "{w}: {tabs}");
    }
    // click the badge itself: it belongs to the Network tab (hit regions are the last render's)
    let t = text(&render(&app, 200, 40, ColorDepth::None, &UNICODE));
    let tabs = t.lines().find(|l| l.contains("*1 H")).unwrap();
    let row = t.lines().position(|l| l.contains("*1 H")).unwrap() as u16;
    let col = tabs[..tabs.find("▲1").unwrap()].width() as u16;
    app.on_mouse(oomtop_tui::app::MouseInput {
        kind: oomtop_tui::app::MouseKind::Down,
        col,
        row,
        at_ms: 1,
    });
    assert_eq!(app.view, oomtop_tui::app::View::Network);
}

/// A sandbox whose host processes report no footprint shows n/a, never 0.
#[test]
fn unmeasured_sandbox_host_is_not_zero() {
    let mut s = fixtures::motivating();
    let pids: Vec<oomtop_core::ProcId> = s.sandboxes[0].host_pids.clone();
    for p in s.processes.iter_mut().filter(|p| pids.contains(&p.id)) {
        p.mem.footprint_or_pss = oomtop_core::Measured::unavailable("t", "needs root");
    }
    let mut app = app_for(s, 120, 30);
    press(&mut app, &["4"]);
    let t = text(&render(&app, 120, 30, ColorDepth::None, &UNICODE));
    let row = t
        .lines()
        .find(|l| l.contains(&app.snapshot.sandboxes[0].label))
        .unwrap();
    assert!(row.contains("n/a") && !row.contains(" 0B"), "{row}");
}

/// Truecolor themes keep a visible selection without painting a background (reverse fallback).
#[test]
fn mono_theme_selection_is_visible_when_transparent() {
    let app = app_for(fixtures::motivating(), 120, 36);
    let mono = oomtop_config::theme::builtin_theme("mono").unwrap();
    let p = Palette::new(mono, ColorDepth::Truecolor, false);
    let mut t = Terminal::new(TestBackend::new(120, 36)).unwrap();
    t.draw(|f| draw_with(f, &app, &p, &UNICODE, oomtop_config::model::Borders::Rounded))
        .unwrap();
    let buf = t.backend().buffer().clone();
    let y = (0..36u16)
        .find(|y| buf[(1u16, *y)].symbol() == "▸")
        .expect("selected row");
    assert!(buf[(10u16, y)].modifier.contains(Modifier::REVERSED));
    assert!(
        buf.content().iter().all(|c| c.bg == Color::Reset),
        "nothing painted"
    );
}

/// Process names, labels and command lines are untrusted: control characters (ESC, BEL, CR…) must never reach
/// the terminal, or a process named "\x1b]52;c;…\x07" could write the clipboard or rewrite the screen.
#[test]
fn control_characters_in_data_never_reach_the_terminal() {
    let evil = "evil\u{1b}]52;c;aGVsbG8=\u{7}\u{1b}[2J\r\u{9b}31m\u{0}name";
    let mut s = fixtures::motivating();
    for p in s.processes.iter_mut().filter(|p| p.id.pid == 4242) {
        p.name = evil.into();
        p.cmdline.push(evil.into());
        p.cwd = Some(format!("/tmp/{evil}"));
    }
    for g in s.groups.iter_mut().filter(|g| g.id == "model:sd-server") {
        g.label = evil.into();
    }
    let mut app = app_for(s, 200, 50);
    let mut views: Vec<Vec<&str>> = vec![vec![], vec!["2"], vec!["3"], vec!["1", "enter"], vec!["w"]];
    views.push(vec!["esc", "enter", "enter"]);
    for keys in views {
        press(&mut app, &keys);
        for depth in [ColorDepth::Ansi16, ColorDepth::None] {
            let buf = render(&app, 200, 50, depth, &UNICODE);
            for cell in buf.content() {
                assert!(
                    !cell.symbol().chars().any(|c| c.is_control()),
                    "control character reached the buffer after {keys:?}: {:?}",
                    cell.symbol()
                );
            }
        }
    }
    let text = oomtop_tui::plain_summary(&app.snapshot, &app.headroom, &app.headline.text);
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "plain output is sanitized too"
    );
}

/// Models view lists weight files on disk under the servers: which one is loaded (matched against the
/// processes' mapped weight files), when the others were last used, duplicates (SPEC §10).
#[test]
fn models_view_shows_files_on_disk() {
    use oomtop_tui::DiskModel;
    let s = fixtures::motivating();
    let now = s.taken_at_ms;
    let mut app = app_for(s, 120, 36);
    app.disk_models = vec![
        DiskModel {
            name: "qwen-image-Q4_K.gguf".into(),
            path: "/Users/user/models/qwen-image-Q4_K.gguf".into(),
            real_path: "/Users/user/models/qwen-image-Q4_K.gguf".into(),
            size: 12 << 30,
            format: "gguf".into(),
            last_used_ms: Some(now),
            duplicate: false,
        },
        DiskModel {
            name: "Qwen3VL-8B-Instruct-Q4_K_M.gguf".into(),
            path: "/Users/user/models/Qwen3VL-8B-Instruct-Q4_K_M.gguf".into(),
            real_path: "/Users/user/models/Qwen3VL-8B-Instruct-Q4_K_M.gguf".into(),
            size: 5 << 30,
            format: "gguf".into(),
            last_used_ms: Some(now - 3 * 3_600_000),
            duplicate: true,
        },
    ];
    press(&mut app, &["3"]);
    let t = text(&render(&app, 120, 36, ColorDepth::Ansi16, &UNICODE));
    assert!(t.contains("On disk"), "{t}");
    assert!(t.contains("2 files"), "{t}");
    assert!(t.contains("loaded"), "the mapped file shows as loaded:\n{t}");
    assert!(t.contains("used 3h ago dup"), "{t}");
    snap("models_disk_120_16", &app, 120, 36, ColorDepth::Ansi16, &UNICODE);
}

/// F5 in Processes: htop-style tree (children under parents with ├─ / └─ branches); F5 again → flat.
/// F6: the SortBy picker lists this view's sort keys and marks the current one; Enter applies.
#[test]
fn processes_tree_and_sort_by_picker() {
    let mut app = app_for(fixtures::motivating(), 120, 40);
    press(&mut app, &["2", "F5"]);
    assert!(app.proc_tree);
    let t = text(&render(&app, 120, 40, ColorDepth::None, &UNICODE));
    assert!(t.contains("├─ ") || t.contains("└─ "), "tree branches:\n{t}");
    assert!(t.contains("tree (F5)"), "{t}");
    snap("processes_tree_120", &app, 120, 40, ColorDepth::Ansi16, &UNICODE);
    // every process still listed exactly once
    assert_eq!(app.rows.len(), app.snapshot.processes.len());
    press(&mut app, &["F5"]);
    assert!(!app.proc_tree);
    press(&mut app, &["F6"]);
    let labels: Vec<&str> = app.palette.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            ":sort footprint",
            ":sort cpu",
            ":sort resident",
            ":sort pid",
            ":sort name",
            ":sort age",
            ":sort duty",
            ":sort rent"
        ]
    );
    assert!(app.palette[app.palette_sel].detail.ends_with("(current)"));
    snap("sort_by_picker_120", &app, 120, 40, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["down", "enter"]);
    assert_eq!(app.proc_sort, oomtop_tui::app::ProcSort::Cpu);
    // Home: F5 expands every group, again collapses.
    press(&mut app, &["1", "F5"]);
    assert!(app.rows.iter().any(|r| r.depth == 1));
    press(&mut app, &["F5"]);
    assert!(app.rows.iter().all(|r| r.depth == 0));
}

/// Meter block adapts: per-core columns when wide, aggregate CPU bar when per-core data is missing (first
/// frame) or the terminal is narrow, one-row mini meters on very short terminals; P/E tags from core kinds.
#[test]
fn meter_block_adapts_to_width_height_and_data() {
    let wide = text(&render(
        &app_for(fixtures::motivating(), 160, 40),
        160,
        40,
        ColorDepth::None,
        &UNICODE,
    ));
    let first: Vec<&str> = wide.lines().take(4).collect();
    assert!(
        first[0].contains("E0[") && first[0].contains("P9["),
        "4 columns: {first:?}"
    );
    assert!(wide.contains("Tasks: 761, 3412 thr; 3 running"));
    assert!(wide.contains("Load average: 3.20 2.74 2.41"));
    assert!(wide.contains("Uptime: 58 days, 11:23:04"));
    assert!(wide.contains("Mem[") && wide.contains("20.1G/24.0G]"));
    assert!(wide.contains("Swp[") && wide.contains("6.1G/7.0G]"));
    // no per-core data yet → one CPU bar
    let mut s = fixtures::motivating();
    s.cpu.per_core_pct.clear();
    let t = text(&render(&app_for(s, 120, 40), 120, 40, ColorDepth::None, &UNICODE));
    assert!(t.lines().next().unwrap().trim_start().starts_with("CPU["), "{t}");
    // unknown kinds → plain indexes
    let mut s = fixtures::motivating();
    s.cpu.core_kinds.clear();
    let t = text(&render(&app_for(s, 160, 40), 160, 40, ColorDepth::None, &UNICODE));
    assert!(t.lines().next().unwrap().contains("  0["), "{t}");
    // very short terminal → one meter row, the list still gets space
    let t = text(&render(
        &app_for(fixtures::motivating(), 120, 14),
        120,
        14,
        ColorDepth::None,
        &UNICODE,
    ));
    let l0 = t.lines().next().unwrap();
    assert!(
        l0.contains("CPU[") && l0.contains("Mem[") && l0.contains("Swp["),
        "{t}"
    );
    assert!(t.contains("▸"), "list visible:\n{t}");
    // meters can be turned off via appearance.header; the old MEM bar comes back
    let mut cfg = Config::default();
    cfg.appearance.header.retain(|r| r != "meters");
    let mut app = App::new(&cfg);
    app.set_protect(fixtures::protect());
    let s = fixtures::motivating();
    let h = fixtures::history_for(&s, 30);
    app.update(s, &h);
    let t = text(&render(&app, 160, 40, ColorDepth::None, &UNICODE));
    assert!(!t.contains("Mem[") && t.contains(" MEM ▕"), "{t}");
}

fn select(app: &mut App, id: &str) {
    press(app, &["g"]);
    let i = app
        .rows
        .iter()
        .position(|r| r.key == RowKey::Group(id.into()))
        .unwrap();
    for _ in 0..i {
        press(app, &["j"]);
    }
}

/// Audit finding 3: the confirmation never loses its warning or its "y / n". Where the list row is too
/// narrow, the row keeps the question and the whole prompt wraps onto the message rows.
#[test]
fn confirmation_keeps_its_warning_at_every_width() {
    // sd-server is generating in this fixture: the stop prompt carries "A job is running."
    let (w, h) = (80, 30);
    let mut app = app_for(fixtures::motivating(), w, h);
    select(&mut app, "model:sd-server");
    press(&mut app, &["x"]);
    snap("confirm_wrapped_80", &app, w, h, ColorDepth::Ansi16, &UNICODE);
    let (w, h) = (120, 36);
    let mut app = app_for(fixtures::motivating(), w, h);
    select(&mut app, "model:sd-server");
    press(&mut app, &["x"]);
    snap("confirm_warning_120", &app, w, h, ColorDepth::Ansi16, &UNICODE);

    // reclaim-all: three names and the gain
    for (w, h) in [(80u16, 30u16), (120, 36)] {
        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["r"]);
        snap(
            &format!("confirm_reclaim_all_{w}"),
            &app,
            w,
            h,
            ColorDepth::Ansi16,
            &UNICODE,
        );
    }

    let squash = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    for w in (24u16..=200).step_by(3) {
        for h in [10u16, 16, 30] {
            let mut app = app_for(fixtures::motivating(), w, h);
            select(&mut app, "model:sd-server");
            press(&mut app, &["x"]);
            let conf = app.confirm.clone().expect("confirmation open");
            let t = squash(&text(&render(&app, w, h, ColorDepth::None, &UNICODE)));
            assert!(t.contains("y / n"), "{w}x{h}: y / n lost\n{t}");
            assert!(
                t.contains(&squash(&conf.tail)) || (t.contains("running.") && t.contains("A job")),
                "{w}x{h}: warning lost\n{t}"
            );
            // an overlay over the list: the prompt is still complete on the message rows
            let mut app = app_for(fixtures::motivating(), w, h);
            press(&mut app, &["r", "n"]);
            press(&mut app, &["r"]);
            let t = squash(&text(&render(&app, w, h, ColorDepth::None, &UNICODE)));
            assert!(
                t.contains("with SIGTERM? y / n") || t.contains("y / n"),
                "{w}x{h}\n{t}"
            );
        }
    }
}

/// Audit finding 14: a pinned mode keeps its badge (with "(pinned)") down to narrow headers; an unpinned
/// one is shown wherever the thermal badges fit beside it (from 0.2.3 the tab names keep their room first, so
/// that is 160 columns here, not 120).
#[test]
fn mode_badge_survives_badge_dropping() {
    let top = |app: &App, w: u16, h: u16| {
        let t = text(&render(app, w, h, ColorDepth::None, &UNICODE));
        // the tab row, and the state badges' own line under it on a narrow screen
        let lines: Vec<&str> = t.lines().collect();
        let i = lines.iter().position(|l| l.contains("*1 H")).unwrap_or(0);
        format!("{} {}", lines[i], lines.get(i + 1).unwrap_or(&""))
    };
    let app = app_for(fixtures::motivating(), 160, 36);
    assert!(
        top(&app, 160, 36).contains("mode pressure"),
        "{}",
        top(&app, 160, 36)
    );
    for (w, h) in [
        (60u16, 24u16),
        (80, 30),
        (100, 30),
        (120, 36),
        (160, 36),
        (200, 50),
    ] {
        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["M"]);
        let line = top(&app, w, h);
        // the full badge where it fits, a shorter form on a narrow header — never nothing
        let want = if w >= 160 {
            "mode pressure (pinned)"
        } else {
            "pinned"
        };
        assert!(line.contains(want), "{w}: {line}");
        assert!(
            line.contains("Pressure"),
            "{w}: the pressure badge stays too: {line}"
        );
    }
}

/// Audit finding 11: on a narrow terminal the help text wraps; the scroll stops at its real end, the last
/// line is reachable, and one key back up moves at once.
#[test]
fn help_scrolls_to_its_wrapped_end_and_no_further() {
    for (w, h) in [(60u16, 24u16), (80, 30), (120, 36)] {
        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["?"]);
        let _ = render(&app, w, h, ColorDepth::None, &UNICODE);
        let max = app.help_max_scroll.get();
        assert!(max > 0 && max < 500, "{w}: {max}");
        for _ in 0..40 {
            press(&mut app, &["pagedown"]);
            let _ = render(&app, w, h, ColorDepth::None, &UNICODE);
        }
        assert_eq!(app.help_scroll, app.help_max_scroll.get(), "{w}");
        let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
        assert!(
            t.contains("never part of reclaim"),
            "{w}: last help line visible\n{t}"
        );
        let last_box_row = t.lines().rev().find(|l| l.contains('│')).unwrap_or_default();
        assert!(
            !last_box_row.trim_matches(|c| c == '│' || c == ' ').is_empty(),
            "{w}: no blank rows past the end\n{t}"
        );
        press(&mut app, &["k"]);
        assert_eq!(app.help_scroll + 1, app.help_max_scroll.get(), "{w}");
    }
}

/// Audit finding 16: on a short terminal the palette window follows the highlight.
#[test]
fn palette_selection_stays_visible_on_short_terminals() {
    let (w, h) = (80, 14);
    let mut app = app_for(fixtures::motivating(), w, h);
    press(&mut app, &["ctrl-k"]);
    let n = app.palette.len();
    assert!(n >= 6, "{n}");
    for _ in 0..n {
        press(&mut app, &["down"]);
        let sel = app.palette[app.palette_sel].label.clone();
        let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
        let row = t.lines().find(|l| l.contains(&format!("▸ {sel}")));
        assert!(row.is_some(), "selected {sel:?} not drawn:\n{t}");
    }
    assert_eq!(app.palette_sel, n - 1);
}

/// Audit finding 7: the Swp meter measures against the same limit as the header's swap line — on macOS
/// the swap volume's ceiling, not the current swap file size (which is always nearly full).
#[test]
fn swap_meter_uses_the_swap_limit() {
    let bar = |s: oomtop_core::Snapshot| {
        let app = app_for(s, 160, 40);
        let buf = render(&app, 160, 40, ColorDepth::Ansi16, &UNICODE);
        let t = text(&buf);
        let (y, line) = t.lines().enumerate().find(|(_, l)| l.contains("Swp[")).unwrap();
        let col = line[..line.find("Swp[").unwrap()].chars().count() + 4;
        let fill = line[line.find("Swp[").unwrap()..]
            .chars()
            .take_while(|c| *c != ']')
            .filter(|c| *c == '|')
            .count();
        (fill, buf[(col as u16, y as u16)].fg)
    };
    // fixture: 6.1G used, limit = total = 7G → 87 %: warning colour, a nearly full bar
    let (full, warn_fg) = bar(fixtures::motivating());
    // same usage, but the volume could take 64G of swap: 9.5 % — a short bar in the swap colour
    let mut s = fixtures::motivating();
    s.memory.swap_limit = oomtop_core::Measured::estimate(64u64 << 30, "test");
    let (short, fg) = bar(s);
    assert!(short * 4 < full, "bar follows the limit: {short} vs {full}");
    assert_ne!(fg, warn_fg, "no warning colour at 9.5 % of the limit");
}

/// Audit finding 12: the hints in the views name the keys of the active keymap.
#[test]
fn view_hints_follow_the_keymap() {
    let (w, h) = (120, 36);
    let mut km = preset("htop").unwrap();
    for binds in km.contexts.values_mut() {
        binds.retain(|(k, _)| k != "x" && k != "h" && k != "l" && k != "g" && k != "G");
    }
    let mut app = app_for(fixtures::motivating(), w, h);
    app.set_keymap(&km);
    let stop = app.key_for("stop").unwrap();
    assert_ne!(stop, "x");
    let _ = app.on_key("5", &km);
    let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t.contains(&format!("{stop} stop (confirms)")), "{t}");
    assert!(!t.contains("x stop (confirms)"));
    let _ = app.on_key("6", &km);
    let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(
        !t.contains("h/l scrub") && !t.contains("g oldest"),
        "unbound keys are not advertised:\n{t}"
    );
    // the default keymap still reads as before
    let mut app = app_for(fixtures::motivating(), w, h);
    press(&mut app, &["6"]);
    let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(
        t.contains("h/l scrub · pgup/pgdn 1 min · g oldest · G live"),
        "{t}"
    );
}

/// Marker keys of the form `KEY=<hash16>` (a process with several *SESSION_ID keys) show the key name only.
#[test]
fn marker_hashes_are_not_shown() {
    let mut s = fixtures::motivating();
    let pid = s
        .groups
        .iter()
        .find(|g| g.id == "daemon:gradle")
        .and_then(|g| g.root)
        .unwrap();
    for p in s.processes.iter_mut().filter(|p| p.id == pid) {
        p.markers.keys = vec![
            "CLAUDE_CODE_SESSION_ID=0123456789abcdef".into(),
            "CODEX_SESSION_ID=fedcba9876543210".into(),
            "CLAUDE_CODE_SESSION_ID=aaaaaaaaaaaaaaaa".into(),
            "TERM_PROGRAM".into(),
        ];
    }
    let (w, h) = (200, 50);
    let mut app = app_for(s, w, h);
    press(&mut app, &["2"]);
    let i = app.rows.iter().position(|r| r.key == RowKey::Proc(pid)).unwrap();
    press(&mut app, &["g"]);
    for _ in 0..i {
        press(&mut app, &["j"]);
    }
    press(&mut app, &["enter"]);
    let t = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    let squashed = t.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        squashed.contains("markers CLAUDE_CODE_SESSION_ID,CODEX_SESSION_ID,TERM_PROGRAM"),
        "{t}"
    );
    assert!(
        !t.contains("0123456789abcdef") && !t.contains("fedcba98") && !t.contains("ID="),
        "{t}"
    );
}

// ---------------------------------------------------------------------------------------------------------
// Time and place (SPEC §5): Map (7), Network (8), Timeline lifelines / strata, Sandboxes isolation panel,
// pivot buckets and the AGE / DUTY / RENT / STALE / HISTORY columns.
// ---------------------------------------------------------------------------------------------------------

fn tp_app(w: u16, h: u16) -> App {
    app_for(fixtures::time_and_place(), w, h)
}

/// Every new view and mode at 60/80/120/200 columns in 16 colors, plus `none` and ASCII at 80.
#[test]
fn time_and_place_views_at_every_width() {
    let views: [(&str, &[&str]); 7] = [
        ("home_tp", &[]),
        ("map", &["7"]),
        ("network", &["8"]),
        ("lifelines", &["6", "v"]),
        ("strata", &["6", "v", "v"]),
        ("sandboxes_tp", &["4"]),
        ("pivot_owner", &["b"]),
    ];
    for (name, keys) in views {
        for w in [60u16, 80, 120, 200] {
            let h = size_for(w);
            let mut app = tp_app(w, h);
            press(&mut app, keys);
            snap(
                &format!("{name}_{w}_16"),
                &app,
                w,
                h,
                ColorDepth::Ansi16,
                &UNICODE,
            );
        }
        let mut app = tp_app(80, 30);
        press(&mut app, keys);
        snap(
            &format!("{name}_80_none"),
            &app,
            80,
            30,
            ColorDepth::None,
            &UNICODE,
        );
        let mut app = tp_app(80, 30);
        app.ascii = true;
        press(&mut app, keys);
        let t = text(&render(&app, 80, 30, ColorDepth::None, &ASCII));
        assert!(t.is_ascii(), "{name}: --ascii renders ASCII only:\n{t}");
    }
}

#[test]
fn time_columns_and_details_wide() {
    let mut app = tp_app(200, 50);
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    for col in ["AGE", "DUTY", "RENT", "STALE", "HISTORY"] {
        assert!(t.contains(col), "{col} column at 200:\n{t}");
    }
    // 80 columns stay as they were: no time columns, no header row
    let t80 = text(&render(&tp_app(80, 30), 80, 30, ColorDepth::None, &UNICODE));
    assert!(!t80.contains("STALE"), "{t80}");
    // the stale orphan of the ended session: its evidence is in the details and in `i`
    select(&mut app, "other:chrome-headless-shell");
    let g = app.group("other:chrome-headless-shell").unwrap();
    assert!(g.staleness.stale, "{:?}", g.staleness);
    let first = g.staleness.evidence[0].sentence.clone();
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    assert!(
        t.contains(&first),
        "top evidence on the selected row / details:\n{t}"
    );
    press(&mut app, &["i"]);
    let why = app.why_lines().join("\n");
    assert!(why.contains("Time and place") && why.contains(&first), "{why}");
    snap("why_stale_200", &app, 200, 50, ColorDepth::Ansi16, &UNICODE);
    // cohort and listeners in the details of the orphan and the model server
    press(&mut app, &["esc"]);
    select(&mut app, "other:chrome-headless-shell");
    let lines = app.time_place(app.selected_group().unwrap(), 1).join("\n");
    assert!(
        lines.contains("left by the Claude Code session that ended 5h ago"),
        "{lines}"
    );
    select(&mut app, "model:sd-server");
    let lines = app.time_place(app.selected_group().unwrap(), 1).join("\n");
    assert!(lines.contains("listens on tcp 7860 (all interfaces)"), "{lines}");
    assert!(lines.contains("2 connections now from Claude Code · "), "{lines}");
    snap("details_tp_200", &app, 200, 50, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn time_sorts_and_filters() {
    let mut app = tp_app(120, 36);
    let _ = app.run_command("sort age");
    let ids: Vec<&str> = app.ranked.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids[0], "system:windowserver", "oldest first: {ids:?}");
    let _ = app.run_command("sort duty");
    let first = app.group(&app.ranked[0].id).unwrap();
    assert!(
        first.duty_pct.value.unwrap() < 0.05,
        "least used first: {}",
        first.id
    );
    let _ = app.run_command("sort stale");
    assert_eq!(app.ranked[0].id, "other:chrome-headless-shell");
    let _ = app.run_command("sort rent");
    let rents: Vec<f64> = app
        .ranked
        .iter()
        .filter_map(|r| app.group(&r.id).and_then(|g| g.idle_rent_gib_h.value))
        .collect();
    assert!(rents.windows(2).all(|w| w[0] >= w[1]), "{rents:?}");
    // filters
    let _ = app.run_command("filter age>1d");
    assert!(!app.rows.is_empty());
    for r in &app.rows {
        if let RowKey::Group(id) = &r.key {
            assert!(app.group(id).unwrap().age_s.value.unwrap() > 86_400, "{id}");
        }
    }
    let _ = app.run_command("filter stale");
    let ids: Vec<String> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Group(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert!(
        ids.contains(&"other:chrome-headless-shell".to_string()),
        "{ids:?}"
    );
    assert!(!ids.contains(&"model:sd-server".to_string()), "{ids:?}");
    // the Processes view filters and sorts on process times too
    let _ = app.run_command("filter duty<0.05%");
    press(&mut app, &["2"]);
    assert!(!app.rows.is_empty());
    for r in &app.rows {
        if let RowKey::Proc(id) = &r.key {
            assert!(app.process(*id).unwrap().duty_pct.value.unwrap() < 0.05);
        }
    }
    let _ = app.run_command("clear");
    let _ = app.run_command("sort age");
    assert_eq!(app.proc_sort, oomtop_tui::app::ProcSort::Age);
    let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
    assert!(t.contains("AGE"), "{t}");
}

#[test]
fn pivot_cycles_and_shows_in_the_header() {
    let mut app = tp_app(120, 36);
    for want in ["owner", "project", "kind", "sandbox", "cohort"] {
        press(&mut app, &["b"]);
        assert_eq!(app.pivot.map(|p| p.as_str()), Some(want));
        let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
        assert!(t.contains(&format!("by {want}")), "{want}:\n{t}");
        assert!(
            app.rows.iter().all(|r| matches!(r.key, RowKey::Bucket(_))),
            "{want}"
        );
    }
    press(&mut app, &["b"]);
    assert!(app.pivot.is_none());
    // a bucket opens with enter and lists its groups
    press(&mut app, &["b", "b", "b"]);
    assert_eq!(app.pivot.map(|p| p.as_str()), Some("kind"));
    press(&mut app, &["enter"]);
    assert!(app.rows.iter().any(|r| matches!(r.key, RowKey::Group(_))));
    snap("pivot_kind_open_120", &app, 120, 36, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn map_navigation_zoom_and_shared_selection() {
    let mut app = tp_app(120, 36);
    press(&mut app, &["7"]);
    // the treemap is laid out on draw; arrows move between its rectangles
    let _ = render(&app, 120, 36, ColorDepth::None, &UNICODE);
    let first = app.selected_row().unwrap().key.clone();
    assert_eq!(first, RowKey::Group("model:sd-server".into()));
    press(&mut app, &["right"]);
    let _ = render(&app, 120, 36, ColorDepth::None, &UNICODE);
    assert_ne!(
        app.selected_row().unwrap().key,
        first,
        "right moves to a neighbour"
    );
    press(&mut app, &["left"]);
    assert_eq!(app.selected_row().unwrap().key, first, "left comes back");
    // enter zooms into the group's processes, esc zooms out with the group still selected
    press(&mut app, &["enter"]);
    assert_eq!(app.map_zoom.as_deref(), Some("model:sd-server"));
    assert!(app.rows.iter().all(|r| matches!(r.key, RowKey::Member(..))));
    snap("map_zoom_120", &app, 120, 36, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["esc"]);
    assert!(app.map_zoom.is_none());
    assert_eq!(app.selected_row().unwrap().key, first);
    // x acts on the Map selection with the usual confirmation
    let _ = render(&app, 120, 36, ColorDepth::None, &UNICODE);
    app.select_key(RowKey::Group("daemon:kotlin".into()));
    press(&mut app, &["x"]);
    let conf = app.confirm.as_ref().expect("stop asks first");
    assert!(
        conf.prompt.contains("Kotlin") || conf.prompt.contains("kotlin"),
        "{}",
        conf.prompt
    );
    press(&mut app, &["n"]);
    assert!(app.confirm.is_none());
}

#[test]
fn map_and_matrix_mouse_selection() {
    use oomtop_tui::app::{MouseInput, MouseKind};
    let mut app = tp_app(120, 36);
    press(&mut app, &["7"]);
    let _ = render(&app, 120, 36, ColorDepth::None, &UNICODE);
    // click inside the rectangle of the Kotlin daemon
    let (x, y) = {
        let nav = app.map_nav.borrow();
        let nav = nav.as_ref().unwrap();
        let i = nav
            .keys
            .iter()
            .position(|k| *k == RowKey::Group("daemon:kotlin".into()))
            .unwrap();
        let t = &nav.layout.tiles[nav.layout.tile_of(i).unwrap()];
        (t.rect.x + 1, t.rect.y + 1)
    };
    let click = |at| MouseInput {
        kind: MouseKind::Down,
        col: x,
        row: y,
        at_ms: at,
    };
    let _ = app.on_mouse(click(1_000));
    assert_eq!(app.selected_group().unwrap().id, "daemon:kotlin");
    // Network: a click on a matrix cell selects it and names the two groups and the port
    let mut app = tp_app(160, 40);
    press(&mut app, &["8"]);
    let _ = render(&app, 160, 40, ColorDepth::None, &UNICODE);
    let (x, y) = {
        let m = app.net_matrix.borrow();
        let m = m.as_ref().expect("matrix drawn");
        (m.area.x + m.label_w + 1, m.area.y + 1)
    };
    let _ = app.on_mouse(MouseInput {
        kind: MouseKind::Down,
        col: x,
        row: y,
        at_ms: 5_000,
    });
    let s = app.matrix_sentence().expect("cell selected");
    assert!(
        s.contains("Claude Code → sd-server") && s.contains("port 7860"),
        "{s}"
    );
    snap("network_matrix_160", &app, 160, 40, ColorDepth::Ansi16, &UNICODE);
}

#[test]
fn network_findings_keys_and_honest_empty_state() {
    let mut app = tp_app(200, 50);
    press(&mut app, &["8"]);
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    let exposed = t.find("all interfaces (0.0.0.0 port 7860)").expect(&t);
    let idle = t.find("port 5173").expect(&t);
    assert!(exposed < idle, "exposed first:\n{t}");
    // first listener row is the exposed one
    assert!(matches!(&app.selected_row().unwrap().key, RowKey::Listener(k) if k.starts_with("tcp/7860/")));
    press(&mut app, &["enter"]);
    assert_eq!(app.net_focus, oomtop_tui::app::NetFocus::Matrix);
    assert!(app.matrix_sentence().unwrap().contains("→"));
    press(&mut app, &["esc"]);
    assert_eq!(app.net_focus, oomtop_tui::app::NetFocus::Ports);
    // Nothing exposed: the answer `oomtop ports` gives, and the other open ports still counted.
    let mut quiet = fixtures::time_and_place();
    quiet.net.findings.clear();
    for l in &mut quiet.net.listeners {
        if l.is_exposed_server() {
            l.scope = oomtop_core::net::BindScope::Loopback;
        }
    }
    quiet.net.listeners.push(oomtop_core::net::Listener {
        port: 5000,
        proto: oomtop_core::net::Proto::Tcp,
        scope: oomtop_core::net::BindScope::AllInterfaces,
        process: "ControlCenter".into(),
        ..Default::default()
    });
    let mut app = app_for(quiet, 200, 50);
    press(&mut app, &["8"]);
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    assert!(
        t.contains("no dev server, model server or container is reachable from your network; 1 other port is open to it"),
        "{t}"
    );
    // nothing collected: say so
    let mut app = app_for(fixtures::motivating(), 80, 30);
    press(&mut app, &["8"]);
    let t = text(&render(&app, 80, 30, ColorDepth::None, &UNICODE));
    assert!(t.contains("No socket data was collected"), "{t}");
    snap(
        "network_not_collected_80",
        &app,
        80,
        30,
        ColorDepth::Ansi16,
        &UNICODE,
    );
}

#[test]
fn sandboxes_isolation_panel_and_empty_states() {
    let mut app = tp_app(120, 50);
    press(&mut app, &["4"]);
    let t = text(&render(&app, 120, 50, ColorDepth::None, &UNICODE));
    for want in [
        "Clusters",
        "kind dev",
        "web-7f9c",
        "not callable",
        "Limits",
        "VM slack",
        "Stale containers",
        "pg-test",
        "Namespaces",
    ] {
        assert!(t.contains(want), "{want}:\n{t}");
    }
    // most urgent first: the container at its limit, then the one with an ETA
    let at = t.find("redis-0/redis").expect(&t);
    let eta = t.find("web-7f9c/app").expect(&t);
    assert!(at < eta, "{t}");
    snap("sandboxes_tp_120_50", &app, 120, 50, ColorDepth::Ansi16, &UNICODE);
    let mut app = app_for(fixtures::motivating(), 120, 36);
    press(&mut app, &["4"]);
    let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
    assert!(t.contains("No local clusters found"), "{t}");
}

#[test]
fn timeline_modes_and_brush() {
    let mut app = tp_app(120, 36);
    press(&mut app, &["6", "v"]);
    assert_eq!(app.timeline_mode, oomtop_tui::app::TimelineMode::Lifelines);
    let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
    assert!(t.contains("lifelines") && t.contains("now"), "{t}");
    press(&mut app, &["v"]);
    assert_eq!(app.timeline_mode, oomtop_tui::app::TimelineMode::Strata);
    let before = app.brush_range().unwrap();
    press(&mut app, &["left", "left"]);
    let after = app.brush_range().unwrap();
    assert_eq!(after.0 + 2, before.0, "the brush moves with the arrows");
    let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
    assert!(t.contains("brush"), "{t}");
    assert!(t.contains("stacked from zero"), "zero baseline by default:\n{t}");
    press(&mut app, &["s"]);
    assert!(app.stream);
    let t = text(&render(&app, 120, 36, ColorDepth::None, &UNICODE));
    assert!(t.contains("streamgraph"), "{t}");
    snap("strata_stream_120", &app, 120, 36, ColorDepth::Ansi16, &UNICODE);
    press(&mut app, &["v"]);
    assert_eq!(app.timeline_mode, oomtop_tui::app::TimelineMode::List);
}

/// Rows glide on a re-sort only with `motion = auto` and when the loop allows it; never with `marks`/`none`,
/// and the glide ends after its duration (no continuous redraw).
#[test]
fn rows_glide_only_while_resorting() {
    let mut app = tp_app(120, 36);
    app.glide_allowed = true;
    app.input_clock_ms = Some(10_000);
    let _ = app.run_command("sort age");
    assert!(app.glide.is_some(), "a re-sort starts a glide");
    assert!(app.animating(10_050));
    assert!(!app.animating(10_000 + 151), "bounded: done after ~150 ms");
    let mid = app.glide_rows(10_050).unwrap();
    assert_ne!(mid, (0..app.rows.len() as i32).collect::<Vec<_>>());
    // a mid-glide frame still renders every row once
    app.frame_ms.set(Some(10_050));
    let _ = render(&app, 120, 36, ColorDepth::None, &UNICODE);
    // off when the loop does not allow it (SSH, TERM=dumb) or motion is marks / none
    let mut app = tp_app(120, 36);
    app.input_clock_ms = Some(10_000);
    let _ = app.run_command("sort age");
    assert!(app.glide.is_none());
    for m in [
        oomtop_config::model::Motion::Marks,
        oomtop_config::model::Motion::None,
    ] {
        let mut cfg = Config::default();
        cfg.appearance.motion = m;
        let mut app = App::new(&cfg);
        app.update(fixtures::time_and_place(), &History::default());
        app.glide_allowed = true;
        app.input_clock_ms = Some(10_000);
        let _ = app.run_command("sort age");
        assert!(app.glide.is_none(), "{m:?}");
    }
}

#[test]
fn render_budget_time_and_place_views_200x50() {
    let s = fixtures::time_and_place();
    let hist = fixtures::history_for(&s, 300);
    let mut app = App::new(&Config::default());
    app.set_protect(fixtures::protect());
    app.area = Rect::new(0, 0, 200, 50);
    app.update(s, &hist);
    let p = Palette::new(terminal_theme(), ColorDepth::Ansi16, false);
    let mut t = Terminal::new(TestBackend::new(200, 50)).unwrap();
    let n = 40u32;
    let mut report = Vec::new();
    let budget = if cfg!(debug_assertions) {
        std::time::Duration::from_millis(60)
    } else {
        std::time::Duration::from_millis(5)
    };
    for (name, keys) in [
        ("home", &["1"][..]),
        ("map", &["7"]),
        ("network", &["8"]),
        ("lifelines", &["6", "v"]),
        ("strata", &["v"]),
        ("sandboxes", &["4"]),
    ] {
        press(&mut app, keys);
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            t.draw(|f| draw_with(f, &app, &p, &UNICODE, oomtop_config::model::Borders::Rounded))
                .unwrap();
        }
        let d = t0.elapsed() / n;
        report.push(format!("{name} {d:?}"));
        assert!(d < budget, "{name} draw {d:?} ≥ {budget:?}");
    }
    eprintln!(
        "time-and-place views at 200x50, 300 history points: {}{}",
        report.join(", "),
        if cfg!(debug_assertions) {
            " [debug build]"
        } else {
            " [release build]"
        }
    );
}

/// The details pane scrolls on its own (split-pane style): the wheel over it shifts the details by three
/// lines, the rule says what is above and below, and the list keeps its selection.
#[test]
fn details_pane_scrolls_under_the_wheel() {
    use oomtop_tui::app::{MouseInput, MouseKind};
    // A short wide terminal: the pane keeps its 6 rows, so details with time-and-place lines overflow.
    let (w, h) = (200, 32);
    let mut app = app_for(fixtures::time_and_place(), w, h);
    // the first row whose details do not fit the pane
    let n = app.rows.len();
    let mut found = false;
    for _ in 0..n {
        render(&app, w, h, ColorDepth::Ansi16, &UNICODE);
        if app.details_max_scroll.get() >= 1 {
            found = true;
            break;
        }
        press(&mut app, &["down"]);
    }
    assert!(
        found,
        "some row in the fixture has more details than the pane shows"
    );
    let before = text(&render(&app, w, h, ColorDepth::Ansi16, &UNICODE));
    let pane = app
        .regions
        .borrow()
        .details
        .expect("details pane drawn at 200 columns");
    assert!(
        before.contains("↓"),
        "the rule says there is more below:\n{before}"
    );
    let sel = app.selected;
    app.on_mouse(MouseInput {
        kind: MouseKind::ScrollDown,
        col: pane.x + 10,
        row: pane.y + 2,
        at_ms: 1_000,
    });
    let after = text(&render(&app, w, h, ColorDepth::Ansi16, &UNICODE));
    assert_eq!(app.selected, sel, "the list did not move");
    assert!(app.details_offset() >= 1);
    assert!(after.contains("↑"), "the rule says there is more above:\n{after}");
    let lines = |t: &str| -> Vec<String> {
        t.lines()
            .skip(pane.y as usize + 1)
            .take(pane.height as usize - 1)
            .map(str::to_string)
            .collect()
    };
    let (b, a) = (lines(&before), lines(&after));
    let off = app.details_offset();
    assert_eq!(a[0], b[off], "the details moved up by the scroll offset");
    snap(
        "details_scrolled_200_32",
        &app,
        w,
        h,
        ColorDepth::Ansi16,
        &UNICODE,
    );
}

/// Map tiles show the group's processes as nested boxes (same-named helpers share one); the Network view
/// draws the node-link graph beside or under the matrix; with ASCII glyphs both stay ASCII-only.
#[test]
fn map_nests_processes_and_network_draws_a_graph() {
    let braille = |t: &str| t.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));
    let mut app = app_for(fixtures::motivating(), 200, 50);
    press(&mut app, &["7"]);
    let t = text(&render(&app, 200, 50, ColorDepth::None, &UNICODE));
    assert!(t.contains("Google Chrome Helper (Renderer) ×13"), "{t}");
    assert!(t.contains("inner boxes = processes") && braille(&t), "{t}");
    let t = text(&render(&app, 200, 50, ColorDepth::None, &ASCII));
    assert!(
        t.is_ascii() && !t.contains("×13"),
        "no nested boxes in ASCII:\n{t}"
    );

    for w in [120, 200] {
        let mut app = tp_app(w, 50);
        press(&mut app, &["8"]);
        let t = text(&render(&app, w, 50, ColorDepth::None, &UNICODE));
        assert!(t.contains("─ Graph") && braille(&t), "{w}:\n{t}");
        assert!(
            t.contains("▲ network") && t.contains("▸ ▲ sd-server"),
            "exposed + selected marks: {w}\n{t}"
        );
        assert!(t.contains("Who talks to whom"), "the matrix stays: {w}\n{t}");
        let t = text(&render(&app, w, 50, ColorDepth::None, &ASCII));
        assert!(t.is_ascii(), "{w}:\n{t}");
    }
    // Compact: no room for a graph, nothing breaks
    let mut app = tp_app(80, 30);
    press(&mut app, &["8"]);
    let t = text(&render(&app, 80, 30, ColorDepth::None, &UNICODE));
    assert!(!t.contains("─ Graph"), "{t}");
}

/// Up from the first row puts the keyboard on the tab row: the open tab shows its arrows (`◂1 Home▸`, as wide
/// as `*1 Home `), left/right switch views. In the Map, up off the top edge of the treemap does the same.
#[test]
fn tab_row_takes_the_keyboard_from_the_top() {
    let mut app = app_for(fixtures::motivating(), 120, 40);
    press(&mut app, &["up"]);
    let t = text(&render(&app, 120, 40, ColorDepth::None, &UNICODE));
    assert!(t.contains("◂1 Home▸ 2 Procs"), "{t}");
    assert!(t.contains("← → switch views"), "{t}");
    let t = text(&render(&app, 120, 40, ColorDepth::None, &ASCII));
    assert!(t.contains("<1 Home> 2 Procs"), "{t}");
    press(&mut app, &["right"]);
    let t = text(&render(&app, 120, 40, ColorDepth::None, &UNICODE));
    assert!(t.contains("◂2 Procs▸"), "{t}");
    press(&mut app, &["down"]);
    let t = text(&render(&app, 120, 40, ColorDepth::None, &UNICODE));
    assert!(t.contains("*2 Procs "), "{t}");

    let mut app = app_for(fixtures::motivating(), 200, 50);
    press(&mut app, &["7"]);
    let _ = render(&app, 200, 50, ColorDepth::None, &UNICODE);
    press(&mut app, &["up"]);
    assert!(app.tabs_focus, "the selected tile touches the top edge");
    press(&mut app, &["right"]);
    assert_eq!(app.view, oomtop_tui::app::View::Network);
}

#[test]
fn clean_and_tools_views_render_at_all_widths_and_pass_invariants() {
    for w in [60u16, 80, 120, 200] {
        let h = size_for(w);
        let mut app = app_for(fixtures::motivating(), w, h);
        press(&mut app, &["9"]);
        let buf = render(&app, w, h, ColorDepth::Ansi16, &UNICODE);
        check_invariants(&buf, ColorDepth::Ansi16);
        let txt = text(&buf);
        assert!(txt.contains("Smart Clean"), "{w}: {txt}");

        press(&mut app, &["0"]);
        let buf_tools = render(&app, w, h, ColorDepth::Ansi16, &UNICODE);
        check_invariants(&buf_tools, ColorDepth::Ansi16);
        let txt_tools = text(&buf_tools);
        assert!(txt_tools.contains("Startup"), "{w}: {txt_tools}");

        // Drill into each tool in 0 Tools and verify invariants
        for tool in oomtop_tui::toolkit::ToolKind::ALL {
            if matches!(
                tool,
                oomtop_tui::toolkit::ToolKind::SmartClean | oomtop_tui::toolkit::ToolKind::Ports
            ) {
                continue;
            }
            let _ = app.open_tool(tool);
            let b = render(&app, w, h, ColorDepth::Ansi16, &UNICODE);
            check_invariants(&b, ColorDepth::Ansi16);
            let b_ascii = render(&app, w, h, ColorDepth::None, &ASCII);
            check_invariants(&b_ascii, ColorDepth::None);
        }
    }
}

#[test]
fn clicking_column_headers_sorts_by_data_type_and_toggles_asc_desc_icons() {
    use oomtop_tui::app::{MouseInput, MouseKind};
    use oomtop_tui::layout::HitTarget;

    let click_col = |app: &mut App, w: u16, h: u16, col_id: &str| {
        let _ = render(app, w, h, ColorDepth::Ansi16, &UNICODE);
        let rect = app
            .regions
            .borrow()
            .hits
            .iter()
            .find_map(|(r, t)| match t {
                HitTarget::SortColumn(id) if id == col_id => Some(*r),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing SortColumn({col_id:?}) hit target"));
        let _ = app.on_mouse(MouseInput {
            kind: MouseKind::Down,
            col: rect.x + rect.width / 2,
            row: rect.y,
            at_ms: 1_000,
        });
    };

    // 1. Home (Wide): initial BECAUSE ▼ (`v` in ASCII), click MEM -> numeric u64 desc/asc, click NAME -> string asc/desc.
    let (w, h) = (200, 50);
    let mut app = app_for(fixtures::motivating(), w, h);
    let t0 = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t0.contains("BECAUSE ▼"), "initial Home sort icon:\n{t0}");
    let t0_ascii = text(&render(&app, w, h, ColorDepth::None, &ASCII));
    assert!(
        t0_ascii.contains("BECAUSE v"),
        "initial Home ASCII sort icon:\n{t0_ascii}"
    );

    click_col(&mut app, w, h, "footprint");
    let t_mem_desc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t_mem_desc.contains("MEM ▼"), "MEM desc icon:\n{t_mem_desc}");
    let mems_desc: Vec<u64> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Group(id) => app.group(id)?.totals.footprint.value,
            _ => None,
        })
        .collect();
    assert!(
        mems_desc.windows(2).all(|pair| pair[0] >= pair[1]),
        "numeric u64 descending order expected, got {mems_desc:?}"
    );

    click_col(&mut app, w, h, "footprint");
    let t_mem_asc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t_mem_asc.contains("MEM ▲"), "MEM asc icon:\n{t_mem_asc}");
    let t_mem_asc_ascii = text(&render(&app, w, h, ColorDepth::None, &ASCII));
    assert!(
        t_mem_asc_ascii.contains("MEM ^"),
        "MEM ASCII asc icon:\n{t_mem_asc_ascii}"
    );
    let mems_asc: Vec<u64> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Group(id) => app.group(id)?.totals.footprint.value,
            _ => None,
        })
        .collect();
    assert!(
        mems_asc.windows(2).all(|pair| pair[0] <= pair[1]),
        "numeric u64 ascending order expected, got {mems_asc:?}"
    );

    click_col(&mut app, w, h, "name");
    let t_name_asc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t_name_asc.contains("NAME ▲"), "NAME asc icon:\n{t_name_asc}");
    let names_asc: Vec<String> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Group(id) => Some(app.label(app.group(id)?).to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    assert!(
        names_asc.windows(2).all(|pair| pair[0] <= pair[1]),
        "case-insensitive alphabetical ascending expected, got {names_asc:?}"
    );
    click_col(&mut app, w, h, "name");
    let t_name_desc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(t_name_desc.contains("NAME ▼"), "NAME desc icon:\n{t_name_desc}");

    // 2. Processes: initial MEM ▼, click PID -> numeric u32 asc then desc, click CPU -> f64 desc.
    press(&mut app, &["2"]);
    let tp0 = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(tp0.contains("MEM ▼"), "Processes default MEM ▼:\n{tp0}");
    click_col(&mut app, w, h, "pid");
    let tp_pid_asc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(tp_pid_asc.contains("PID ▲"), "Processes PID ▲:\n{tp_pid_asc}");
    let pids_asc: Vec<u32> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Proc(id) => Some(id.pid),
            _ => None,
        })
        .collect();
    assert!(
        pids_asc.windows(2).all(|pair| pair[0] <= pair[1]),
        "numeric PID ascending expected, got {pids_asc:?}"
    );
    click_col(&mut app, w, h, "pid");
    let tp_pid_desc = text(&render(&app, w, h, ColorDepth::None, &UNICODE));
    assert!(tp_pid_desc.contains("PID ▼"), "Processes PID ▼:\n{tp_pid_desc}");
    let pids_desc: Vec<u32> = app
        .rows
        .iter()
        .filter_map(|r| match &r.key {
            RowKey::Proc(id) => Some(id.pid),
            _ => None,
        })
        .collect();
    assert!(
        pids_desc.windows(2).all(|pair| pair[0] >= pair[1]),
        "numeric PID descending expected, got {pids_desc:?}"
    );

    // 3. Models, Sandboxes, Network (Ports), and Clean headers all click-sort and toggle icons.
    press(&mut app, &["3"]);
    click_col(&mut app, w, h, "mem");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("MEM ▼"));
    click_col(&mut app, w, h, "mem");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("MEM ▲"));

    press(&mut app, &["4"]);
    click_col(&mut app, w, h, "host");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("HOST ▼"));
    click_col(&mut app, w, h, "host");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("HOST ▲"));

    let mut tp = tp_app(w, h);
    press(&mut tp, &["8"]);
    click_col(&mut tp, w, h, "port");
    assert!(text(&render(&tp, w, h, ColorDepth::None, &UNICODE)).contains("PORT ▲"));
    click_col(&mut tp, w, h, "port");
    assert!(text(&render(&tp, w, h, ColorDepth::None, &UNICODE)).contains("PORT ▼"));

    press(&mut app, &["9"]);
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("RECOVER ▼"));
    click_col(&mut app, w, h, "recover");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("RECOVER ▲"));
    click_col(&mut app, w, h, "recover");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("RECOVER ▼"));
    click_col(&mut app, w, h, "target");
    assert!(text(&render(&app, w, h, ColorDepth::None, &UNICODE)).contains("TARGET ▲"));
}
