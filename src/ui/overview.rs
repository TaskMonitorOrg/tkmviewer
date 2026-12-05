//! btop-like dashboard: CPU, memory, pressure, top processes, disks, events.

use egui::{RichText, Ui};

use super::ViewState;
use super::widgets::{self as w, PlotWindow, Series, View, color, panel, time_plot};
use crate::model::Model;

pub fn show(ui: &mut Ui, v: &View, _vs: &mut ViewState) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    if m.samples == 0 {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new("Waiting for data…").color(color::dim()).size(18.0));
        });
        return;
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let h = ((ui.available_height() - 40.0) / 3.0).clamp(150.0, 320.0);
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

fn cpu_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    let total = m.cpu.as_ref().and_then(|c| c.cpu.as_ref()).map(|c| c.all).unwrap_or(0);
    panel(ui, &format!("CPU  {total}%"), |ui| {
        ui.horizontal_top(|ui| {
            let plot_w = (ui.available_width() * 0.62).max(240.0);
            ui.allocate_ui(egui::vec2(plot_w, h), |ui| {
                time_plot(
                    ui,
                    "cpu_total",
                    h - 8.0,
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
            ui.vertical(|ui| {
                let Some(st) = &m.cpu else { return };
                if let Some(c) = &st.cpu {
                    ui.label(
                        RichText::new(format!("usr {}%  sys {}%  iow {}%", c.usr, c.sys, c.iow))
                            .monospace()
                            .color(color::dim()),
                    );
                }
                let cores = st.core.len();
                let cols = if cores > 16 { 2 } else { 1 };
                egui::ScrollArea::vertical().id_salt("cores").max_height(h - 24.0).show(ui, |ui| {
                    egui::Grid::new("cores").num_columns(cols * 2).spacing([6.0, 3.0]).show(ui, |ui| {
                        let bar_w = (ui.available_width() / cols as f32 - 110.0).max(60.0);
                        for (i, c) in st.core.iter().enumerate() {
                            ui.label(RichText::new(format!("{:>6}", c.name)).monospace().color(color::dim()));
                            ui.horizontal(|ui| {
                                w::bar(ui, bar_w, 10.0, c.all as f64);
                                ui.label(RichText::new(format!("{:>3}%", c.all)).monospace());
                            });
                            if (i + 1) % cols == 0 {
                                ui.end_row();
                            }
                        }
                    });
                });
            });
        });
    });
}

fn mem_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel(ui, "Memory", |ui| {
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
            (h - 110.0).max(90.0),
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

fn pressure_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel(ui, "Pressure (PSI avg10)", |ui| {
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
            (h - 90.0).max(90.0),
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

fn top_procs_box(ui: &mut Ui, m: &Model, h: f32) {
    panel(ui, &format!("Top processes ({} total)", m.procs.len()), |ui| {
        let mut v: Vec<_> = m.procs.iter().collect();
        v.sort_by(|a, b| b.cpu_percent.cmp(&a.cpu_percent).then(b.mem_rss.cmp(&a.mem_rss)));
        let rows = ((h - 40.0) / 18.0).max(5.0) as usize;
        egui::Grid::new("top_procs").striped(true).num_columns(5).spacing([12.0, 2.0]).show(ui, |ui| {
            for hdr in ["PID", "Name", "Context", "CPU%", "RSS"] {
                ui.label(RichText::new(hdr).strong().color(color::dim()));
            }
            ui.end_row();
            for p in v.into_iter().take(rows) {
                ui.label(RichText::new(p.pid.to_string()).monospace().color(color::dim()));
                ui.label(RichText::new(&p.comm).monospace().color(color::title()));
                ui.label(RichText::new(&p.ctx_name).monospace().color(color::dim()));
                ui.label(RichText::new(format!("{:>3}", p.cpu_percent)).monospace().color(w::load_text_color(p.cpu_percent as f64)));
                ui.label(RichText::new(w::fmt_kb(p.mem_rss)).monospace().color(color::title()));
                ui.end_row();
            }
        });
    });
}

fn io_box(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, h: f32) {
    panel(ui, "Disks & events", |ui| {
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
            (h - 30.0 - shown.max(1) as f32 * 22.0).max(80.0),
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
