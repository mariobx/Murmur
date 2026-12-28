#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use murmur_gui::{AccentPreset, MurmurApp};
use rust_glass::headless::Headless;
use rust_glass::input::Event;
use rust_glass::prelude::{App, Context, FrameInfo, Icon, TextStyle, Weight, rect, region, vec2};
use tempfile::TempDir;

struct RenderStats {
    width: u32,
    height: u32,
    luma_mean: f64,
    luma_std: f64,
    luma_min: u8,
    luma_max: u8,
    distinct_colors: usize,
    wants_repaint_after_settle: bool,
    ui_ms: f32,
    gpu_ms: f32,
}

fn screenshot_output_dir() -> (PathBuf, Option<TempDir>) {
    if let Ok(val) = std::env::var("MURMUR_SCREENSHOT_DIR")
        && !val.trim().is_empty()
    {
        return (PathBuf::from(val), None);
    }
    let dir = tempfile::tempdir().expect("create temporary screenshot directory");
    let path = dir.path().to_path_buf();
    (path, Some(dir))
}

fn pixel_luma(px: &[u8]) -> f64 {
    0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64
}

fn save_and_verify_png(
    path: &Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (f64, f64, u8, u8, usize) {
    assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create screenshot dir");
    }

    let file = File::create(path).expect("create png");
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header().expect("write png header");
    png_writer.write_image_data(rgba).expect("write png data");
    drop(png_writer);

    // Decode back via png crate to guarantee integrity.
    let decoder = png::Decoder::new(std::io::BufReader::new(File::open(path).expect("reopen png")));
    let mut reader = decoder.read_info().expect("read png info");
    let mut decoded = vec![0u8; reader.output_buffer_size().expect("buf size")];
    let info = reader.next_frame(&mut decoded).expect("decode png");
    assert_eq!(info.width, width);
    assert_eq!(info.height, height);
    let bytes = &decoded[..info.buffer_size()];
    assert_eq!(bytes.len(), rgba.len());

    let n = (width as usize) * (height as usize);
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    let mut seen = std::collections::HashSet::<u32>::new();

    for px in bytes.as_chunks::<4>().0 {
        let luma = pixel_luma(px);
        sum += luma;
        sum_sq += luma * luma;
        let lu = luma.round().clamp(0.0, 255.0) as u8;
        if lu < min_l {
            min_l = lu;
        }
        if lu > max_l {
            max_l = lu;
        }
        if seen.len() < 4096 {
            let key = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32);
            seen.insert(key);
        }
    }

    let mean = sum / n as f64;
    let var = (sum_sq / n as f64 - mean * mean).max(0.0);
    let std = var.sqrt();

    assert!(
        std > 5.0 && max_l.saturating_sub(min_l) > 40 && seen.len() > 32,
        "Rendered PNG {} looks blank/uniform: mean={mean:.2}, std={std:.2}, range=[{min_l},{max_l}], distinct={}",
        path.display(),
        seen.len()
    );

    (mean, std, min_l, max_l, seen.len())
}

fn render_case(
    out_dir: &Path,
    name: &str,
    tab: usize,
    preset: AccentPreset,
    width: u32,
    height: u32,
) -> (PathBuf, RenderStats, Vec<u8>) {
    let mut h = Headless::new(width, height, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(tab);
    app.set_accent_preset(preset);
    app.setup(&mut h.ctx);
    h.settle(&mut app, 2.0);
    let wants_repaint = h.ctx.wants_repaint();
    let rgba = h.pixels();
    let out_path = out_dir.join(name);
    let (luma_mean, luma_std, luma_min, luma_max, distinct_colors) =
        save_and_verify_png(&out_path, width, height, &rgba);
    let gpu_ms = h.info.gpu.gpu_ms_last.unwrap_or(-1.0);
    println!(
        "RENDERED {name} ({width}x{height}): mean={luma_mean:.2} std={luma_std:.2} range=[{luma_min},{luma_max}] distinct>={distinct_colors} wants_repaint={wants_repaint} ui_ms={:.2} gpu_ms={gpu_ms:.2} gpu={}",
        h.info.ui_ms,
        h.describe()
    );
    (
        out_path,
        RenderStats {
            width,
            height,
            luma_mean,
            luma_std,
            luma_min,
            luma_max,
            distinct_colors,
            wants_repaint_after_settle: wants_repaint,
            ui_ms: h.info.ui_ms,
            gpu_ms,
        },
        rgba,
    )
}

fn assert_oled_black_gutters(name: &str, rgba: &[u8], width: u32, height: u32) {
    let samples = [
        (3u32, height - 4),
        (width - 4, height - 4),
        (3u32, height / 2),
        (width - 4, height / 2),
    ];
    for (x, y) in samples {
        let idx = ((y * width + x) * 4) as usize;
        let luma = pixel_luma(&rgba[idx..idx + 4]);
        assert!(
            luma < 10.0,
            "{name}: expected pure OLED dark gutter at ({x},{y}), got luma={luma:.2} rgb={:?}",
            &rgba[idx..idx + 3]
        );
    }
}

fn diff_fraction(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let total = a.len() / 4;
    let mut changed = 0usize;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let dr = pa[0].abs_diff(pb[0]);
        let dg = pa[1].abs_diff(pb[1]);
        let db = pa[2].abs_diff(pb[2]);
        if dr > 8 || dg > 8 || db > 8 {
            changed += 1;
        }
    }
    changed as f64 / total as f64
}

