// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared drawing helpers: btop-style boxes and meters, live time plots,
//! and number formatting.
//!
//! # See also
//! - egui widgets and layout: <https://docs.rs/egui>
//! - egui_plot (charts): <https://docs.rs/egui_plot>
//! - egui_extras `TableBuilder` (tables): <https://docs.rs/egui_extras>

use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Ui, Vec2};
use egui_plot::{Corner, GridMark, HoverPosition, Legend, Line, Plot, PlotPoints, VLine};

use crate::sample::TimeSource;

/// Palette for the current theme. Colors are functions because the app
/// follows the OS light/dark setting, which can change while it runs; the
/// accent comes from the OS too (see `platform::accent`). A color theme
/// ([`super::themes::ColorTheme`]) replaces all of them with its palette.
pub mod color {
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

    use egui::Color32;

    use crate::ui::themes::{ColorTheme, Palette};

    /// Whether the dark palette is active (set each frame by
    /// `platform::sync_theme`).
    static DARK: AtomicBool = AtomicBool::new(true);
    /// 0xRRGGBB plus 0x1000000 when set.
    static ACCENT: AtomicU32 = AtomicU32::new(0);
    /// Active color theme, as [`ColorTheme::index`] (0 = native).
    static THEME: AtomicU8 = AtomicU8::new(0);
    /// Window, card and border colors of the host platform: [dark, light].
    static SURFACES: [[AtomicU32; 3]; 2] = [
        [AtomicU32::new(0x1e1e1e), AtomicU32::new(0x262626), AtomicU32::new(0x3a3a3a)],
        [AtomicU32::new(0xececec), AtomicU32::new(0xf6f6f6), AtomicU32::new(0xd0d0d0)],
    ];

