//! Shared drawing helpers: btop-style boxes and meters, live time plots,
//! and number formatting.

use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Ui, Vec2};
use egui_plot::{Corner, GridMark, HoverPosition, Legend, Line, Plot, PlotPoints};

use crate::sample::TimeSource;

/// Palette for the current theme. Colors are functions because the app
/// follows the OS light/dark setting, which can change while it runs; the
/// accent comes from the OS too (see `platform::accent`).
pub mod color {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use egui::Color32;

    static DARK: AtomicBool = AtomicBool::new(true);
    /// 0xRRGGBB plus 0x1000000 when set.
    static ACCENT: AtomicU32 = AtomicU32::new(0);
    /// Window, card and border colors of the host platform: [dark, light].
    static SURFACES: [[AtomicU32; 3]; 2] = [
        [AtomicU32::new(0x1e1e1e), AtomicU32::new(0x262626), AtomicU32::new(0x3a3a3a)],
        [AtomicU32::new(0xececec), AtomicU32::new(0xf6f6f6), AtomicU32::new(0xd0d0d0)],
    ];

    fn rgb(v: u32) -> Color32 {
        Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
    fn pack(c: Color32) -> u32 {
        (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32
    }

    pub fn set_dark(dark: bool) {
        DARK.store(dark, Ordering::Relaxed);
    }
    pub fn is_dark() -> bool {
        DARK.load(Ordering::Relaxed)
    }
    pub fn set_accent(c: Option<Color32>) {
        ACCENT.store(c.map(|c| pack(c) | 0x100_0000).unwrap_or(0), Ordering::Relaxed);
    }
    /// `[window, card, border]` for dark (`0`) and light (`1`).
    pub fn set_surfaces(dark: [Color32; 3], light: [Color32; 3]) {
        for (i, set) in [dark, light].iter().enumerate() {
            for (j, c) in set.iter().enumerate() {
                SURFACES[i][j].store(pack(*c), Ordering::Relaxed);
            }
        }
    }
    fn surface(j: usize) -> Color32 {
        rgb(SURFACES[usize::from(!is_dark())][j].load(Ordering::Relaxed))
    }
    fn pick(dark: u32, light: u32) -> Color32 {
        rgb(if is_dark() { dark } else { light })
    }

    /// The OS accent color, or a blue that suits the theme.
    pub fn accent() -> Color32 {
        let a = ACCENT.load(Ordering::Relaxed);
        if a != 0 { rgb(a & 0xff_ffff) } else { pick(0x0a84ff, 0x007aff) }
    }
    /// Accent for text: the raw accent can be too dark on dark backgrounds
    /// (or too light on light ones), so it is blended toward the text color.
    pub fn accent_text() -> Color32 {
        let a = accent();
        let toward = if is_dark() { Color32::WHITE } else { Color32::BLACK };
        let lum = (a.r() as u32 * 3 + a.g() as u32 * 6 + a.b() as u32) / 10;
        let t = if is_dark() { if lum < 110 { 0.45 } else { 0.15 } } else if lum > 150 { 0.4 } else { 0.0 };
        a.lerp_to_gamma(toward, t)
    }
    pub fn title() -> Color32 {
        pick(0xf2f2f2, 0x1d1d1f)
    }
    pub fn dim() -> Color32 {
        pick(0x98989d, 0x6e6e73)
    }
    pub fn bg() -> Color32 {
        surface(0)
    }
    pub fn panel_bg() -> Color32 {
        surface(1)
    }
    pub fn border() -> Color32 {
        surface(2)
    }
    /// Unfilled part of meter bars.
    pub fn track() -> Color32 {
        pick(0x3a3a3c, 0xdcdce0)
    }
    pub fn green() -> Color32 {
        pick(0x32d74b, 0x248a3d)
    }
    pub fn yellow() -> Color32 {
        pick(0xffd60a, 0xa05a00)
    }
    pub fn red() -> Color32 {
        pick(0xff453a, 0xd70015)
    }
    pub fn blue() -> Color32 {
        pick(0x0a84ff, 0x0040dd)
    }
    pub fn purple() -> Color32 {
        pick(0xbf5af2, 0x8944ab)
    }
    pub fn orange() -> Color32 {
        pick(0xff9f0a, 0xc93400)
    }
    pub fn cyan() -> Color32 {
        pick(0x64d2ff, 0x0071a4)
    }
    pub fn pink() -> Color32 {
        pick(0xff375f, 0xd30f45)
    }
    /// Distinct colors for chart series.
    pub fn series(i: usize) -> Color32 {
        [cyan, green, orange, purple, pink, yellow, blue, red][i % 8]()
    }
    /// Text drawn on a colored badge (LIVE / SAVED).
    pub fn on_badge() -> Color32 {
        Color32::BLACK
    }
}

/// Green to yellow to red for a 0..=100 load value.
pub fn load_color(pct: f64) -> Color32 {
    let p = (pct / 100.0).clamp(0.0, 1.0) as f32;
    // System green/yellow/red: saturated fills read well on light and dark.
    let (green, yellow, red) = (Color32::from_rgb(0x34, 0xc7, 0x59), Color32::from_rgb(0xff, 0xcc, 0x00), Color32::from_rgb(0xff, 0x3b, 0x30));
    let (a, b, t) = if p < 0.5 { (green, yellow, p * 2.0) } else { (yellow, red, (p - 0.5) * 2.0) };
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// A titled box, like btop's panels.
pub fn panel<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(color::panel_bg())
        .stroke(Stroke::new(1.0, color::border()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).color(color::accent_text()).strong());
            ui.add_space(2.0);
            add(ui)
        })
        .inner
}