fn band_activity(rgba: &[u8], width: u32, y_start: u32, y_end: u32, x_start: u32, x_end: u32) -> f64 {
    let mut bright = 0usize;
    let mut total = 0usize;
    for y in y_start..y_end {
        for x in x_start..x_end {
            let idx = ((y * width + x) * 4) as usize;
            if pixel_luma(&rgba[idx..idx + 4]) > 24.0 {
                bright += 1;
            }
            total += 1;
        }
    }
    bright as f64 / total.max(1) as f64
}

/// Measures the exact top-tab button rectangles using the same `TextStyle`s
/// and padding as `draw_top_tab_bar` in `murmur_gui::theme`.
struct MeasureTabsApp {
    measured: bool,
    bar_width: f32,
    btn_ranges: [(f32, f32); 6],
}

impl Default for MeasureTabsApp {
    fn default() -> Self {
        Self {
            measured: false,
            bar_width: 0.0,
            btn_ranges: [(0.0, 0.0); 6],
        }
    }
}

impl App for MeasureTabsApp {
    fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
        if self.measured {
            return;
        }
        let tabs: [(Icon, &str, Option<usize>); 6] = [
            (Icon::Flash, "Slots", Some(4)),
            (Icon::Eye, "Swarm", None),
            (Icon::Sliders, "Performance", None),
            (Icon::Layers, "Models", Some(9)),
            (Icon::Link, "Providers", Some(3)),
            (Icon::Search, "Traces", Some(42)),
        ];
        region(ctx, "measure_tabs", rect(0.0, 0.0, 1280.0, 800.0), |ui| {
            let active_st = TextStyle::new(12.0).weight(Weight::Semibold);
            let count_st = TextStyle::new(10.5).weight(Weight::Medium).mono();
            let pad_outer = 3.0;
            let gap = 3.0;
            let mut x = pad_outer;
            for (idx, (_, label, count)) in tabs.iter().enumerate() {
                let l_lay = ui.layout_text(label, &active_st);
                let mut bw = 11.0 + 13.0 + 6.0 + l_lay.size.x + 11.0;
                if let Some(n) = count {
                    let c_lay = ui.layout_text(&n.to_string(), &count_st);
                    bw += 6.0 + c_lay.size.x;
                }
                self.btn_ranges[idx] = (x, x + bw);
                x += bw + gap;
            }
            self.bar_width = x - gap + pad_outer;
        });
        self.measured = true;
    }
}