    /// `0xRRGGBB` to a color.
    fn rgb(v: u32) -> Color32 {
        Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
    /// A color to `0xRRGGBB` (alpha dropped).
    fn pack(c: Color32) -> u32 {
        (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32
    }

    /// Selects a color theme; [`ColorTheme::Native`] gives back the
    /// platform palette.
    pub fn set_theme(t: ColorTheme) {
        THEME.store(t.index(), Ordering::Relaxed);
    }
    /// The active color theme's palette; `None` for the native look.
    pub fn palette() -> Option<&'static Palette> {
        ColorTheme::from_index(THEME.load(Ordering::Relaxed)).palette()
    }
    /// The palette's color picked by `f`, or `native` without a color theme.
    fn themed(f: fn(&Palette) -> u32, native: impl FnOnce() -> Color32) -> Color32 {
        match palette() {
            Some(p) => rgb(f(p)),
            None => native(),
        }
    }

    /// Selects the dark (`true`) or light palette.
    pub fn set_dark(dark: bool) {
        DARK.store(dark, Ordering::Relaxed);
    }
    /// Whether the dark palette is active.
    pub fn is_dark() -> bool {
        DARK.load(Ordering::Relaxed)
    }
    /// Sets the OS accent color; `None` falls back to the system blue.
    pub fn set_accent(c: Option<Color32>) {
        ACCENT.store(c.map(|c| pack(c) | 0x100_0000).unwrap_or(0), Ordering::Relaxed);
    }
    /// Sets the platform surface colors.
    ///
    /// # Arguments
    /// * `dark`, `light` - `[window, card, border]` for each theme.
    pub fn set_surfaces(dark: [Color32; 3], light: [Color32; 3]) {
        for (i, set) in [dark, light].iter().enumerate() {
            for (j, c) in set.iter().enumerate() {
                SURFACES[i][j].store(pack(*c), Ordering::Relaxed);
            }
        }
    }
    /// Surface `j` (0 window, 1 card, 2 border) of the active theme.
    fn surface(j: usize) -> Color32 {
        if let Some(p) = palette() {
            return rgb([p.bg, p.card, p.border][j]);
        }
        rgb(SURFACES[usize::from(!is_dark())][j].load(Ordering::Relaxed))
    }
    /// The dark or light variant, by active theme.
    fn pick(dark: u32, light: u32) -> Color32 {
        rgb(if is_dark() { dark } else { light })
    }

    /// The OS accent color, or a blue that suits the theme.
    pub fn accent() -> Color32 {
        themed(|p| p.accent, || {
            let a = ACCENT.load(Ordering::Relaxed);
            if a != 0 { rgb(a & 0xff_ffff) } else { pick(0x0a84ff, 0x007aff) }
        })
    }
    /// Accent for text: the raw accent can be too dark on dark backgrounds
    /// (or too light on light ones), so it is blended toward the text color.
    pub fn accent_text() -> Color32 {
        let a = accent();
        if palette().is_some() {
            // Theme accents are chosen to read on the theme's surfaces.
            return a;
        }
        let toward = if is_dark() { Color32::WHITE } else { Color32::BLACK };
        let lum = (a.r() as u32 * 3 + a.g() as u32 * 6 + a.b() as u32) / 10;
        let t = if is_dark() { if lum < 110 { 0.45 } else { 0.15 } } else if lum > 150 { 0.4 } else { 0.0 };
        a.lerp_to_gamma(toward, t)
    }
    /// Primary text (labelColor in AppKit terms).
    pub fn title() -> Color32 {
        themed(|p| p.text, || pick(0xf2f2f2, 0x1d1d1f))
    }
    /// Secondary text: captions, units, less important values.
    pub fn dim() -> Color32 {
        themed(|p| p.dim, || pick(0x98989d, 0x6e6e73))
    }
    /// Window background.
    pub fn bg() -> Color32 {
        surface(0)
    }
    /// Box (card) background.
    pub fn panel_bg() -> Color32 {
        surface(1)
    }
    /// Box border.
    pub fn border() -> Color32 {
        surface(2)
    }
    /// Unfilled part of meter bars.
    pub fn track() -> Color32 {
        themed(|p| p.track, || pick(0x3a3a3c, 0xdcdce0))
    }
    /// System green (Apple HIG system colors, adjusted per theme).
    ///
    /// The color functions below follow Apple's system palette:
    /// <https://developer.apple.com/design/human-interface-guidelines/color>
    pub fn green() -> Color32 {
        themed(|p| p.green, || pick(0x32d74b, 0x248a3d))
    }
    /// System yellow (dark brown-orange in light mode, readable as text).
    pub fn yellow() -> Color32 {
        themed(|p| p.yellow, || pick(0xffd60a, 0xa05a00))
    }
    /// System red.
    pub fn red() -> Color32 {
        themed(|p| p.red, || pick(0xff453a, 0xd70015))
    }
    /// System blue.
    pub fn blue() -> Color32 {
        themed(|p| p.blue, || pick(0x0a84ff, 0x0040dd))
    }
    /// System purple.
    pub fn purple() -> Color32 {
        themed(|p| p.purple, || pick(0xbf5af2, 0x8944ab))
    }
    /// System orange.
    pub fn orange() -> Color32 {
        themed(|p| p.orange, || pick(0xff9f0a, 0xc93400))
    }
    /// System cyan.
    pub fn cyan() -> Color32 {
        themed(|p| p.cyan, || pick(0x64d2ff, 0x0071a4))
    }
    /// System pink.
    pub fn pink() -> Color32 {
        themed(|p| p.pink, || pick(0xff375f, 0xd30f45))
    }
    /// Distinct colors for chart series.
    ///
    /// # Arguments
    /// * `i` - Series index; colors repeat after 8.
    pub fn series(i: usize) -> Color32 {
        [cyan, green, orange, purple, pink, yellow, blue, red][i % 8]()
    }
}

/// Green to yellow to red for a 0..=100 load value.
///
/// # Arguments
/// * `pct` - Load in percent; clamped to 0..=100.
///
/// # Returns
/// System green at 0, yellow at 50, red at 100, interpolated between; the
/// color theme's green, yellow and red when one is active.
pub fn load_color(pct: f64) -> Color32 {
    let p = (pct / 100.0).clamp(0.0, 1.0) as f32;
    // System green/yellow/red: saturated fills read well on light and dark.
    let (green, yellow, red) = if color::palette().is_some() {
        (color::green(), color::yellow(), color::red())
    } else {
        (Color32::from_rgb(0x34, 0xc7, 0x59), Color32::from_rgb(0xff, 0xcc, 0x00), Color32::from_rgb(0xff, 0x3b, 0x30))
    };
    let (a, b, t) = if p < 0.5 { (green, yellow, p * 2.0) } else { (yellow, red, (p - 0.5) * 2.0) };
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// A titled box, like btop's panels, as tall as its content.
///
/// # Arguments
/// * `ui` - Where to add the box; it takes the full width.
/// * `title` - Heading in the accent color.
/// * `add` - Adds the content.
///
/// # Returns
/// What `add` returns.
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

/// [`load_color`] darkened enough to read as text on a light background.
///
/// # Arguments
/// * `pct` - Load in percent.
pub fn load_text_color(pct: f64) -> Color32 {
    let c = load_color(pct);
    if color::is_dark() { c } else { c.lerp_to_gamma(Color32::BLACK, 0.4) }
}

/// Height for [`time_plot`] that fills the rest of the enclosing box.
pub const FILL: f32 = 0.0;

/// A titled box of exactly `height` points.
///
/// Boxes side by side in a row get the same height and line up. Charts
/// inside can take the rest with `time_plot(.., FILL, ..)`.
///
/// # Arguments
/// * `ui` - Where to add the box; it takes the full width.
/// * `title` - Heading in the accent color.
/// * `height` - Outer height in points, frame included.
/// * `add` - Adds the content; it is clipped to the box.
///
/// # Returns
/// What `add` returns.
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
    /// Streaming from a connected device.
    Live,
    /// Replaying a session from the database.
    Saved,
}

/// Green live mark: a dot with two arcs on each side.
///
/// # Arguments
/// * `p` - Painter to draw with.
/// * `c` - Center of the mark.
/// * `h` - Height of the mark; it is 1.25 `h` wide.
fn paint_live(p: &egui::Painter, c: egui::Pos2, h: f32) {
    let green = if color::palette().is_some() { color::green() } else { Color32::from_rgb(0x34, 0xc7, 0x59) };
    let stroke = Stroke::new((h * 0.11).max(1.5), green);
    let arc = |r: f32, from: f32, to: f32| -> Vec<egui::Pos2> {
        (0..=12).map(|i| from + (to - from) * i as f32 / 12.0).map(|a| c + r * Vec2::angled(a)).collect()
    };
    p.circle_filled(c, h * 0.16, green);
    use std::f32::consts::FRAC_PI_4 as Q;
    for r in [h * 0.32, h * 0.50] {
        for mid in [0.0_f32, std::f32::consts::PI] {
            p.add(egui::Shape::line(arc(r, mid - Q, mid + Q), stroke));
        }
    }
}

/// Icon button that leaves a saved session: the green live mark when a
/// live session is running to go back to, else a cross that closes the
/// saved session. The caller attaches the tooltip.
///
/// # Arguments
/// * `ui` - Where to add the button.
/// * `to_live` - A live session is running.
///
/// # Returns
/// The button's response.
pub fn leave_saved_button(ui: &mut Ui, to_live: bool) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let resp = ui.add(egui::Button::new("").min_size(Vec2::new(h * 1.2, h)));
    let p = ui.painter();
    let c = resp.rect.center();
    if to_live {
        paint_live(p, c, h * 0.62);
    } else {
        let color = ui.style().interact(&resp).fg_stroke.color;
        let stroke = Stroke::new(1.6, color);
        let r = h * 0.2;
        p.line_segment([c + Vec2::new(-r, -r), c + Vec2::new(r, r)], stroke);
        p.line_segment([c + Vec2::new(-r, r), c + Vec2::new(r, -r)], stroke);
    }
    resp
}

