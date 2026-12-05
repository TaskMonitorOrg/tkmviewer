// SPDX-License-Identifier: GPL-3.0-or-later

//! btop-like dashboard: CPU, memory, pressure, top processes, disks, events.
//!
//! Three rows of boxes split the window height; the CPU and memory charts
//! use the short live window, the others the window from the top bar.
//!
//! # See also
//! btop, the layout this follows: <https://github.com/aristocratos/btop>

use egui::{RichText, Ui};

use super::ViewState;
use super::widgets::{self as w, FILL, PlotWindow, Series, View, color, panel_h, time_plot};
use crate::model::Model;

/// Draws the Overview tab, or a waiting message before the first sample.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `v` - Models and chart windows to draw from.
/// * `_vs` - View state (unused here).
pub fn show(ui: &mut Ui, v: &View, _vs: &mut ViewState) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    if m.samples == 0 {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new("Waiting for data…").color(color::dim()).size(18.0));
        });
        return;
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // Three rows that exactly fill the view (6 pt gaps); scroll only
        // when the window is too short for useful charts.
        let h = ((ui.available_height() - 24.0) / 3.0).floor().max(200.0);
        cpu_box(ui, m, hm, v.fast, h);
        ui.add_space(6.0);
        ui.columns(2, |c| {
            mem_box(&mut c[0], m, hm, v.fast, h);
            pressure_box(&mut c[1], m, hm, win, h);
        });
        ui.add_space(6.0);
        ui.columns(2, |c| {
            top_procs_box(&mut c[0], m, h);
            io_box(&mut c[1], m, hm, win, h);
        });
    });
}

/// CPU box: usage chart (grows with the window) and the per-core list
/// (sized to fit, up to four columns).
///
/// # Arguments
/// * `m` - Model for the values; `hm` - model for the chart.
/// * `win` - Chart window; `h` - box height.
fn cpu_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    let total = m.cpu.as_ref().and_then(|c| c.cpu.as_ref()).map(|c| c.all).unwrap_or(0);
    panel_h(ui, &format!("CPU  {total}%"), h, |ui| {
        let Some(st) = &m.cpu else { return };
        // The per-core list keeps the width its content needs; the chart
        // takes the rest and grows with the window.
        let cores = st.core.len();
        let rows_fit = ((ui.available_height() - 24.0) / 21.0).floor().max(1.0) as usize;
        let cols = cores.div_ceil(rows_fit).clamp(1, 4);
        const BAR_W: f32 = 120.0;
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let text_w = |t: String| ui.painter().layout_no_wrap(t, mono.clone(), color::dim()).size().x;
        let name_w = st.core.iter().map(|c| text_w(c.name.clone())).fold(0.0, f32::max);
        let pct_w = text_w("100%".into());
        let sp = ui.spacing().item_spacing.x;
        let col_w = name_w + sp + BAR_W + sp + pct_w;
        let summary = st.cpu.as_ref().map(|c| format!("usr {}%  sys {}%  iow {}%", c.usr, c.sys, c.iow)).unwrap_or_default();
        let cores_w = (col_w * cols as f32 + (cols as f32 - 1.0) * 16.0).max(text_w(summary.clone())) + 4.0;
        let plot_h = ui.available_height();
        let plot_w = (ui.available_width() - cores_w - 16.0).max(200.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui(egui::vec2(plot_w, plot_h), |ui| {
                time_plot(
                    ui,
                    "cpu_total",
                    plot_h,
                    win,
                    Some(100.0),
                    "%",
                    vec![
                        Series::new("total", color::cyan(), hm.cpu_total.all.points_in(win.src, win.from, win.to)).filled(),
                        Series::new("user", color::green(), hm.cpu_total.usr.points_in(win.src, win.from, win.to)),
                        Series::new("system", color::red(), hm.cpu_total.sys.points_in(win.src, win.from, win.to)),
                        Series::new("iowait", color::yellow(), hm.cpu_total.iow.points_in(win.src, win.from, win.to)),
                    ],
                );
            });
            ui.add_space(16.0 - sp);
            ui.allocate_ui(egui::vec2(cores_w, plot_h), |ui| {
                ui.vertical(|ui| {
                    ui.set_width(cores_w);
                    ui.label(RichText::new(summary).monospace().color(color::dim()));
                    egui::ScrollArea::vertical().id_salt("cores").max_height(plot_h - 24.0).show(ui, |ui| {
                        egui::Grid::new("cores").num_columns(cols * 3).spacing([sp, 3.0]).min_row_height(18.0).show(ui, |ui| {
                            for (i, c) in st.core.iter().enumerate() {
                                ui.add_sized([name_w, 18.0], egui::Label::new(RichText::new(&c.name).monospace().color(color::dim())));
                                w::bar(ui, BAR_W, 10.0, c.all as f64);
                                ui.add_sized([pct_w, 18.0], egui::Label::new(RichText::new(format!("{}%", c.all)).monospace()));
                                if (i + 1) % cols == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                    });
                });
            });
        });
    });
}

/// Memory box: used/available/cached/swap meters and the usage chart.
fn mem_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel_h(ui, "Memory", h, |ui| {
        if let Some(mem) = &m.mem {
            let used = mem.mem_total.saturating_sub(mem.mem_available);
            let pct = |a: u64, b: u64| if b == 0 { 0.0 } else { a as f64 / b as f64 * 100.0 };
            w::meter(ui, "used", pct(used, mem.mem_total), &format!("{} / {}", w::fmt_kb(used), w::fmt_kb(mem.mem_total)));
            w::meter(ui, "avail", pct(mem.mem_available, mem.mem_total), &w::fmt_kb(mem.mem_available));
            w::meter(ui, "cached", pct(mem.mem_cached, mem.mem_total), &w::fmt_kb(mem.mem_cached));
            let swap_used = mem.swap_total.saturating_sub(mem.swap_free);
            w::meter(ui, "swap", pct(swap_used, mem.swap_total), &format!("{} / {}", w::fmt_kb(swap_used), w::fmt_kb(mem.swap_total)));
        }
        time_plot(
            ui,
            "mem_pct",
            FILL,
            win,
            Some(100.0),
            "%",
            vec![
                Series::new("mem used", color::purple(), hm.mem_used_pct.points_in(win.src, win.from, win.to)).filled(),
                Series::new("swap used", color::orange(), hm.swap_used_pct.points_in(win.src, win.from, win.to)),
            ],
        );
    });
}

