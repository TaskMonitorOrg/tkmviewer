// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-disk I/O rates and wireless link quality.
//!
//! # See also
//! - /proc/diskstats: <https://docs.kernel.org/admin-guide/iostats.html>
//! - /proc/net/wireless: Linux Wireless Extensions (`iwconfig`)

use egui::{RichText, Ui};

use super::widgets::{self as w, FILL, Series, View, color, panel, panel_h, time_plot};
use crate::model::{DiskState, Series as Hist};

/// Draws the Disks & Net tab: charts of the six busiest disks, the block
/// device table and the wireless interfaces.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `v` - Models and chart windows to draw from.
pub fn show(ui: &mut Ui, v: &View) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    let none = Hist::default();
    let hdisk = |n: &str, f: fn(&DiskState) -> &Hist| hm.disks.get(n).map(f).unwrap_or(&none).points_in(win.src, win.from, win.to);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // Busiest disks first in the charts.
        let mut disks: Vec<_> = m.disks.iter().collect();
        disks.sort_by(|a, b| {
            (b.1.latest.io_spent_ms, b.1.latest.reads_completed + b.1.latest.writes_completed)
                .cmp(&(a.1.latest.io_spent_ms, a.1.latest.reads_completed + a.1.latest.writes_completed))
        });
        let top: Vec<_> = disks.iter().take(6).collect();
        ui.columns(2, |c| {
            panel_h(&mut c[0], "Disk busy %", 250.0, |ui| {
                let s = top
                    .iter()
                    .enumerate()
                    .map(|(i, (n, _))| Series::new(n.as_str(), color::series(i), hdisk(n, |d| &d.busy)))
                    .collect();
                time_plot(ui, "disk_busy", FILL, win, Some(100.0), "%", s);
            });
            panel_h(&mut c[1], "Disk operations per second (reads + writes)", 250.0, |ui| {
                let mut s = Vec::new();
                for (i, (n, _)) in top.iter().enumerate() {
                    s.push(Series::new(n.as_str(), color::series(i), hdisk(n, |d| &d.reads)));
                    let mut wr = Series::new(n.as_str(), color::series(i), hdisk(n, |d| &d.writes));
                    wr.fill = true;
                    s.push(wr);
                }
                time_plot(ui, "disk_ops", FILL, win, None, "/s", s);
            });
        });
        ui.add_space(6.0);
        panel(ui, "Block devices", |ui| {
            if disks.is_empty() {
                ui.label(RichText::new("No disk statistics yet.").color(color::dim()));
                return;
            }
            let mut by_name: Vec<_> = m.disks.iter().collect();
            by_name.sort_by(|a, b| a.0.cmp(b.0));
            let headers = ["Device", "Major:Minor", "Busy", "Reads/s", "Writes/s", "In flight", "Reads", "Writes", "Read ms", "Write ms"];
            w::stretch_table(ui, "disks", &headers, headers.len(), by_name.len(), None, |ui, r, c| {
                let (name, d) = by_name[r];
                let e = &d.latest;
                let mono = |ui: &mut Ui, t: String| {
                    ui.label(RichText::new(t).monospace());
                };
                match c {
                    0 => mono(ui, name.clone()),
                    1 => {
                        ui.label(RichText::new(format!("{}:{}", e.node_major, e.node_minor)).monospace().color(color::dim()));
                    }
                    2 => {
                        w::bar(ui, 60.0, 8.0, d.busy_pct);
                        mono(ui, format!("{:.0}%", d.busy_pct));
                    }
                    3 => mono(ui, w::fmt_count(d.reads_ps)),
                    4 => mono(ui, w::fmt_count(d.writes_ps)),
                    5 => mono(ui, e.io_in_progress.to_string()),
                    6 => mono(ui, w::fmt_count(e.reads_completed as f64)),
                    7 => mono(ui, w::fmt_count(e.writes_completed as f64)),
                    8 => mono(ui, w::fmt_count(e.reads_spent_ms as f64)),
                    _ => mono(ui, w::fmt_count(e.writes_spent_ms as f64)),
                }
            });
        });
        ui.add_space(6.0);
        panel(ui, "Wireless", |ui| {
            if m.wlan.is_empty() {
                ui.label(RichText::new("No wireless interfaces reported.").color(color::dim()));
                return;
            }
            let s = hm
                .wlan
                .iter()
                .enumerate()
                .map(|(i, (n, st))| Series::new(n.as_str(), color::series(i), st.link.points_in(win.src, win.from, win.to)))
                .collect();
            time_plot(ui, "wlan_link", 160.0, win, None, "", s);
            egui::Grid::new("wlan").num_columns(11).striped(true).spacing([16.0, 3.0]).show(ui, |ui| {
                for h in ["Interface", "Status", "Link", "Level", "Noise", "nwid", "crypt", "frag", "retry", "misc", "beacon"] {
                    ui.label(RichText::new(h).strong().color(color::dim()));
                }
                ui.end_row();
                for (name, st) in &m.wlan {
                    let f = &st.latest;
                    ui.label(RichText::new(name).monospace());
                    for v in [
                        f.status.clone(),
                        f.quality_link.to_string(),
                        f.quality_level.to_string(),
                        f.quality_noise.to_string(),
                        f.discarded_nwid.to_string(),
                        f.discarded_crypt.to_string(),
                        f.discarded_frag.to_string(),
                        f.discarded_retry.to_string(),
                        f.discarded_misc.to_string(),
                        f.missed_beacon.to_string(),
                    ] {
                        ui.label(RichText::new(v).monospace());
                    }
                    ui.end_row();
                }
            });
        });
    });
}