/// Session mode icon for the session strip.
///
/// A green broadcast mark for a live device, an amber database cylinder for
/// a recorded session; both are drawn with the painter, so no icon font is
/// needed. Hovering shows what the icon means.
///
/// # Arguments
/// * `ui` - Where to add the icon (sized to the body text).
/// * `mode` - Which icon to draw.
///
/// # Returns
/// The icon's response, with the hover text attached.
pub fn mode_icon(ui: &mut Ui, mode: Mode) -> egui::Response {
    let h = ui.text_style_height(&egui::TextStyle::Body).max(16.0) + 2.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(h * 1.25, h), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    match mode {
        Mode::Live => paint_live(p, c, h),
        Mode::Saved => {
            let amber = if color::palette().is_some() { color::yellow() } else { Color32::from_rgb(0xff, 0xb3, 0x00) };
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

/// Connect/disconnect toggle: a button with a painted plug and socket.
///
/// Off, the plug sits apart from the socket; on, the button shows as
/// selected and the plug is in the socket. The caller attaches the tooltip
/// that says what a click will do.
///
/// # Arguments
/// * `ui` - Where to add the button.
/// * `on` - True while connected (or reconnecting).
///
/// # Returns
/// The button's response; `clicked()` means the user wants to flip it.
pub fn connect_toggle(ui: &mut Ui, on: bool) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let resp = ui.add(egui::Button::new("").selected(on).min_size(Vec2::new(h * 1.6, h)));
    let rect = resp.rect;
    let color = ui.style().interact_selectable(&resp, on).fg_stroke.color;
    let p = ui.painter();
    let s = h * 0.62; // icon height
    let stroke = Stroke::new((s * 0.11).max(1.4), color);
    let c = rect.center();
    let gap = if on { 0.0 } else { s * 0.32 };
    // Plug: cable from the left, a body, two prongs pointing right.
    let body_r = egui::pos2(c.x - gap / 2.0 - s * 0.30, c.y);
    let body = egui::Rect::from_min_max(egui::pos2(body_r.x - s * 0.40, c.y - s * 0.30), egui::pos2(body_r.x, c.y + s * 0.30));
    p.rect_filled(body, s * 0.08, color);
    p.line_segment([egui::pos2(body.left() - s * 0.35, c.y), egui::pos2(body.left(), c.y)], stroke);
    for dy in [-0.14, 0.14] {
        let y = c.y + s * dy;
        p.line_segment([egui::pos2(body.right(), y), egui::pos2(body.right() + s * 0.30, y)], stroke);
    }
    // Socket: an open box facing left, the cable leaving to the right.
    let sock_l = c.x + gap / 2.0;
    let sock = egui::Rect::from_min_max(egui::pos2(sock_l, c.y - s * 0.34), egui::pos2(sock_l + s * 0.36, c.y + s * 0.34));
    p.line_segment([sock.left_top(), sock.right_top()], stroke);
    p.line_segment([sock.right_top(), sock.right_bottom()], stroke);
    p.line_segment([sock.right_bottom(), sock.left_bottom()], stroke);
    p.line_segment([egui::pos2(sock.right(), c.y), egui::pos2(sock.right() + s * 0.35, c.y)], stroke);
    resp
}

/// A file as a monospace label with its name only; the full path shows on
/// hover. A name wider than `max_w` is cut with an ellipsis.
///
/// # Arguments
/// * `ui` - Where to add the label.
/// * `path` - The file.
/// * `max_w` - Width available, in points.
///
/// # Returns
/// The label's response.
pub fn path_label(ui: &mut Ui, path: &std::path::Path, max_w: f32) -> egui::Response {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    ui.scope(|ui| {
        ui.set_max_width(max_w);
        ui.add(egui::Label::new(RichText::new(name).monospace()).truncate())
    })
    .inner
    .on_hover_text(path.display().to_string())
}

/// Toolbar button with a painted database (a stack of three disks) that
/// opens the recorded sessions. The caller attaches the tooltip.
///
/// # Arguments
/// * `ui` - Where to add the button.
/// * `open` - True while the sessions window is open; the button shows as
///   selected.
///
/// # Returns
/// The button's response.
pub fn sessions_button(ui: &mut Ui, open: bool) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let resp = ui.add(egui::Button::new("").selected(open).min_size(Vec2::new(h * 1.2, h)));
    let color = ui.style().interact_selectable(&resp, open).fg_stroke.color;
    let p = ui.painter();
    let s = h * 0.64; // icon height
    let stroke = Stroke::new((s * 0.1).max(1.3), color);
    let c = resp.rect.center();
    let (rx, ry) = (s * 0.40, s * 0.13);
    let (top, bottom) = (c.y - s * 0.5 + ry, c.y + s * 0.5 - ry);
    // Sides, the top rim, and the lower edge of each of the three disks.
    p.line_segment([egui::pos2(c.x - rx, top), egui::pos2(c.x - rx, bottom)], stroke);
    p.line_segment([egui::pos2(c.x + rx, top), egui::pos2(c.x + rx, bottom)], stroke);
    p.add(egui::epaint::EllipseShape::stroke(egui::pos2(c.x, top), Vec2::new(rx, ry), stroke));
    for k in 1..=3 {
        let y = top + (bottom - top) * k as f32 / 3.0;
        let pts: Vec<egui::Pos2> = (0..=16)
            .map(|i| {
                let a = std::f32::consts::PI * i as f32 / 16.0;
                egui::pos2(c.x - rx * a.cos(), y + ry * a.sin())
            })
            .collect();
        p.add(egui::Shape::line(pts, stroke));
    }
    resp
}

/// Width of a button with this text, for laying out a row before adding it.
///
/// # Arguments
/// * `ui` - For the style (font and padding).
/// * `text` - Button caption.
///
/// # Returns
/// Width in points, padding included.
pub fn button_width(ui: &Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    ui.painter().layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x + 2.0 * ui.spacing().button_padding.x
}

/// Table whose first column takes the spare width while the other columns
/// keep the width of their content.
///
/// Same as [`stretch_table_at`] with `stretch` 0.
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

/// Striped table where one column takes the spare width and the others
/// fit their content.
///
/// Built on `egui_extras::TableBuilder` with auto-sized columns around one
/// `Column::remainder()`; rows are 20 pt.
///
/// # Arguments
/// * `ui` - Where to add the table.
/// * `id` - Id salt, unique among tables in the same parent.
/// * `stretch` - Index of the column that takes the spare width.
/// * `headers` - Header labels; empty for a table without a header row.
/// * `cols` - Number of columns.
/// * `rows` - Number of body rows.
/// * `max_h` - `Some(h)`: rows scroll inside `h` points; `None`: the table
///   is as tall as its rows.
/// * `cell` - Fills one cell, called as `cell(ui, row, column)`.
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
///
/// # Arguments
/// * `ui` - Where to add the row.
/// * `label` - Short name (monospace, truncated at 64 pt).
/// * `pct` - Fill level in percent; also picks the color ([`load_color`]).
/// * `value` - Text shown right of the bar.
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
///
/// # Arguments
/// * `ui` - Where to add the bar.
/// * `w`, `h` - Size in points.
/// * `pct` - Fill level in percent, colored by [`load_color`].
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

/// What a view draws: `now` holds the values for tables and meters (per
/// source the latest sample live, the last sample in the chart interval for
/// a saved session), `hist` holds the series behind the charts, and `win` is
/// the one chart window every plot uses.
pub struct View<'a> {
    /// Values for tables and meters.
    pub now: &'a crate::model::Model,
    /// Series for charts.
    pub hist: &'a crate::model::Model,
    /// Chart window: the interval chosen in the top bar.
    pub win: PlotWindow,
}

