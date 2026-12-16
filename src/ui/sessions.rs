// SPDX-License-Identifier: GPL-3.0-or-later

//! Sessions stored in the database (SQLite file or PostgreSQL server):
//! browse, open, delete. Shown in a modal window opened from the top bar.
//!
//! Any database in the TkmReader or TkmCollector schema can be opened (see
//! [`crate::store`]); deleting asks for confirmation first. The list is read
//! on a worker thread, so a slow or unreachable server never stalls the UI.
//! Right-clicking a row copies its session hash or name.

use std::sync::mpsc::{self, Receiver};

use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

use super::widgets::{self as w, color};
use super::{DbBackend, Settings};
use crate::store::{self, DbTarget, SessionRow};

/// A finished session list read: the database and its sessions or error.
type Listing = (DbTarget, Result<Vec<SessionRow>, String>);

/// State of the sessions window.
#[derive(Default)]
pub struct State {
    /// Re-read the session list on the next frame.
    pub dirty: bool,
    /// Database [`Self::rows`] and [`Self::error`] belong to.
    pub target: Option<DbTarget>,
    /// Sessions of the current database, newest first.
    pub rows: Vec<SessionRow>,
    /// Why the list couldn't be read, shown above the table.
    pub error: Option<String>,
    /// Read in progress on a worker thread.
    pending: Option<Receiver<Listing>>,
    /// Selected session id.
    pub selected: Option<i64>,
    /// Session waiting for the user to confirm its deletion.
    pub confirm_delete: Option<SessionRow>,
}

impl State {
    /// True while the session list is being read.
    pub fn is_loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Takes a finished read and starts a new one when [`Self::dirty`] is
    /// set. Call every frame.
    ///
    /// A read of a database other than `db` (the settings changed while it
    /// ran) is dropped and `db` is read instead.
    ///
    /// # Arguments
    /// * `db` - Current database. A missing SQLite file is not an error: it
    ///   is created when the first session is recorded.
    /// * `ctx` - Repainted when the read finishes.
    pub fn update(&mut self, db: &DbTarget, ctx: &egui::Context) {
        if let Some(rx) = &self.pending
            && let Ok((target, res)) = rx.try_recv()
        {
            self.pending = None;
            if &target == db {
                match res {
                    Ok(r) => {
                        self.rows = r;
                        self.error = None;
                    }
                    Err(e) => {
                        self.rows.clear();
                        self.error = Some(e);
                    }
                }
                self.target = Some(target);
            } else {
                self.dirty = true;
            }
        }
        if !self.dirty || self.pending.is_some() {
            return;
        }
        self.dirty = false;
        if let DbTarget::Sqlite(path) = db
            && !path.exists()
        {
            self.rows.clear();
            self.error = Some("Database does not exist yet; it is created on the first recorded session.".into());
            self.target = Some(db.clone());
            return;
        }
        let (tx, rx) = mpsc::channel();
        let db = db.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = store::list_sessions(&db).map_err(|e| format!("Cannot read sessions: {e}"));
            let _ = tx.send((db, res));
            ctx.request_repaint();
        });
        self.pending = Some(rx);
    }
}