/// `load_color` darkened enough to read as text on a light background.
pub fn load_text_color(pct: f64) -> Color32 {
    let c = load_color(pct);
    if color::is_dark() { c } else { c.lerp_to_gamma(Color32::BLACK, 0.4) }
}

/// Height for `time_plot` that fills the rest of the enclosing box.
pub const FILL: f32 = 0.0;

/// A titled box of exactly `height` points, so boxes side by side in a row
/// line up. Charts inside can take the rest with `time_plot(.., FILL, ..)`.
pub fn panel_h<R>(ui: &mut Ui, title: &str, height: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(color::panel_bg())
        .stroke(Stroke::new(1.0, color::border()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            // Frame margins (2 x 8) and stroke (2 x 1) sit outside the content.
            let inner = (height - 18.0).max(40.0);
            ui.set_width(ui.available_width());
            ui.set_min_height(inner);
            ui.set_max_height(inner);
            ui.label(RichText::new(title).color(color::accent_text()).strong());
            ui.add_space(2.0);
            add(ui)
        })
        .inner
}

/// Which kind of session the views show.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    Saved,
}

/// Session mode icon for the session strip: a broadcast mark for a live
/// device, a database cylinder for a recorded session. Hover names it.
pub fn mode_icon(ui: &mut Ui, mode: Mode) -> egui::Response {
    let h = ui.text_style_height(&egui::TextStyle::Body).max(16.0) + 2.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(h * 1.25, h), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let arc = |r: f32, from: f32, to: f32| -> Vec<egui::Pos2> {
        (0..=12).map(|i| from + (to - from) * i as f32 / 12.0).map(|a| c + r * Vec2::angled(a)).collect()
    };
    match mode {
        Mode::Live => {
            let green = Color32::from_rgb(0x34, 0xc7, 0x59);
            let stroke = Stroke::new((h * 0.11).max(1.5), green);
            p.circle_filled(c, h * 0.16, green);
            use std::f32::consts::FRAC_PI_4 as Q;
            for r in [h * 0.32, h * 0.50] {
                for mid in [0.0_f32, std::f32::consts::PI] {
                    p.add(egui::Shape::line(arc(r, mid - Q, mid + Q), stroke));
                }
            }
        }
        Mode::Saved => {
            let amber = Color32::from_rgb(0xff, 0xb3, 0x00);
            let stroke = Stroke::new((h * 0.10).max(1.4), amber);
            let (w, ry) = (h * 0.62, h * 0.13);
            let (top, bot) = (rect.top() + h * 0.18, rect.bottom() - h * 0.18);
            let ell = |y: f32, half: bool| -> Vec<egui::Pos2> {
                let n = 24;
                let end = if half { n / 2 } else { n };
                (0..=end)
                    .map(|i| {
                        let a = std::f32::consts::TAU * i as f32 / n as f32;
                        egui::pos2(c.x + w / 2.0 * a.cos(), y + ry * a.sin())
                    })
                    .collect()
            };
            p.add(egui::Shape::closed_line(ell(top, false), stroke));
            p.add(egui::Shape::line(ell((top + bot) / 2.0, true), stroke));
            p.add(egui::Shape::line(ell(bot, true), stroke));
            p.line_segment([egui::pos2(c.x - w / 2.0, top), egui::pos2(c.x - w / 2.0, bot)], stroke);
            p.line_segment([egui::pos2(c.x + w / 2.0, top), egui::pos2(c.x + w / 2.0, bot)], stroke);
        }
    }
    resp.on_hover_text(match mode {
        Mode::Live => "Live session: streaming from the device",
        Mode::Saved => "Saved session: replayed from the database",
    })
}