#[test]
fn render_all_tabs_themes_and_compact_size() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();
    let cases = [
        ("tab_0_slots.png", 0, AccentPreset::ProMonochrome, 1280, 800),
        (
            "tab_2_performance.png",
            2,
            AccentPreset::ProMonochrome,
            1280,
            800,
        ),
        (
            "tab_3_models.png",
            3,
            AccentPreset::ProMonochrome,
            1280,
            800,
        ),
        (
            "tab_4_providers.png",
            4,
            AccentPreset::ProMonochrome,
            1280,
            800,
        ),
        (
            "tab_5_traces.png",
            5,
            AccentPreset::ProMonochrome,
            1280,
            800,
        ),
        (
            "tab_5_traces_960x640.png",
            5,
            AccentPreset::ProMonochrome,
            960,
            640,
        ),
        (
            "tab_2_performance_amber.png",
            2,
            AccentPreset::NocturnalAmber,
            1280,
            800,
        ),
        (
            "tab_2_performance_960x640.png",
            2,
            AccentPreset::ProMonochrome,
            960,
            640,
        ),
    ];

    let mut repaint_stuck = Vec::new();
    for (name, tab, preset, w, h) in cases {
        let (_path, stats, rgba) = render_case(&out_dir, name, tab, preset, w, h);
        assert_eq!(stats.width, w);
        assert_eq!(stats.height, h);
        assert!(stats.luma_std > 5.0);
        if preset.is_monochrome() {
            assert_oled_black_gutters(name, &rgba, w, h);
        }
        if name == "tab_2_performance_960x640.png" {
            let row1 = band_activity(&rgba, w, 18, 52, 24, w - 24);
            let row2 = band_activity(&rgba, w, 63, 97, 180, w - 180);
            println!(
                "COMPACT_HEADER 960x640: row1_activity={row1:.3} row2_activity={row2:.3}"
            );
            assert!(
                row1 > 0.04 && row2 > 0.08,
                "Expected 2-row top header bar at 960x640 (row1={row1:.3}, row2={row2:.3})"
            );
        }
        if stats.wants_repaint_after_settle {
            repaint_stuck.push(name);
        }
        assert!(stats.distinct_colors > 32);
        let _ = (
            stats.luma_mean,
            stats.luma_min,
            stats.luma_max,
            stats.ui_ms,
            stats.gpu_ms,
        );
    }

    assert!(
        repaint_stuck.is_empty(),
        "Runaway repaint detected after settle(2.0) on: {repaint_stuck:?}"
    );
}

#[test]
fn render_tab_2_settings_scrolled() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();
    let (width, height) = (1280, 800);
    let mut h = Headless::new(width, height, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(3);
    app.set_accent_preset(AccentPreset::ProMonochrome);
    app.setup(&mut h.ctx);
    h.settle(&mut app, 2.0);

    // Move pointer into the scroll view and scroll down toward the settings decks.
    h.step(
        &mut app,
        1.0 / 60.0,
        &[Event::PointerMoved(vec2(640.0, 400.0))],
    );
    for _ in 0..8 {
        h.step(
            &mut app,
            1.0 / 60.0,
            &[Event::Scroll(vec2(0.0, -400.0))],
        );
    }
    h.settle(&mut app, 2.0);
    let wants_repaint = h.ctx.wants_repaint();
    let rgba = h.pixels();
    assert_oled_black_gutters("tab_2_settings_scrolled.png", &rgba, width, height);
    let out_path = out_dir.join("tab_2_settings_scrolled.png");
    let (luma_mean, luma_std, luma_min, luma_max, distinct_colors) =
        save_and_verify_png(&out_path, width, height, &rgba);
    println!(
        "RENDERED tab_2_settings_scrolled.png ({width}x{height}): mean={luma_mean:.2} std={luma_std:.2} range=[{luma_min},{luma_max}] distinct>={distinct_colors} wants_repaint={wants_repaint} ui_ms={:.2} gpu_ms={:.2} gpu={}",
        h.info.ui_ms,
        h.info.gpu.gpu_ms_last.unwrap_or(-1.0),
        h.describe()
    );
    assert!(
        !wants_repaint,
        "Runaway repaint detected on tab_2_settings_scrolled.png"
    );
}

