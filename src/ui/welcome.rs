// SPDX-License-Identifier: GPL-3.0-or-later

//! Welcome screen: what the central panel shows while there is no live
//! session, no connection attempt and no saved session open, for example
//! when the app starts without a device argument.
//!
//! It has a banner (icon, name, version, purpose), a Start box (new
//! connection, recent devices, open a database file, browse every session)
//! and the recent sessions of the last used database: the SQLite file or
//! PostgreSQL server stored in the settings (or given with `--db`). The
//! session list is the one the sessions window reads
//! ([`super::sessions::State`]), so it is read on a worker thread and never
//! stalls the UI.

use egui::{CornerRadius, Frame, Margin, RichText, Sense, Stroke, Ui};

use super::sessions;
use super::widgets::{self as w, color};
use crate::client::DeviceTarget;
use crate::proto::SCHEMA_VERSION;
use crate::store::{DbTarget, SessionRow};

/// Widest the welcome content gets; it is centered in wider windows.
const MAX_W: f32 = 920.0;
/// Below this width the two boxes stack instead of sitting side by side.
const TWO_COLUMNS_W: f32 = 640.0;
/// Recent devices listed in the Start box.
const MAX_DEVICES: usize = 5;

/// What the user asked for on the welcome screen.
pub enum Action {
    /// Open the connect dialog.
    NewConnection,
    /// Connect to a recent device right away.
    Connect(DeviceTarget),
    /// Open a recorded session of the current database.
    OpenSession(SessionRow),
    /// Pick another SQLite database file.
    OpenDatabase,
    /// Open the sessions window (every session, delete).
    BrowseSessions,
}

/// Draws the welcome screen.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `icon` - Application icon for the banner.
/// * `db` - The last used database, whose sessions are listed.
/// * `recent` - Recently used devices, newest first.
/// * `st` - Session list of `db` (read and refreshed by the caller).
/// * `loading` - Name of a session being opened, shown with a spinner.
///
/// # Returns
/// The action the user picked this frame, if any.
pub fn show(
    ui: &mut Ui,
    icon: &egui::TextureHandle,
    db: &DbTarget,
    recent: &[DeviceTarget],
    st: &mut sessions::State,
    loading: Option<&str>,
) -> Option<Action> {
    let mut action = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let width = ui.available_width().min(MAX_W);
        let margin = ((ui.available_width() - width) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(margin);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.add_space(16.0);
                banner(ui, icon);
                ui.add_space(12.0);
                // The sessions box fills the window height when there is room.
                let list_h = (ui.available_height() - 120.0).max(220.0);
                if width >= TWO_COLUMNS_W {
                    ui.columns(2, |c| {
                        start_box(&mut c[0], recent, &mut action);
                        sessions_box(&mut c[1], db, st, loading, list_h, &mut action);
                    });
                } else {
                    start_box(ui, recent, &mut action);
                    ui.add_space(8.0);
                    sessions_box(ui, db, st, loading, list_h, &mut action);
                }
                ui.add_space(16.0);
            });
        });
    });
    action
}

/// The banner: icon, name, version, description and protocol version on an
/// accent-tinted card.
fn banner(ui: &mut Ui, icon: &egui::TextureHandle) {
    let accent = color::accent();
    Frame::new()
        .fill(color::panel_bg().lerp_to_gamma(accent, 0.12))
        .stroke(Stroke::new(1.0, color::border().lerp_to_gamma(accent, 0.35)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(20, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Image::new(icon).fit_to_exact_size(egui::vec2(72.0, 72.0)));
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Welcome to TkmViewer").size(24.0).strong().color(color::title()));
                        ui.label(RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).color(color::dim()));
                    });
                    ui.label(env!("CARGO_PKG_DESCRIPTION"));
                    ui.label(
                        RichText::new(format!(
                            "Connect to a device running TaskMonitor (LibTaskMonitor {SCHEMA_VERSION}) or open a recorded session."
                        ))
                        .small()
                        .color(color::dim()),
                    );
                });
            });
        });
}