/// `path` as a label that fits in `max_w`: the whole path when it fits,
/// else ".../" plus as many trailing components as fit (at least the file
/// name). The full path shows on hover.
pub fn path_label(ui: &mut Ui, path: &std::path::Path, max_w: f32) -> egui::Response {
    let full = path.display().to_string();
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let width = |t: &str| ui.painter().layout_no_wrap(t.to_owned(), font.clone(), Color32::WHITE).size().x;
    let mut shown = full.clone();
    if width(&full) > max_w {
        let sep = std::path::MAIN_SEPARATOR;
        let parts: Vec<String> = path.iter().map(|p| p.to_string_lossy().into_owned()).filter(|p| p != &sep.to_string()).collect();
        shown = parts.last().cloned().unwrap_or_default();
        for k in 1..parts.len() {
            let t = format!("...{sep}{}", parts[parts.len() - k..].join(&sep.to_string()));
            if width(&t) > max_w {
                break;
            }
            shown = t;
        }
    }
    ui.add(egui::Label::new(RichText::new(shown).monospace()).truncate()).on_hover_text(full)
}

/// Width of a button with this text, for laying out a row before adding it.
pub fn button_width(ui: &Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    ui.painter().layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x + 2.0 * ui.spacing().button_padding.x
}

/// Table whose first column takes the spare width while the other columns
/// keep the width of their content (see `stretch_table_at`). `max_h` makes the rows scroll inside
/// that height; without it the table is as tall as its rows.
pub fn stretch_table(
    ui: &mut Ui,
    id: &str,
    headers: &[&str],
    cols: usize,
    rows: usize,
    max_h: Option<f32>,
    cell: impl FnMut(&mut Ui, usize, usize),
) {
    stretch_table_at(ui, id, 0, headers, cols, rows, max_h, cell);
}

/// Table cell padding: 14 pt between columns (egui's default is 8).
pub const TABLE_CELL_MARGIN: Margin = Margin::symmetric(7, 2);

/// Like `stretch_table`, with column `stretch` taking the spare width.
#[allow(clippy::too_many_arguments)]
pub fn stretch_table_at(
    ui: &mut Ui,
    id: &str,
    stretch: usize,
    headers: &[&str],
    cols: usize,
    rows: usize,
    max_h: Option<f32>,
    mut cell: impl FnMut(&mut Ui, usize, usize),
) {
    use egui_extras::{Column, TableBuilder};
    let mut t = TableBuilder::new(ui)
        .id_salt(id)
        .striped(true)
        .cell_margin(TABLE_CELL_MARGIN)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .columns(Column::auto(), stretch.min(cols))
        .column(Column::remainder().at_least(60.0).clip(true))
        .columns(Column::auto(), cols.saturating_sub(stretch + 1));
    t = match max_h {
        Some(h) => t.max_scroll_height(h).auto_shrink([false, true]),
        None => t.vscroll(false),
    };
    let body = |body: egui_extras::TableBody<'_>| {
        body.rows(20.0, rows, |mut row| {
            let r = row.index();
            for c in 0..cols {
                row.col(|ui| cell(ui, r, c));
            }
        });
    };
    if headers.is_empty() {
        t.body(body);
    } else {
        t.header(22.0, |mut h| {
            for c in 0..cols {
                h.col(|ui| {
                    ui.label(RichText::new(headers.get(c).copied().unwrap_or("")).strong().color(color::dim()));
                });
            }
        })
        .body(body);
    }
}

