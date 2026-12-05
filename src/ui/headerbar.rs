// SPDX-License-Identifier: GPL-3.0-or-later

//! Client-side window decorations in the libadwaita style, used on Linux.
//!
//! The window is opened without OS decorations and transparent
//! ([`super::platform::native_options`]). The app then draws what a GTK 4
//! window would have: a rounded window background with a thin border, a
//! header bar that holds the toolbar and the window buttons, dragging and
//! double-click to maximize from the header bar, and resizing from the window
//! edges.
//!
//! The window buttons and their side follow GNOME's
//! `org.gnome.desktop.wm.preferences button-layout` setting; without GNOME
//! they are minimize, maximize and close on the right.
//!
//! # See also
//!
//! - libadwaita header bar: <https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/class.HeaderBar.html>
//! - libadwaita colors: <https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/css-variables.html>

use std::sync::OnceLock;

use egui::{Color32, CornerRadius, CursorIcon, Pos2, Rect, ResizeDirection, Sense, Shape, Stroke, Ui, ViewportCommand, vec2};

use super::widgets::color;

/// Window corner radius of libadwaita windows, in points.
const RADIUS: u8 = 12;
/// Height of the header bar without its bottom line (libadwaita: 46 px).
pub const HEIGHT: f32 = 46.0;
/// Width of the band along the window edges that resizes the window.
const EDGE: f32 = 6.0;
/// Size of the corner areas that resize in both directions.
const CORNER: f32 = 16.0;

/// A window button of the header bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowButton {
    /// Minimizes the window.
    Minimize,
    /// Maximizes the window, or restores it when maximized.
    Maximize,
    /// Closes the window.
    Close,
}

/// Window buttons on each side of the header bar, in left-to-right order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ButtonLayout {
    /// Buttons at the start (left) of the header bar.
    pub left: Vec<WindowButton>,
    /// Buttons at the end (right) of the header bar.
    pub right: Vec<WindowButton>,
}

/// Parses a GNOME `button-layout` value such as `appmenu:minimize,close`.
///
/// # Arguments
///
/// * `s` - the setting; gsettings quotes are allowed. Items other than
///   minimize, maximize and close (appmenu, icon, menu, spacer) are skipped.
///
/// # Returns
///
/// The buttons on each side. A value without `:` puts every button on the
/// left, as GTK does.
pub fn parse_layout(s: &str) -> ButtonLayout {
    let s = s.trim().trim_matches('\'');
    let side = |part: &str| {
        part.split(',')
            .filter_map(|b| match b.trim() {
                "minimize" => Some(WindowButton::Minimize),
                "maximize" => Some(WindowButton::Maximize),
                "close" => Some(WindowButton::Close),
                _ => None,
            })
            .collect()
    };
    let (l, r) = s.split_once(':').unwrap_or((s, ""));
    ButtonLayout { left: side(l), right: side(r) }
}

/// The window button layout, read once from GNOME's settings.
pub fn layout() -> &'static ButtonLayout {
    static LAYOUT: OnceLock<ButtonLayout> = OnceLock::new();
    LAYOUT.get_or_init(|| {
        let gnome = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.wm.preferences", "button-layout"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        parse_layout(gnome.as_deref().unwrap_or(":minimize,maximize,close"))
    })
}

/// True when the window fills the screen or the work area: no rounded
/// corners, border or resize edges then.
fn tiled(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().maximized == Some(true) || i.viewport().fullscreen == Some(true))
}

/// Corner radius of the window: none when maximized.
fn radius(ctx: &egui::Context) -> u8 {
    if tiled(ctx) { 0 } else { RADIUS }
}

/// Header bar fill (libadwaita `headerbar_bg`).
fn header_fill() -> Color32 {
    color::panel_bg()
}

/// Line under the header bar (libadwaita `headerbar_shade`).
fn header_shade() -> Color32 {
    if color::is_dark() { Color32::from_black_alpha(92) } else { Color32::from_black_alpha(31) }
}