/// Time range a chart shows, on one clock.
#[derive(Clone, Copy)]
pub struct PlotWindow {
    /// Clock of the x axis.
    pub src: TimeSource,
    /// Left edge, seconds on `src`.
    pub from: f64,
    /// Right edge, seconds on `src`.
    pub to: f64,
    /// Time picked by clicking a chart, drawn as a vertical line on every
    /// chart; tables and meters then show the values at that time.
    pub mark: Option<f64>,
}

/// Id of the frame-temporary slot where [`time_plot`] leaves a click.
fn plot_click_id() -> egui::Id {
    egui::Id::unique("tkmviewer_plot_click")
}

/// The time picked by clicking any [`time_plot`] this frame, on the
/// charts' clock. Taking it clears it.
pub fn take_plot_click(ctx: &egui::Context) -> Option<f64> {
    ctx.data_mut(|d| d.remove_temp::<f64>(plot_click_id()))
}

/// One line of a [`time_plot`].
pub struct Series<'a> {
    /// Legend name.
    pub name: &'a str,
    /// Line color.
    pub color: Color32,
    /// `[x, y]` points, x in seconds of the window's clock.
    pub pts: Vec<[f64; 2]>,
    /// Fill the area under the line.
    pub fill: bool,
}

impl<'a> Series<'a> {
    /// A plain line.
    ///
    /// # Arguments
    /// * `name` - Legend name.
    /// * `color` - Line color.
    /// * `pts` - Points, usually from [`crate::model::Series::points_in`].
    pub fn new(name: &'a str, color: Color32, pts: Vec<[f64; 2]>) -> Self {
        Self { name, color, pts, fill: false }
    }
    /// The same line with the area under it filled.
    pub fn filled(mut self) -> Self {
        self.fill = true;
        self
    }
}