/// Horizontal meter with a label on the left and value text on the right.
pub fn meter(ui: &mut Ui, label: &str, pct: f64, value: &str) {
    const LABEL_W: f32 = 64.0;
    const VALUE_W: f32 = 190.0;
    ui.horizontal(|ui| {
        ui.add_sized([LABEL_W, 16.0], egui::Label::new(RichText::new(label).monospace().color(color::dim())).truncate());
        let w = (ui.available_width() - VALUE_W - 8.0).max(30.0);
        bar(ui, w, 12.0, pct);
        ui.add_sized([VALUE_W, 16.0], egui::Label::new(RichText::new(value).monospace().color(color::title())).truncate());
    });
}

/// Bare meter bar of the given size.
pub fn bar(ui: &mut Ui, w: f32, h: f32, pct: f64) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, color::track());
    let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
    if frac > 0.0 {
        let mut r = rect;
        r.set_width(rect.width() * frac);
        p.rect_filled(r, 3.0, load_color(pct));
    }
}

/// What a view draws: `now` holds the values for tables (latest sample live,
/// the sample at the timeline cursor for a saved session), `hist` holds the
/// series behind the charts. `win` is the chart window from the interval
/// selector; `fast` is the short window of the CPU and memory charts.
pub struct View<'a> {
    pub now: &'a crate::model::Model,
    pub hist: &'a crate::model::Model,
    pub win: PlotWindow,
    pub fast: PlotWindow,
}

/// Time window shown by live plots.
#[derive(Clone, Copy)]
pub struct PlotWindow {
    pub src: TimeSource,
    pub from: f64,
    pub to: f64,
}

pub struct Series<'a> {
    pub name: &'a str,
    pub color: Color32,
    pub pts: Vec<[f64; 2]>,
    pub fill: bool,
}

impl<'a> Series<'a> {
    pub fn new(name: &'a str, color: Color32, pts: Vec<[f64; 2]>) -> Self {
        Self { name, color, pts, fill: false }
    }
    pub fn filled(mut self) -> Self {
        self.fill = true;
        self
    }
}

pub fn fmt_axis_time(src: TimeSource, secs: f64) -> String {
    match src {
        // The device's raw CLOCK_MONOTONIC seconds, as stored in the samples.
        TimeSource::Monotonic => format!("{}", secs.max(0.0).round() as u64),
        _ => chrono::DateTime::from_timestamp(secs as i64, 0)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_default(),
    }
}