/// Starts a frame: reserves the window background and header bar fill in
/// the root painter, so they end up below the panels drawn after.
///
/// # Returns
///
/// The handle to pass to [`finish`] once the header bar's size is known.
pub fn begin(ui: &Ui) -> egui::layers::ShapeIdx {
    let ctx = ui.ctx();
    let rect = ctx.content_rect();
    ui.painter().rect_filled(rect, CornerRadius::same(radius(ctx)), color::bg());
    ui.painter().add(Shape::Noop)
}

/// Fills the header bar behind its contents and draws the line under it and
/// the window border.
///
/// # Arguments
///
/// * `ui` - the root Ui passed to `begin`.
/// * `slot` - the handle [`begin`] returned.
/// * `header` - the header bar panel's rectangle.
pub fn finish(ui: &Ui, slot: egui::layers::ShapeIdx, header: Rect) {
    let ctx = ui.ctx();
    let r = radius(ctx);
    let corners = CornerRadius { nw: r, ne: r, sw: 0, se: 0 };
    ui.painter().set(slot, Shape::rect_filled(header, corners, header_fill()));
    ui.painter().hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0, header_shade()));
    if !tiled(ctx) {
        // The border goes above everything, as GTK draws it outside the content.
        let fg = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("tkmviewer_window_border")));
        let border = if color::is_dark() { Color32::from_white_alpha(18) } else { Color32::from_black_alpha(36) };
        fg.rect_stroke(ctx.content_rect(), CornerRadius::same(r), Stroke::new(1.0, border), egui::StrokeKind::Inside);
    }
}

/// Makes the header bar move the window when dragged and maximize it when
/// double-clicked. Call first in the header bar, so its widgets get the
/// clicks on top of it.
pub fn drag_area(ui: &mut Ui) {
    let bar = ui.interact(ui.max_rect(), ui.scope_id().with("headerbar_drag"), Sense::click_and_drag());
    if bar.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if bar.double_clicked() {
        let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!max));
    }
}

/// The resize direction at a point near the window edge.
///
/// # Arguments
///
/// * `rect` - the window's content rectangle.
/// * `p` - pointer position.
fn edge_at(rect: Rect, p: Pos2) -> Option<ResizeDirection> {
    if !rect.contains(p) {
        return None;
    }
    let near = |d: f32, band: f32| d < band;
    let (l, r, t, b) = (p.x - rect.left(), rect.right() - p.x, p.y - rect.top(), rect.bottom() - p.y);
    let corner = |a: f32, b: f32| (near(a, EDGE) && near(b, CORNER)) || (near(b, EDGE) && near(a, CORNER));
    use ResizeDirection as D;
    Some(if corner(t, l) {
        D::NorthWest
    } else if corner(t, r) {
        D::NorthEast
    } else if corner(b, l) {
        D::SouthWest
    } else if corner(b, r) {
        D::SouthEast
    } else if near(t, EDGE) {
        D::North
    } else if near(b, EDGE) {
        D::South
    } else if near(l, EDGE) {
        D::West
    } else if near(r, EDGE) {
        D::East
    } else {
        return None;
    })
}

/// Resizes the window from its edges: a resize cursor near an edge, and a
/// press there hands the resize to the window manager. Call at the end of a
/// frame so the cursor wins over the widgets'.
pub fn resize_edges(ctx: &egui::Context) {
    if tiled(ctx) {
        return;
    }
    let rect = ctx.content_rect();
    let (pos, pressed) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed()));
    let Some(dir) = pos.and_then(|p| edge_at(rect, p)) else { return };
    use ResizeDirection as D;
    ctx.set_cursor_icon(match dir {
        D::North => CursorIcon::ResizeNorth,
        D::South => CursorIcon::ResizeSouth,
        D::East => CursorIcon::ResizeEast,
        D::West => CursorIcon::ResizeWest,
        D::NorthEast => CursorIcon::ResizeNorthEast,
        D::NorthWest => CursorIcon::ResizeNorthWest,
        D::SouthEast => CursorIcon::ResizeSouthEast,
        D::SouthWest => CursorIcon::ResizeSouthWest,
    });
    if pressed {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}

