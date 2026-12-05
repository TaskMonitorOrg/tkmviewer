//! Shared drawing helpers: btop-style boxes and meters, live time plots,
//! and number formatting.

use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Ui, Vec2};
use egui_plot::{Corner, GridMark, HoverPosition, Legend, Line, Plot, PlotPoints};

use crate::sample::TimeSource;

pub mod color {
    use egui::Color32;
    pub const ACCENT: Color32 = Color32::from_rgb(0x5f, 0xd7, 0xff);
    pub const TITLE: Color32 = Color32::from_rgb(0xee, 0xee, 0xee);
    pub const DIM: Color32 = Color32::from_rgb(0x8a, 0x8f, 0x98);
    pub const BOX: Color32 = Color32::from_rgb(0x3a, 0x40, 0x4a);
    pub const PANEL_BG: Color32 = Color32::from_rgb(0x16, 0x19, 0x1e);
    pub const BG: Color32 = Color32::from_rgb(0x0f, 0x11, 0x14);
    pub const GREEN: Color32 = Color32::from_rgb(0x50, 0xd8, 0x7a);
    pub const YELLOW: Color32 = Color32::from_rgb(0xf0, 0xc6, 0x4a);
    pub const RED: Color32 = Color32::from_rgb(0xff, 0x5f, 0x5f);
    pub const BLUE: Color32 = Color32::from_rgb(0x56, 0x9c, 0xff);
    pub const PURPLE: Color32 = Color32::from_rgb(0xb4, 0x8e, 0xff);
    pub const ORANGE: Color32 = Color32::from_rgb(0xff, 0x9f, 0x43);
    pub const CYAN: Color32 = Color32::from_rgb(0x4e, 0xd4, 0xd4);
    pub const PINK: Color32 = Color32::from_rgb(0xff, 0x79, 0xc6);

    pub const SERIES: [Color32; 8] = [CYAN, GREEN, ORANGE, PURPLE, PINK, YELLOW, BLUE, RED];
}

/// Green to yellow to red for a 0..=100 load value.
pub fn load_color(pct: f64) -> Color32 {
    let p = (pct / 100.0).clamp(0.0, 1.0) as f32;
    let (a, b, t) = if p < 0.5 {
        (color::GREEN, color::YELLOW, p * 2.0)
    } else {
        (color::YELLOW, color::RED, (p - 0.5) * 2.0)
    };
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// A titled box, like btop's panels.
pub fn panel<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(color::PANEL_BG)
        .stroke(Stroke::new(1.0, color::BOX))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).color(color::ACCENT).strong());
            ui.add_space(2.0);
            add(ui)
        })
        .inner
}

/// Horizontal meter with a label on the left and value text on the right.
pub fn meter(ui: &mut Ui, label: &str, pct: f64, value: &str) {
    const LABEL_W: f32 = 64.0;
    const VALUE_W: f32 = 190.0;
    ui.horizontal(|ui| {
        ui.add_sized([LABEL_W, 16.0], egui::Label::new(RichText::new(label).monospace().color(color::DIM)).truncate());
        let w = (ui.available_width() - VALUE_W - 8.0).max(30.0);
        bar(ui, w, 12.0, pct);
        ui.add_sized([VALUE_W, 16.0], egui::Label::new(RichText::new(value).monospace().color(color::TITLE)).truncate());
    });
}

/// Bare meter bar of the given size.
pub fn bar(ui: &mut Ui, w: f32, h: f32, pct: f64) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, Color32::from_rgb(0x26, 0x2a, 0x31));
    let frac = (pct / 100.0).clamp(0.0, 1.0) as f32;
    if frac > 0.0 {
        let mut r = rect;
        r.set_width(rect.width() * frac);
        p.rect_filled(r, 2.0, load_color(pct));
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
        TimeSource::Monotonic => fmt_uptime(secs.max(0.0) as u64),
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
        .y_axis_formatter(move |m: GridMark, _r| fmt_axis_value(m.value, unit))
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
            pui.set_plot_bounds_y(0.0..=top);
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