/// Pressure box: PSI avg10 meters and chart (or a note when the kernel
/// or device has no PSI).
fn pressure_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel_h(ui, "Pressure (PSI avg10)", h, |ui| {
        if let Some(p) = &m.psi {
            let v = |d: &Option<crate::proto::monitor::PsiData>| d.as_ref().map(|d| d.avg10 as f64).unwrap_or(0.0);
            w::meter(ui, "cpu", v(&p.cpu_some), &format!("{:.2}%", v(&p.cpu_some)));
            w::meter(ui, "mem", v(&p.mem_some), &format!("{:.2}% full {:.2}%", v(&p.mem_some), v(&p.mem_full)));
            w::meter(ui, "io", v(&p.io_some), &format!("{:.2}% full {:.2}%", v(&p.io_some), v(&p.io_full)));
        } else {
            ui.label(RichText::new("No pressure data (kernel without PSI, or source disabled)").color(color::dim()));
        }
        time_plot(
            ui,
            "psi",
            FILL,
            win,
            None,
            "%",
            vec![
                Series::new("cpu some", color::cyan(), hm.psi_cpu_some.points_in(win.src, win.from, win.to)),
                Series::new("mem some", color::purple(), hm.psi_mem_some.points_in(win.src, win.from, win.to)),
                Series::new("io some", color::orange(), hm.psi_io_some.points_in(win.src, win.from, win.to)),
            ],
        );
    });
}

/// Top processes box: as many of the busiest processes as fit.
fn top_procs_box(ui: &mut Ui, m: &Model, h: f32) {
    panel_h(ui, &format!("Top processes ({} total)", m.procs.len()), h, |ui| {
        let mut v: Vec<_> = m.procs.iter().collect();
        v.sort_by(|a, b| b.cpu_percent.cmp(&a.cpu_percent).then(b.mem_rss.cmp(&a.mem_rss)));
        // As many rows as fit under the header (table rows are 20 pt).
        let row_h = 20.0 + ui.spacing().item_spacing.y;
        let rows = (((ui.available_height() - 22.0 - ui.spacing().item_spacing.y) / row_h).floor() as usize).max(1);
        let v: Vec<_> = v.into_iter().take(rows).collect();
        w::stretch_table_at(ui, "top_procs", 1, &["PID", "Name", "Context", "CPU%", "RSS"], 5, v.len(), None, |ui, r, c| {
            let p = v[r];
            let t = match c {
                0 => RichText::new(p.pid.to_string()).color(color::dim()),
                1 => RichText::new(&p.comm).color(color::title()),
                2 => RichText::new(&p.ctx_name).color(color::dim()),
                3 => RichText::new(format!("{:>3}", p.cpu_percent)).color(w::load_text_color(p.cpu_percent as f64)),
                _ => RichText::new(w::fmt_kb(p.mem_rss)).color(color::title()),
            };
            ui.label(t.monospace());
        });
    });
}

/// Disks and events box: busiest disks and process event counters.
fn io_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel_h(ui, "Disks & events", h, |ui| {
        let mut shown = 0;
        for (name, d) in m.disks.iter().filter(|(_, d)| d.latest.reads_completed + d.latest.writes_completed > 0) {
            if shown >= 4 {
                break;
            }
            w::meter(ui, name, d.busy_pct, &format!("r {}/s w {}/s", w::fmt_count(d.reads_ps), w::fmt_count(d.writes_ps)));
            shown += 1;
        }
        if shown == 0 {
            ui.label(RichText::new("No disk activity").color(color::dim()));
        }
        if let Some(e) = &m.proc_event {
            ui.label(
                RichText::new(format!("fork {}  exec {}  exit {}  uid {}  gid {}", e.fork_count, e.exec_count, e.exit_count, e.uid_count, e.gid_count))
                    .monospace()
                    .color(color::dim()),
            );
        }
        time_plot(
            ui,
            "proc_events",
            FILL,
            win,
            None,
            "",
            vec![
                Series::new("fork", color::green(), hm.ev_fork.points_in(win.src, win.from, win.to)),
                Series::new("exec", color::cyan(), hm.ev_exec.points_in(win.src, win.from, win.to)),
                Series::new("exit", color::red(), hm.ev_exit.points_in(win.src, win.from, win.to)),
            ],
        );
    });
}
