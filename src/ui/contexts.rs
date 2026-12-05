//! Per-context (namespace group / cgroup) totals with history.

use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

use super::widgets::{self as w, FILL, Series, View, color, panel_h, sort_header, time_plot};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Col {
    Name,
    #[default]
    Cpu,
    CpuTime,
    Rss,
    Pss,
    Fds,
    Procs,
}

pub struct State {
    pub sort: Col,
    pub desc: bool,
    pub selected: Option<u64>,
}

impl Default for State {
    fn default() -> Self {
        Self { sort: Col::Cpu, desc: true, selected: None }
    }
}

pub fn show(ui: &mut Ui, v: &View, st: &mut State) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    if m.contexts.is_empty() {
        ui.label(RichText::new("No context data yet (ContextInfo lane).").color(color::dim()));
        return;
    }
    let mut counts = std::collections::HashMap::<u64, usize>::new();
    for p in &m.procs {
        *counts.entry(p.ctx_id).or_default() += 1;
    }

    // Charts of the five busiest contexts.
    let mut top: Vec<_> = m.contexts.iter().collect();
    top.sort_by(|a, b| b.total_cpu_percent.cmp(&a.total_cpu_percent).then(b.total_mem_rss.cmp(&a.total_mem_rss)));
    let top: Vec<_> = top.into_iter().take(5).collect();
    ui.columns(2, |c| {
        panel_h(&mut c[0], "CPU % by context (top 5)", 220.0, |ui| {
            let s = top
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    hm.ctx_hist.get(&e.ctx_id).map(|h| Series::new(&e.ctx_name, color::series(i), h.cpu.points_in(win.src, win.from, win.to)))
                })
                .collect();
            time_plot(ui, "ctx_cpu", FILL, win, None, "%", s);
        });
        panel_h(&mut c[1], "RSS by context (top 5)", 220.0, |ui| {
            let s = top
                .iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    hm.ctx_hist.get(&e.ctx_id).map(|h| Series::new(&e.ctx_name, color::series(i), h.rss.points_in(win.src, win.from, win.to)))
                })
                .collect();
            time_plot(ui, "ctx_rss", FILL, win, None, "MiB", s);
        });
    });
    ui.add_space(6.0);

    let mut list: Vec<_> = m.contexts.iter().collect();
    list.sort_by(|a, b| {
        let o = match st.sort {
            Col::Name => a.ctx_name.cmp(&b.ctx_name),
            Col::Cpu => a.total_cpu_percent.cmp(&b.total_cpu_percent),
            Col::CpuTime => a.total_cpu_time.cmp(&b.total_cpu_time),
            Col::Rss => a.total_mem_rss.cmp(&b.total_mem_rss),
            Col::Pss => a.total_mem_pss.cmp(&b.total_mem_pss),
            Col::Fds => a.total_fd_count.cmp(&b.total_fd_count),
            Col::Procs => counts.get(&a.ctx_id).cmp(&counts.get(&b.ctx_id)),
        }
        .then(a.ctx_id.cmp(&b.ctx_id));
        if st.desc { o.reverse() } else { o }
    });

    let sel_procs: Vec<_> = st
        .selected
        .map(|id| m.procs.iter().filter(|p| p.ctx_id == id).collect())
        .unwrap_or_default();
    let table_h = if st.selected.is_some() { (ui.available_height() - 240.0).max(120.0) } else { ui.available_height() };
    TableBuilder::new(ui)
        .max_scroll_height(table_h)
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(240.0).at_least(80.0).clip(true))
        .column(Column::initial(150.0).at_least(80.0))
        .column(Column::initial(110.0))
        .column(Column::initial(120.0))
        .column(Column::initial(100.0))
        .column(Column::initial(100.0))
        .column(Column::initial(70.0))
        .column(Column::remainder())
        .header(22.0, |mut h| {
            for (label, col) in [
                ("Context", Col::Name),
                ("CPU%", Col::Cpu),
                ("CPU time", Col::CpuTime),
                ("RSS", Col::Rss),
                ("PSS", Col::Pss),
                ("FDs", Col::Fds),
                ("Procs", Col::Procs),
            ] {
                h.col(|ui| sort_header(ui, label, col, &mut st.sort, &mut st.desc));
            }
            h.col(|ui| {
                ui.label(RichText::new("Id").strong());
            });
        })
        .body(|body| {
            body.rows(20.0, list.len(), |mut row| {
                let c = list[row.index()];
                row.set_selected(st.selected == Some(c.ctx_id));
                row.col(|ui| {
                    ui.label(RichText::new(&c.ctx_name).monospace());
                });
                row.col(|ui| {
                    w::bar(ui, 60.0, 8.0, c.total_cpu_percent as f64);
                    ui.label(RichText::new(c.total_cpu_percent.to_string()).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_ticks(c.total_cpu_time)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_kb(c.total_mem_rss)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_kb(c.total_mem_pss)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(c.total_fd_count.to_string()).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(counts.get(&c.ctx_id).copied().unwrap_or(0).to_string()).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(format!("{:016x}", c.ctx_id)).monospace().color(color::dim()));
                });
                if row.response().clicked() {
                    st.selected = if st.selected == Some(c.ctx_id) { None } else { Some(c.ctx_id) };
                }
            });
        });
    if st.selected.is_some() {
        ui.separator();
        {
            ui.label(RichText::new(format!("{} processes in selected context", sel_procs.len())).color(color::accent_text()));
            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::Grid::new("ctx_proc_grid").striped(true).num_columns(4).spacing([16.0, 2.0]).show(ui, |ui| {
                    for h in ["PID", "Name", "CPU%", "RSS"] {
                        ui.label(RichText::new(h).strong().color(color::dim()));
                    }
                    ui.end_row();
                    let mut v = sel_procs.clone();
                    v.sort_by_key(|p| std::cmp::Reverse(p.cpu_percent));
                    for p in v {
                        ui.label(RichText::new(p.pid.to_string()).monospace());
                        ui.label(RichText::new(&p.comm).monospace());
                        ui.label(RichText::new(p.cpu_percent.to_string()).monospace());
                        ui.label(RichText::new(w::fmt_kb(p.mem_rss)).monospace());
                        ui.end_row();
                    }
                });
            });
        }
    }

}