/// Start box: new connection, recent devices and database actions.
fn start_box(ui: &mut Ui, recent: &[DeviceTarget], action: &mut Option<Action>) {
    w::panel(ui, "Start", |ui| {
        ui.add_space(4.0);
        // The main action, in the accent color.
        let new = egui::Button::new(RichText::new("New connection…").strong().size(15.0).color(egui::Color32::WHITE))
            .fill(color::accent())
            .min_size(egui::vec2(ui.available_width(), 34.0));
        if ui.add(new).on_hover_text("Connect to a TaskMonitor device and record a live session").clicked() {
            *action = Some(Action::NewConnection);
        }
        ui.add_space(8.0);
        if !recent.is_empty() {
            ui.label(RichText::new("Recent devices").color(color::dim()));
            for t in recent.iter().take(MAX_DEVICES) {
                let text = format!("{}   {}:{}", t.name, t.address, t.port);
                if ui.link(text).on_hover_text("Connect now with the saved settings").clicked() {
                    *action = Some(Action::Connect(t.clone()));
                }
            }
            ui.add_space(8.0);
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Open database file…").on_hover_text("List the sessions of another SQLite database").clicked() {
                *action = Some(Action::OpenDatabase);
            }
            let tip = if super::platform::OS == super::platform::Os::MacOs { "Every session, with delete (⌘O)" } else { "Every session, with delete (Ctrl+O)" };
            if ui.button("Browse all sessions…").on_hover_text(tip).clicked() {
                *action = Some(Action::BrowseSessions);
            }
        });
    });
}

/// Recent sessions box: the database, its sessions newest first, and a
/// click to open one.
fn sessions_box(ui: &mut Ui, db: &DbTarget, st: &mut sessions::State, loading: Option<&str>, list_h: f32, action: &mut Option<Action>) {
    w::panel(ui, "Recent sessions", |ui| {
        ui.horizontal(|ui| {
            w::mode_icon(ui, w::Mode::Saved);
            let kind = match db {
                DbTarget::Sqlite(_) => "SQLite",
                DbTarget::Postgres(_) => "PostgreSQL",
            };
            ui.label(RichText::new(kind).color(color::dim()));
            let refresh_w = w::button_width(ui, "Refresh") + ui.spacing().item_spacing.x;
            ui.scope(|ui| {
                ui.set_max_width((ui.available_width() - refresh_w).max(40.0));
                ui.add(egui::Label::new(RichText::new(db.label()).monospace()).truncate()).on_hover_text(db.detail());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if st.is_loading() {
                    ui.spinner();
                } else if ui.small_button("Refresh").clicked() {
                    st.dirty = true;
                }
            });
        });
        if let Some(what) = loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(format!("Opening {what}…")).color(color::dim()));
            });
        }
        ui.separator();
        // Rows that belong to another database (the settings just changed)
        // are not shown while the new list is read.
        let current = st.target.as_ref() == Some(db);
        if !current || (st.is_loading() && st.rows.is_empty()) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Reading sessions…").color(color::dim()));
            });
            return;
        }
        if let Some(e) = &st.error {
            ui.label(RichText::new(e).color(color::yellow()));
            if matches!(db, DbTarget::Postgres(_)) {
                ui.label(RichText::new("Check the server and password with New connection….").small().color(color::dim()));
            }
            return;
        }
        if st.rows.is_empty() {
            ui.label(RichText::new("No sessions recorded yet. Connect to a device to record the first one.").color(color::dim()));
            return;
        }
        egui::ScrollArea::vertical().id_salt("welcome_sessions").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            for r in &st.rows {
                if session_row(ui, r).clicked() {
                    *action = Some(Action::OpenSession(r.clone()));
                }
            }
        });
    });
}

/// One session as a clickable two-line row: name and state, then device,
/// start time and duration.
///
/// # Returns
/// The row's response; `clicked()` opens the session.
fn session_row(ui: &mut Ui, r: &SessionRow) -> egui::Response {
    // The hover highlight goes under the text, so its slot is taken first.
    let bg = ui.painter().add(egui::Shape::Noop);
    let resp = Frame::new()
        .inner_margin(Margin::symmetric(6, 4))
        .corner_radius(CornerRadius::same(4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(&r.name).strong()).truncate().selectable(false));
            });
            let dur = if r.end > r.start { w::fmt_uptime(r.end - r.start) } else { "not closed".into() };
            let device = if r.device_name.is_empty() { r.device_address.clone() } else { r.device_name.clone() };
            ui.add(
                egui::Label::new(RichText::new(format!("{device}  ·  {}  ·  {dur}", w::fmt_epoch(r.start))).small().color(color::dim()))
                    .truncate()
                    .selectable(false),
            );
        })
        .response
        .interact(Sense::click());
    if resp.hovered() {
        let fill = ui.visuals().widgets.hovered.weak_bg_fill;
        ui.painter().set(bg, egui::epaint::RectShape::filled(resp.rect, CornerRadius::same(4), fill));
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(format!(
        "Open session {}\n{} ({}:{}), {} cores",
        w::fmt_session(&r.hash),
        r.device_name,
        r.device_address,
        r.device_port,
        r.core_count
    ))
}