/// Draws the sessions window's contents.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `settings` - Its database is listed; "Open database…" switches it to
///   an SQLite file.
/// * `live_hash` - Hash of the session being recorded, which can't be
///   deleted.
/// * `connected` - Whether a device is connected (the database can't be
///   switched then).
/// * `st` - Window state.
/// * `max_table_h` - Height the session list scrolls in.
///
/// # Returns
/// A session the user asked to open (button or double click).
pub fn show(
    ui: &mut Ui,
    settings: &mut Settings,
    live_hash: Option<&str>,
    connected: bool,
    st: &mut State,
    max_table_h: f32,
) -> Option<SessionRow> {
    let db = settings.db();
    st.update(&db, ui.ctx());
    let mut open = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Database").color(color::dim()));
        // The name gets what the buttons leave; long paths keep their tail.
        let sp = ui.spacing().item_spacing.x;
        let buttons = w::button_width(ui, "Refresh") + w::button_width(ui, "Open database…") + 3.0 * sp;
        let max_w = (ui.available_width() - buttons).max(40.0);
        match &db {
            DbTarget::Sqlite(p) => {
                w::path_label(ui, p, max_w);
            }
            DbTarget::Postgres(_) => {
                ui.scope(|ui| {
                    ui.set_max_width(max_w);
                    ui.add(egui::Label::new(RichText::new(db.label()).monospace()).truncate()).on_hover_text(db.detail());
                });
            }
        }
        if st.is_loading() {
            ui.spinner();
        } else if ui.button("Refresh").clicked() {
            st.dirty = true;
        }
        let open_btn = ui.add_enabled(!connected, egui::Button::new("Open database…"));
        let open_btn = if connected { open_btn.on_disabled_hover_text("Disconnect first: live sessions are recorded to the current database") } else { open_btn.on_hover_text("Open an SQLite database file") };
        if open_btn.clicked()
            && let Some(p) = rfd::FileDialog::new().add_filter("SQLite database", &["db", "sqlite", "sqlite3"]).pick_file()
        {
            settings.set_db(DbTarget::Sqlite(p));
            st.selected = None;
            st.dirty = true;
        }
    });
    if let Some(e) = &st.error {
        ui.label(RichText::new(e).color(color::yellow()));
    }
    let note = match settings.db_backend {
        DbBackend::Sqlite => "Files use the TkmReader schema, so databases recorded by tkmreader open here too.",
        DbBackend::Postgres => "Tables use the TkmCollector schema, so sessions recorded by tkm-collector on this server open here too.",
    };
    ui.label(RichText::new(note).small().color(color::dim()));
    ui.add_space(4.0);

    let sel = st.selected.and_then(|id| st.rows.iter().find(|r| r.id == id).cloned());
    ui.horizontal(|ui| {
        let can = sel.is_some();
        if ui.add_enabled(can, egui::Button::new("Open session")).clicked() {
            open = sel.clone();
        }
        let is_live = sel.as_ref().is_some_and(|r| Some(r.hash.as_str()) == live_hash);
        if ui
            .add_enabled(can && !is_live, egui::Button::new("Delete session…"))
            .on_disabled_hover_text("Select a session that is not being recorded")
            .clicked()
        {
            st.confirm_delete = sel.clone();
        }
    });

    TableBuilder::new(ui)
        .striped(true)
        .cell_margin(w::TABLE_CELL_MARGIN)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .max_scroll_height(max_table_h)
        // The session name takes the spare width; the rest fit their content.
        .column(Column::auto())
        .column(Column::remainder().at_least(80.0).clip(true))
        .columns(Column::auto(), 6)
        .header(22.0, |mut h| {
            for t in ["Id", "Name", "Device", "Hash", "Cores", "Started", "Duration", "State"] {
                h.col(|ui| {
                    ui.label(RichText::new(t).strong());
                });
            }
        })
        .body(|body| {
            body.rows(20.0, st.rows.len(), |mut row| {
                let r = &st.rows[row.index()];
                let live = Some(r.hash.as_str()) == live_hash;
                row.set_selected(st.selected == Some(r.id));
                row.col(|ui| {
                    ui.label(RichText::new(r.id.to_string()).monospace());
                });
                row.col(|ui| {
                    ui.label(&r.name);
                });
                row.col(|ui| {
                    ui.label(format!("{} ({}:{})", r.device_name, r.device_address, r.device_port));
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_session(&r.hash)).monospace().color(color::dim()));
                });
                row.col(|ui| {
                    ui.label(r.core_count.to_string());
                });
                row.col(|ui| {
                    ui.label(w::fmt_epoch(r.start));
                });
                row.col(|ui| {
                    if r.end > r.start {
                        ui.label(w::fmt_uptime(r.end - r.start));
                    } else {
                        ui.label("—");
                    }
                });
                row.col(|ui| {
                    if live {
                        ui.label(RichText::new("• recording").color(color::green()));
                    } else if r.end == 0 {
                        ui.label(RichText::new("not closed").color(color::yellow()))
                            .on_hover_text("Still being recorded by another tool, or the recorder stopped without ending it");
                    } else {
                        ui.label(RichText::new("complete").color(color::dim()));
                    }
                });
                let resp = row.response();
                if resp.clicked() {
                    st.selected = Some(r.id);
                }
                if resp.double_clicked() {
                    open = Some(r.clone());
                }
                // Right-click selects the row and offers copies for pasting
                // elsewhere (an issue, a chat with an assistant).
                if resp.secondary_clicked() {
                    st.selected = Some(r.id);
                }
                resp.context_menu(|ui| {
                    let hash = w::fmt_session(&r.hash);
                    if ui.button("Copy session hash").on_hover_text(&hash).clicked() {
                        ui.ctx().copy_text(hash.clone());
                        ui.close();
                    }
                    if ui.button("Copy session name").clicked() {
                        ui.ctx().copy_text(r.name.clone());
                        ui.close();
                    }
                    if ui.button("Copy name and hash").clicked() {
                        ui.ctx().copy_text(format!("{} ({hash})", r.name));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Open session").clicked() {
                        open = Some(r.clone());
                        ui.close();
                    }
                });
            });
        });

    if let Some(r) = st.confirm_delete.clone() {
        // A modal on top of the sessions modal; Esc or a click outside cancels.
        let file = db.label();
        let m = egui::Modal::new(egui::Id::unique("tkmviewer_delete_session")).show(ui.ctx(), |ui| {
            ui.set_max_width(420.0);
            ui.label(RichText::new("Delete session?").strong());
            ui.add_space(4.0);
            ui.label(format!("Delete session \"{}\" and all its samples from {file}?", r.name));
            ui.label(RichText::new("This cannot be undone.").color(color::yellow()));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    ui.close();
                }
                if ui.button(RichText::new("Delete").color(color::red())).clicked() {
                    if let Err(e) = store::delete_session(&db, r.id) {
                        st.error = Some(format!("Delete failed: {e}"));
                    }
                    st.selected = None;
                    st.dirty = true;
                    ui.close();
                }
            });
        });
        if m.should_close() {
            st.confirm_delete = None;
        }
    }
    open
}