/// Formats a time-axis value.
///
/// # Arguments
/// * `src` - Clock the value is on.
/// * `secs` - Seconds on that clock.
///
/// # Returns
/// For [`TimeSource::Monotonic`] the raw integer seconds (as stored in the
/// database); for the wall clocks the local time as `HH:MM:SS`.
pub fn fmt_axis_time(src: TimeSource, secs: f64) -> String {
    match src {
        // The device's raw CLOCK_MONOTONIC seconds, as stored in the samples.
        TimeSource::Monotonic => format!("{}", secs.max(0.0).round() as u64),
        _ => chrono::DateTime::from_timestamp(secs as i64, 0)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_default(),
    }
}

/// Line chart over a time window.
///
/// Dragging and zooming are off: the window comes from the top bar (live)
/// or the timeline (saved). The value axis starts half a label below zero
/// so its labels don't collide with the time labels. A click picks that
/// time (see [`take_plot_click`]); `win.mark` draws the picked time.
///
/// # Arguments
/// * `ui` - Where to add the chart.
/// * `id` - Plot id, unique in the window.
/// * `height` - Height in points, or [`FILL`] for the rest of the box.
/// * `win` - Time window and clock.
/// * `y_max` - Fixed top of the value axis (e.g. `Some(100.0)` for
///   percentages); `None` rounds the largest value up ([`nice_ceil`]).
/// * `unit` - Unit for value labels (see [`fmt_axis_value`]).
/// * `series` - The lines, drawn in order, named in the legend.
pub fn time_plot(ui: &mut Ui, id: &str, height: f32, win: PlotWindow, y_max: Option<f64>, unit: &'static str, series: Vec<Series<'_>>) {
    let src = win.src;
    let auto_max = series
        .iter()
        .flat_map(|s| s.pts.iter().map(|p| p[1]))
        .fold(0.0_f64, f64::max);
    let top = y_max.unwrap_or_else(|| nice_ceil(auto_max.max(1e-9) * 1.1));
    let height = if height <= FILL { ui.available_height().max(40.0) } else { height };
    let ui_text_h = ui.text_style_height(&egui::TextStyle::Body);
    let resp = Plot::new(id)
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
            if let Some(x) = win.mark {
                pui.vline(VLine::new("", x).color(color::yellow()).width(1.5));
            }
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
    // A click picks that time for every chart and table.
    if resp.response.clicked()
        && let Some(p) = resp.response.interact_pointer_pos()
    {
        let x = resp.transform.value_from_position(p).x;
        ui.ctx().data_mut(|d| d.insert_temp(plot_click_id(), x));
    }
}