#[test]
fn interactive_top_tab_bar_switching_and_no_bottom_bar() {
    let (width, height) = (1280u32, 800u32);

    // Capture reference frames for each tab via direct MurmurApp initialization.
    // Put Swarm (tab 1) in calm idle mode so cross-tab pixel diffs stay deterministic.
    let mut refs: Vec<Vec<u8>> = Vec::with_capacity(6);
    for tab in 0..6 {
        let mut h = Headless::new(width, height, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(tab);
        app.swarm_reset_idle();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut h.ctx);
        h.settle(&mut app, 2.0);
        refs.push(h.pixels());
    }

    // Measure exact tab bar button geometry using rust-glass text layout metrics.
    let mut measure_host = Headless::new(width, height, 1.0).expect("headless measure host");
    let mut measurer = MeasureTabsApp::default();
    measure_host.step(&mut measurer, 1.0 / 60.0, &[]);
    assert!(measurer.measured);

    // Compute exact tab bar x matching app.rs clamp logic (`left_rect.max.x + 12.0` .. `right_rect.min.x - 12.0`).
    let ideal_bar_left = (width as f32) * 0.5 - measurer.bar_width * 0.5;
    let tab_center_y = 39.0f32;
    let tab_centers: [f32; 6] = std::array::from_fn(|i| {
        let (x0, x1) = measurer.btn_ranges[i];
        ideal_bar_left + (x0 + x1) * 0.5
    });
    println!(
        "TOP_TAB_BAR (1280x800): bar_width={:.1} ideal_left={:.1} centers={tab_centers:?} y={tab_center_y}",
        measurer.bar_width, ideal_bar_left
    );

    let mut h = Headless::new(width, height, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(0);
    app.swarm_reset_idle();
    app.set_accent_preset(AccentPreset::ProMonochrome);
    app.setup(&mut h.ctx);
    h.settle(&mut app, 2.0);
    assert!(
        diff_fraction(&h.pixels(), &refs[0]) < 0.01,
        "Initial frame should match tab 0 (Slots)"
    );

    let click_tab = |h: &mut Headless, app: &mut MurmurApp, x: f32, y: f32| -> Vec<u8> {
        let pos = vec2(x, y);
        h.step(app, 1.0 / 60.0, &[Event::PointerMoved(pos)]);
        h.step(app, 1.0 / 60.0, &[Event::PointerDown]);
        h.step(app, 1.0 / 60.0, &[Event::PointerUp]);
        // Park pointer in neutral corner so hover state does not skew pixel diff.
        h.step(app, 1.0 / 60.0, &[Event::PointerMoved(vec2(4.0, 4.0))]);
        h.settle(app, 2.0);
        h.pixels()
    };

    let sequence = [
        (1usize, "Swarm", 0usize),
        (2usize, "Performance", 1usize),
        (3usize, "Models", 2usize),
        (4usize, "Providers", 3usize),
        (5usize, "Traces", 4usize),
    ];

    for (target, label, prev) in sequence {
        let frame = click_tab(&mut h, &mut app, tab_centers[target], tab_center_y);
        let d_target = diff_fraction(&frame, &refs[target]);
        let d_prev = diff_fraction(&frame, &refs[prev]);
        println!(
            "CLICK_TOP_TAB {label} ({:.1},{tab_center_y:.1}): diff_vs_target={d_target:.4} diff_vs_prev={d_prev:.4}",
            tab_centers[target]
        );
        if d_target >= 0.02 {
            let mut min_x = width;
            let mut max_x = 0u32;
            let mut min_y = height;
            let mut max_y = 0u32;
            let mut count = 0usize;
            for y in 0..height {
                for x in 0..width {
                    let i = ((y * width + x) * 4) as usize;
                    let pa = &frame[i..i + 4];
                    let pb = &refs[target][i..i + 4];
                    if pa[0].abs_diff(pb[0]) > 8 || pa[1].abs_diff(pb[1]) > 8 || pa[2].abs_diff(pb[2]) > 8 {
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                        count += 1;
                    }
                }
            }
            let d_vs_all: Vec<f64> = (0..6).map(|t| diff_fraction(&frame, &refs[t])).collect();
            println!(
                "DIFF_DIAG {label}: count={count} bbox=({min_x},{min_y})..({max_x},{max_y}) diff_vs_tabs={d_vs_all:.4?} last_partial={} wants_repaint={}",
                h.last_frame_partial(),
                h.ctx.wants_repaint()
            );
        }
        assert!(
            d_target < 0.02,
            "Clicking top tab '{label}' at ({:.1},{tab_center_y}) did not match tab {target} reference (diff={d_target:.4})",
            tab_centers[target]
        );
        assert!(
            d_prev > 0.05,
            "Clicking top tab '{label}' did not substantially change frame from tab {prev} (diff={d_prev:.4})"
        );
    }

    // Probe the bottom edge where a bottom tab bar used to live: clicks must NOT switch tabs.
    for x in [320.0f32, 520.0, 720.0, 920.0] {
        let frame = click_tab(&mut h, &mut app, x, (height - 28) as f32);
        let d_traces = diff_fraction(&frame, &refs[5]);
        assert!(
            d_traces < 0.02,
            "Bottom click at ({x}, {}) unexpectedly altered Traces view (diff={d_traces:.4}) — bottom tab bar may still exist!",
            height - 28
        );
    }
    println!("NO_BOTTOM_BAR_CHECK: 4 bottom-edge clicks left Traces view unchanged");

    // Click back to Slots (tab 0) via the top tab bar.
    let frame_slots = click_tab(&mut h, &mut app, tab_centers[0], tab_center_y);
    let d_slots = diff_fraction(&frame_slots, &refs[0]);
    let d_traces = diff_fraction(&frame_slots, &refs[5]);
    println!(
        "CLICK_TOP_TAB Slots ({:.1},{tab_center_y:.1}): diff_vs_target={d_slots:.4} diff_vs_prev={d_traces:.4}",
        tab_centers[0]
    );
    assert!(
        d_slots < 0.02 && d_traces > 0.05,
        "Clicking top tab 'Slots' did not return to tab 0 (d_slots={d_slots:.4}, d_traces={d_traces:.4})"
    );
    assert!(
        !h.ctx.wants_repaint(),
        "Runaway repaint detected after interactive top-tab switching"
    );
}

#[test]
fn render_providers_scrolled_and_compact() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();
    let (width, height) = (1280u32, 800u32);
    let mut h = Headless::new(width, height, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(4);
    app.set_accent_preset(AccentPreset::ProMonochrome);
    app.setup(&mut h.ctx);
    h.settle(&mut app, 2.0);
    let before = h.pixels();

    h.step(
        &mut app,
        1.0 / 60.0,
        &[Event::PointerMoved(vec2(640.0, 400.0))],
    );
    for _ in 0..8 {
        h.step(&mut app, 1.0 / 60.0, &[Event::Scroll(vec2(0.0, -400.0))]);
    }
    h.settle(&mut app, 2.0);

    let wants_repaint = h.ctx.wants_repaint();
    let after = h.pixels();
    let changed = diff_fraction(&before, &after);
    assert!(
        changed > 0.01,
        "Expected scrolling Providers tab to reveal lower Connect Apps & SDKs card (diff={changed:.4})"
    );
    assert_oled_black_gutters("tab_4_providers_scrolled.png", &after, width, height);
    let out_path = out_dir.join("tab_4_providers_scrolled.png");
    let (luma_mean, luma_std, luma_min, luma_max, distinct_colors) =
        save_and_verify_png(&out_path, width, height, &after);
    println!(
        "RENDERED tab_4_providers_scrolled.png ({width}x{height}): diff={changed:.3} mean={luma_mean:.2} std={luma_std:.2} range=[{luma_min},{luma_max}] distinct>={distinct_colors} wants_repaint={wants_repaint}"
    );
    assert!(
        !wants_repaint,
        "Runaway repaint detected on tab_4_providers_scrolled.png"
    );
}

#[test]
fn render_connected_question() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();
    let (w, h) = (1280u32, 800u32);
    let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(1);
    app.swarm_preview_question(false);
    app.set_accent_preset(AccentPreset::ProMonochrome);
    app.setup(&mut host.ctx);
    for _ in 0..16 {
        host.step(&mut app, 1.0 / 60.0, &[]);
    }
    let compact = host.pixels();
    let badge = "swarm_question_compact.png";
    assert_oled_black_gutters(badge, &compact, w, h);
    save_and_verify_png(&out_dir.join(badge), w, h, &compact);

    // A lone idle core leaves the space to its right clear for the question.
    // Locate the visible badge there independently of the layout code.
    let mut rows = (200..620)
        .filter(|&y| max_band_luma(&compact, w, y, y + 1, 820, 910) > 64.0);
    let top = rows.next().expect("missing question beside the live core");
    let bottom = rows.next_back().expect("question badge has no height");
    let center = vec2(865.0, (top + bottom) as f32 * 0.5);
    // The space between the agent and question must carry a continuous wire.
    let wire_visible = |rgba: &[u8]| (765..795).all(|x|
        max_band_luma(rgba, w, top, bottom, x, x + 1) > 48.);
    assert!(wire_visible(&compact), "detached badge");
    for event in [
        Event::PointerMoved(center),
        Event::PointerDown,
        Event::PointerUp,
        Event::PointerMoved(vec2(4.0, 4.0)),
    ] {
        host.step(&mut app, 1.0 / 60.0, &[event]);
    }
    for _ in 0..16 {
        host.step(&mut app, 1.0 / 60.0, &[]);
    }
    let expanded = host.pixels();
    assert!(wire_visible(&expanded), "detached expanded question");
    let panel = "swarm_question_expanded.png";
    assert_oled_black_gutters(panel, &expanded, w, h);
    save_and_verify_png(&out_dir.join(panel), w, h, &expanded);
    assert!(
        region_diff_fraction(&compact, &expanded, w, 200, 700, 790, 1170) > 0.1,
        "clicking the badge at {center:?} did not expand the question"
    );
}