/// Draws window buttons in the current layout direction.
///
/// # Arguments
///
/// * `ui` - a horizontal Ui of the header bar.
/// * `buttons` - the buttons in the order they are added.
pub fn buttons(ui: &mut Ui, buttons: &[WindowButton]) {
    for &b in buttons {
        let max = tiled(ui.ctx());
        let tip = match b {
            WindowButton::Minimize => "Minimize",
            WindowButton::Maximize if max => "Restore",
            WindowButton::Maximize => "Maximize",
            WindowButton::Close => "Close",
        };
        if window_button(ui, b, max).on_hover_text(tip).clicked() {
            let ctx = ui.ctx();
            ctx.send_viewport_cmd(match b {
                WindowButton::Minimize => ViewportCommand::Minimized(true),
                WindowButton::Maximize => ViewportCommand::Maximized(!max),
                WindowButton::Close => ViewportCommand::Close,
            });
        }
    }
}

/// One round window button with a symbolic icon, as in libadwaita: a 24 px
/// circle tinted with the text color, darker when hovered or pressed.
///
/// # Arguments
///
/// * `ui` - where to add it.
/// * `b` - which button.
/// * `maximized` - draws the restore icon on the maximize button.
fn window_button(ui: &mut Ui, b: WindowButton, maximized: bool) -> egui::Response {
    let h = ui.spacing().interact_size.y.max(24.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(h + 4.0, h), Sense::click());
    let fg = color::title();
    let alpha = if resp.is_pointer_button_down_on() {
        0.30
    } else if resp.hovered() {
        0.15
    } else {
        0.10
    };
    let p = ui.painter();
    let c = rect.center();
    p.circle_filled(c, 12.0, fg.gamma_multiply(alpha));
    let s = Stroke::new(1.5, fg);
    match b {
        WindowButton::Close => {
            let d = 3.5;
            p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], s);
            p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], s);
        }
        WindowButton::Minimize => {
            p.line_segment([c + vec2(-4.0, 3.5), c + vec2(4.0, 3.5)], s);
        }
        WindowButton::Maximize if maximized => {
            let r = Rect::from_center_size(c + vec2(-1.0, 1.0), vec2(6.5, 6.5));
            p.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Middle);
            p.line_segment([c + vec2(-1.5, -4.0), c + vec2(4.0, -4.0)], s);
            p.line_segment([c + vec2(4.0, -4.0), c + vec2(4.0, 1.5)], s);
        }
        WindowButton::Maximize => {
            let r = Rect::from_center_size(c, vec2(8.0, 8.0));
            p.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Middle);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use WindowButton::*;

    #[test]
    fn gnome_layouts() {
        let l = parse_layout("'appmenu:close'");
        assert_eq!((l.left, l.right), (vec![], vec![Close]));
        let l = parse_layout("close,minimize,maximize:appmenu");
        assert_eq!((l.left, l.right), (vec![Close, Minimize, Maximize], vec![]));
        let l = parse_layout(":minimize,maximize,close");
        assert_eq!(l.right, vec![Minimize, Maximize, Close]);
        assert!(parse_layout("close").right.is_empty());
    }

    #[test]
    fn edges() {
        let r = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        assert_eq!(edge_at(r, Pos2::new(2.0, 2.0)), Some(ResizeDirection::NorthWest));
        assert_eq!(edge_at(r, Pos2::new(10.0, 2.0)), Some(ResizeDirection::NorthWest));
        assert_eq!(edge_at(r, Pos2::new(400.0, 2.0)), Some(ResizeDirection::North));
        assert_eq!(edge_at(r, Pos2::new(798.0, 300.0)), Some(ResizeDirection::East));
        assert_eq!(edge_at(r, Pos2::new(400.0, 300.0)), None);
    }
}