/// Rounds up to 1, 2, 2.5 or 5 times a power of ten, for axis tops.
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

/// Formats a value-axis label.
///
/// # Arguments
/// * `v` - The value.
/// * `unit` - `"%"`, `"MiB"` (scaled to GiB/TiB), `""` (bare count) or any
///   other suffix appended after [`fmt_count`].
pub fn fmt_axis_value(v: f64, unit: &str) -> String {
    match unit {
        "%" => format!("{v:.0}%"),
        "MiB" => fmt_mib(v),
        "" => fmt_count(v),
        u => format!("{} {u}", fmt_count(v)),
    }
}

/// Compact count: `12`, `3.5`, `12.3k`, `4.0M`, `1.2G`.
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

/// Memory size given in MiB, scaled to GiB or TiB when large.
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

/// Session hash as shown in the UI: 16 uppercase hex digits.
///
/// The device issues the hash as a decimal `u64` string, and the database
/// keeps it that way; only the display is hex.
///
/// # Arguments
/// * `hash` - Session hash, decimal.
///
/// # Returns
/// For example `DEDED6B172FE4DB3` for 16059509378876591539; `hash` unchanged if it is not a number.
pub fn fmt_session(hash: &str) -> String {
    hash.parse::<u64>().map(|h| format!("{h:016X}")).unwrap_or_else(|_| hash.to_string())
}