/// Live line chart over the current window. `y_max` pins the top (e.g. 100 %).
pub fn time_plot(ui: &mut Ui, id: &str, height: f32, win: PlotWindow, y_max: Option<f64>, unit: &'static str, series: Vec<Series<'_>>) {
    let src = win.src;
    let auto_max = series
        .iter()
        .flat_map(|s| s.pts.iter().map(|p| p[1]))
        .fold(0.0_f64, f64::max);
    let top = y_max.unwrap_or_else(|| nice_ceil(auto_max.max(1e-9) * 1.1));
    let height = if height <= FILL { ui.available_height().max(40.0) } else { height };
    let ui_text_h = ui.text_style_height(&egui::TextStyle::Body);
    Plot::new(id)
        .height(height)
        .legend(Legend::default().position(Corner::LeftTop).background_alpha(0.6))
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show_x(false)
        .y_axis_min_width(36.0)
        .x_axis_formatter(move |m: GridMark, _r| fmt_axis_time(src, m.value))
        .y_axis_formatter(move |m: GridMark, _r| if m.value < 0.0 { String::new() } else { fmt_axis_value(m.value, unit) })
        .label_formatter(move |pos: &HoverPosition<'_>| {
            Some(match pos {
                HoverPosition::NearDataPoint { plot_name, position, .. } => format!(
                    "{plot_name}\n{}\n{}",
                    fmt_axis_time(src, position.x),
                    fmt_axis_value(position.y, unit)
                ),
                HoverPosition::Elsewhere { position } => fmt_axis_time(src, position.x),
            })
        })
        .show(ui, |pui| {
            pui.set_plot_bounds_x(win.from..=win.to.max(win.from + 1.0));
            // Tick labels are centred on their grid line, so the bottom one
            // would hang into the time axis and collide with the first time
            // label. Leave room for half a label below zero.
            let pad = top * (ui_text_h / 2.0 + 2.0) as f64 / (height - 24.0).max(20.0) as f64;
            pui.set_plot_bounds_y(-pad..=top);
            for s in series {
                let mut line = Line::new(s.name, PlotPoints::from(s.pts)).color(s.color).width(1.5);
                if s.fill {
                    line = line.fill(0.0).fill_alpha(0.15);
                }
                pui.line(line);
            }
        });
}

fn nice_ceil(v: f64) -> f64 {
    let exp = v.log10().floor();
    let base = 10f64.powf(exp);
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if v <= m * base {
            return m * base;
        }
    }
    10.0 * base
}

pub fn fmt_axis_value(v: f64, unit: &str) -> String {
    match unit {
        "%" => format!("{v:.0}%"),
        "MiB" => fmt_mib(v),
        "" => fmt_count(v),
        u => format!("{} {u}", fmt_count(v)),
    }
}

pub fn fmt_count(v: f64) -> String {
    let a = v.abs();
    if a >= 1e9 {
        format!("{:.1}G", v / 1e9)
    } else if a >= 1e6 {
        format!("{:.1}M", v / 1e6)
    } else if a >= 1e4 {
        format!("{:.1}k", v / 1e3)
    } else if a >= 100.0 || v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

pub fn fmt_mib(mib: f64) -> String {
    if mib >= 1024.0 * 1024.0 {
        format!("{:.1} TiB", mib / 1024.0 / 1024.0)
    } else if mib >= 1024.0 {
        format!("{:.1} GiB", mib / 1024.0)
    } else if mib >= 10.0 {
        format!("{mib:.0} MiB")
    } else {
        format!("{mib:.1} MiB")
    }
}

/// kB as reported by /proc/meminfo and smaps.
pub fn fmt_kb(kb: u64) -> String {
    if kb < 1024 {
        format!("{kb} KiB")
    } else {
        fmt_mib(kb as f64 / 1024.0)
    }
}

pub fn fmt_bytes(b: u64) -> String {
    fmt_kb(b / 1024)
}

pub fn fmt_uptime(s: u64) -> String {
    let (d, h, m, s) = (s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60);
    if d > 0 {
        format!("{d}d {h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

pub fn fmt_epoch(s: u64) -> String {
    if s == 0 {
        return "—".into();
    }
    chrono::DateTime::from_timestamp(s as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| s.to_string())
}

pub fn fmt_interval(d: std::time::Duration) -> String {
    let ms = d.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// Clock ticks (USER_HZ = 100) as h:mm:ss.cc
pub fn fmt_ticks(t: u64) -> String {
    let secs = t / 100;
    format!("{}.{:02}", fmt_uptime(secs), t % 100)
}

/// Clickable column header that toggles sort.
pub fn sort_header<T: PartialEq + Copy>(ui: &mut Ui, label: &str, col: T, sort: &mut T, desc: &mut bool) {
    let arrow = if *sort == col { if *desc { " v" } else { " ^" } } else { "" };
    let resp = ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).strong()).frame(false));
    if resp.clicked() {
        if *sort == col {
            *desc = !*desc;
        } else {
            *sort = col;
            *desc = true;
        }
    }
}