#[test]
fn render_swarm_all_states_and_inspectors() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();

    // 1. Active multi-node + 4-thread filaments + brand emblems + flying prompt + sparks at 1280x800 & 960x640
    for (name, w, h) in [
        ("swarm_active_1280x800.png", 1280u32, 800u32),
        ("swarm_active_960x640.png", 960u32, 640u32),
    ] {
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..24 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        assert_oled_black_gutters(name, &rgba, w, h);
        let out_path = out_dir.join(name);
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED {name} ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
    }

    // 2. Idle living breathing Liquid Glass Core
    {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.swarm_reset_idle();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        assert_oled_black_gutters("swarm_idle_core.png", &rgba, w, h);
        let out_path = out_dir.join("swarm_idle_core.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED swarm_idle_core.png ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
    }

    // 3. Quick-Timelapse Replay mode with slim 38pt floating Liquid Glass scrubber
    {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.swarm_enter_replay_demo();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..28 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        assert_oled_black_gutters("swarm_replay_scrubber.png", &rgba, w, h);
        let out_path = out_dir.join("swarm_replay_scrubber.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED swarm_replay_scrubber.png ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
    }

    // 4. All 3 Click-Everywhere Right-Side Liquid Glass Inspectors (Core, Wire, Pod)
    type SelectFn = fn(&mut MurmurApp);
    let inspector_cases: [(&str, SelectFn); 3] = [
        ("swarm_inspector_core.png", MurmurApp::swarm_select_core),
        ("swarm_inspector_wire.png", MurmurApp::swarm_select_first_wire),
        ("swarm_inspector_pod.png", MurmurApp::swarm_select_first_pod),
    ];
    let mut prev_pixels: Option<Vec<u8>> = None;
    for (name, select_fn) in inspector_cases {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        select_fn(&mut app);
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..30 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        assert_oled_black_gutters(name, &rgba, w, h);
        let out_path = out_dir.join(name);
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED {name} ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
        if let Some(ref prev) = prev_pixels {
            let d = diff_fraction(prev, &rgba);
            assert!(
                d > 0.01,
                "Expected distinct inspector content on {name} (diff={d:.4})"
            );
        }
        prev_pixels = Some(rgba);
    }

    // 5. Interactive pan & zoom camera check on Swarm canvas (verifies Auto-Fit yields on manual zoom)
    {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let before = host.pixels();
        host.step(&mut app, 1.0 / 60.0, &[Event::PointerMoved(vec2(640.0, 440.0))]);
        for _ in 0..4 {
            host.step(&mut app, 1.0 / 60.0, &[Event::Scroll(vec2(0.0, 120.0))]);
        }
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let after = host.pixels();
        let d = diff_fraction(&before, &after);
        assert!(
            d > 0.02,
            "Expected scroll zoom on Swarm canvas to visibly transform graph (diff={d:.4})"
        );
    }

    // 6. Elastic Multi-Core + Chained Sub-Orchestrator (`Antigravity` + `Claude Code` -> `Kimi` -> `Gemini`)
    {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.swarm_seed_multicore_demo();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..24 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        assert_oled_black_gutters("swarm_multicore.png", &rgba, w, h);
        let out_path = out_dir.join("swarm_multicore.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED swarm_multicore.png ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
    }

    // 7. First-Run 3-Step Apple Dark Liquid Glass Setup Wizard (all 3 steps visually verified)
    for (step, name) in [
        (0usize, "wizard_step1_local_engines.png"),
        (1usize, "wizard_step2_cloud_byok.png"),
        (2usize, "wizard_step3_orchestrator.png"),
    ] {
        let (w, h) = (1280u32, 800u32);
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.open_wizard_for_demo(step);
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let rgba = host.pixels();
        let out_path = out_dir.join(name);
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &rgba);
        println!(
            "RENDERED {name} ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
    }
}

fn max_band_luma(rgba: &[u8], width: u32, y_start: u32, y_end: u32, x_start: u32, x_end: u32) -> f64 {
    let mut max_l = 0.0f64;
    for y in y_start..y_end {
        for x in x_start..x_end {
            let idx = ((y * width + x) * 4) as usize;
            let l = pixel_luma(&rgba[idx..idx + 4]);
            if l > max_l {
                max_l = l;
            }
        }
    }
    max_l
}

fn region_diff_fraction(
    a: &[u8],
    b: &[u8],
    width: u32,
    y_start: u32,
    y_end: u32,
    x_start: u32,
    x_end: u32,
) -> f64 {
    let mut changed = 0usize;
    let mut total = 0usize;
    for y in y_start..y_end {
        for x in x_start..x_end {
            let idx = ((y * width + x) * 4) as usize;
            let pa = &a[idx..idx + 4];
            let pb = &b[idx..idx + 4];
            if pa[0].abs_diff(pb[0]) > 4 || pa[1].abs_diff(pb[1]) > 4 || pa[2].abs_diff(pb[2]) > 4 {
                changed += 1;
            }
            total += 1;
        }
    }
    changed as f64 / total.max(1) as f64
}

#[test]
fn render_swarm_visual_invariants_pixel_checks() {
    let (out_dir, _tmp_guard) = screenshot_output_dir();
    let (w, h) = (1280u32, 800u32);
    let cx = w / 2;
    let cy = h / 2;

    // 1. Core Circle Containment (No Leaking Mode Badge Text) + marquee motion check
    {
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.swarm_seed_long_badge_idle();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..10 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let frame_10 = host.pixels();
        for _ in 0..10 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let frame_20 = host.pixels();
        assert_oled_black_gutters("swarm_inv_long_badge.png", &frame_20, w, h);
        let out_path = out_dir.join("swarm_inv_long_badge.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &frame_20);
        println!(
            "RENDERED swarm_inv_long_badge.png ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );

        // Strictly outside the centered Core's outer Google wave ring (`CORE_SIZE=176`, Auto-Fit ~1.2x
        // puts the wave ring at ~114px radius) at the badge Y-level.
        let badge_y0 = cy.saturating_sub(50);
        let badge_y1 = cy.saturating_add(70);
        let left_max = max_band_luma(&frame_20, w, badge_y0, badge_y1, 24, cx - 126);
        let right_max = max_band_luma(&frame_20, w, badge_y0, badge_y1, cx + 126, w - 24);
        println!(
            "CORE_CONTAINMENT: left_max_luma={left_max:.2} right_max_luma={right_max:.2}"
        );
        assert!(
            left_max < 18.0,
            "Long Core badge leaked left of Core rim (max_luma={left_max:.2} >= 18.0)"
        );
        assert!(
            right_max < 18.0,
            "Long Core badge leaked right of Core rim (max_luma={right_max:.2} >= 18.0)"
        );

        // Advance to frame 40 and confirm the marquee/pill band animates.
        for _ in 0..20 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let frame_40 = host.pixels();
        let pill_diff = region_diff_fraction(&frame_10, &frame_40, w, cy - 60, cy + 80, cx - 95, cx + 95);
        println!("CORE_MARQUEE_ANIM: pill_diff_f10_vs_f40={pill_diff:.5}");
        assert!(
            pill_diff > 0.0,
            "Expected Core pill/marquee animation between frame 10 and frame 40 (diff={pill_diff:.5})"
        );
    }

    // 2. 40% Zoom Spark Pill Visibility (No Bare Disconnected Tether Lines)
    {
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let before = host.pixels();
        // Zoom out toward ~40% using scroll wheel events at canvas center.
        host.step(&mut app, 1.0 / 60.0, &[Event::PointerMoved(vec2(640.0, 440.0))]);
        for _ in 0..12 {
            host.step(&mut app, 1.0 / 60.0, &[Event::Scroll(vec2(0.0, -180.0))]);
        }
        for _ in 0..16 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let zoomed_out = host.pixels();
        assert_oled_black_gutters("swarm_inv_zoom_40pct.png", &zoomed_out, w, h);
        let out_path = out_dir.join("swarm_inv_zoom_40pct.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &zoomed_out);
        let d = diff_fraction(&before, &zoomed_out);
        let center_activity = band_activity(&zoomed_out, w, cy - 160, cy + 160, cx - 260, cx + 260);
        println!(
            "RENDERED swarm_inv_zoom_40pct.png ({w}x{h}): diff={d:.4} center_activity={center_activity:.4} mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct}"
        );
        assert!(
            d > 0.01 && center_activity > 0.005,
            "Expected zoomed-out Swarm scene to transform and remain visibly populated (diff={d:.4}, center_activity={center_activity:.4})"
        );
    }

    // 3. Multi-Core + Task Cards + Live Animated Motion Verification
    {
        let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
        let mut app = MurmurApp::with_demo_data(1);
        app.swarm_seed_multicore_demo();
        app.set_accent_preset(AccentPreset::ProMonochrome);
        app.setup(&mut host.ctx);
        for _ in 0..20 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let frame_a = host.pixels();
        assert_oled_black_gutters("swarm_inv_multicore.png", &frame_a, w, h);
        let out_path = out_dir.join("swarm_inv_multicore.png");
        let (mean, std, min_l, max_l, distinct) = save_and_verify_png(&out_path, w, h, &frame_a);
        // Verify distinct non-black Liquid Glass pixels and zero viewport clipping on outer side margins.
        let left_edge_max = max_band_luma(&frame_a, w, 120, h - 80, 0, 8);
        let right_edge_max = max_band_luma(&frame_a, w, 120, h - 80, w - 8, w);
        println!(
            "RENDERED swarm_inv_multicore.png ({w}x{h}): mean={mean:.2} std={std:.2} range=[{min_l},{max_l}] distinct>={distinct} left_edge_max={left_edge_max:.2} right_edge_max={right_edge_max:.2}"
        );
        assert!(
            distinct >= 128 && left_edge_max < 24.0 && right_edge_max < 24.0,
            "Expected rich multi-core Liquid Glass pixels with unclipped margins (distinct={distinct}, left_edge_max={left_edge_max:.2}, right_edge_max={right_edge_max:.2})"
        );

        // Tick 20 frames and confirm live animated pixel motion (flowing wires + heartbeat beads).
        for _ in 0..20 {
            host.step(&mut app, 1.0 / 60.0, &[]);
        }
        let frame_b = host.pixels();
        let motion = diff_fraction(&frame_a, &frame_b);
        println!("MULTICORE_MOTION: diff_fraction_20_frames={motion:.5}");
        assert!(
            motion > 0.001,
            "Expected live animated pixel motion over 20 frames on multicore demo (diff={motion:.5})"
        );
    }
}

#[test]
fn render_project_account_picker() {
    let (out, _guard) = screenshot_output_dir();
    let (w, h) = (1280, 800);
    let mut host = Headless::new(w, h, 1.0).expect("headless GPU host");
    let mut app = MurmurApp::with_demo_data(4);
    app.set_accent_preset(AccentPreset::ProMonochrome);
    app.setup(&mut host.ctx);
    host.settle(&mut app, 2.0);
    let mut before = host.pixels();
    for (name, x, y) in [
        ("agent_profile", 195.0, 109.0),
        ("agent_vendors", 245.0, 216.0),
    ] {
        for event in [Event::PointerMoved(vec2(x, y)), Event::PointerDown, Event::PointerUp] {
            host.step(&mut app, 1.0 / 60.0, &[event]);
        }
        host.settle(&mut app, 1.0);
        let after = host.pixels();
        save_and_verify_png(&out.join(format!("{name}.png")), w, h, &after);
        assert!(diff_fraction(&before, &after) > 0.005, "{name} did not open");
        before = after;
    }
    host.step(&mut app, 1.0 / 60.0, &[Event::PointerMoved(vec2(270.0, 316.0))]);
    for _ in 0..5 {
        host.step(&mut app, 1.0 / 60.0, &[Event::Scroll(vec2(0.0, -220.0))]);
    }
    host.settle(&mut app, 1.0);
    let after = host.pixels();
    save_and_verify_png(&out.join("agent_vendors_end.png"), w, h, &after);
    assert!(diff_fraction(&before, &after) > 0.002, "Expected the later vendors to be reachable");
}