/// "session <hash>" label whose hash text can be selected and copied, with
/// a right-click menu that copies the whole hash.
///
/// # Arguments
/// * `ui` - Where the label goes.
/// * `hash` - Session hash as stored (decimal); shown as [`fmt_session`].
pub fn session_hash_label(ui: &mut Ui, hash: &str) {
    let text = fmt_session(hash);
    ui.label(RichText::new("session").color(color::dim()));
    let resp = ui
        .add(egui::Label::new(RichText::new(&text).monospace().color(color::dim())).selectable(true))
        .on_hover_text("Session hash: select to copy, or right-click");
    resp.context_menu(|ui| {
        if ui.button("Copy session hash").clicked() {
            ui.ctx().copy_text(text.clone());
            ui.close();
        }
    });
}

/// Memory size in KiB (as /proc/meminfo and smaps report it), scaled.
pub fn fmt_kb(kb: u64) -> String {
    if kb < 1024 {
        format!("{kb} KiB")
    } else {
        fmt_mib(kb as f64 / 1024.0)
    }
}

/// Size in bytes, scaled like [`fmt_kb`].
pub fn fmt_bytes(b: u64) -> String {
    fmt_kb(b / 1024)
}

/// Duration in seconds as `HH:MM:SS`, or `Nd HH:MM:SS` past a day.
pub fn fmt_uptime(s: u64) -> String {
    let (d, h, m, s) = (s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60);
    if d > 0 {
        format!("{d}d {h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// Seconds since the epoch as local `YYYY-mm-dd HH:MM:SS`; `0` shows "—".
pub fn fmt_epoch(s: u64) -> String {
    if s == 0 {
        return "—".into();
    }
    chrono::DateTime::from_timestamp(s as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| s.to_string())
}

/// Polling interval as `N s`, or `N ms` when not whole seconds.
pub fn fmt_interval(d: std::time::Duration) -> String {
    let ms = d.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// CPU time in clock ticks (USER_HZ = 100) as `HH:MM:SS.cc`.
///
/// # See also
/// sysconf(3) `_SC_CLK_TCK`: <https://man7.org/linux/man-pages/man3/sysconf.3.html>
pub fn fmt_ticks(t: u64) -> String {
    let secs = t / 100;
    format!("{}.{:02}", fmt_uptime(secs), t % 100)
}

/// Clickable column header that sorts by its column.
///
/// Clicking the current sort column flips the direction; clicking another
/// column sorts by it, descending. The current column shows `v` or `^`.
///
/// # Arguments
/// * `ui` - Where to add the header.
/// * `label` - Column name.
/// * `col` - This header's column.
/// * `sort` - Current sort column, updated on click.
/// * `desc` - Current direction, updated on click.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_hash_shows_in_hex() {
        assert_eq!(fmt_session("16059509378876591539"), "DEDED6B172FE4DB3");
        assert_eq!(fmt_session("255"), "00000000000000FF");
        assert_eq!(fmt_session("abc"), "abc");
    }
}
