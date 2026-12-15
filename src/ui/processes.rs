// SPDX-License-Identifier: GPL-3.0-or-later

//! htop-style process table with filter, sort, tree view and a detail pane.
//!
//! The detail pane of the selected process shows its CPU and memory history
//! and, when the device sends ProcAcct, its taskstats accounting (delays,
//! context switches, I/O).
//!
//! # See also
//! - taskstats: <https://docs.kernel.org/accounting/taskstats.html>
//! - Delay accounting: <https://docs.kernel.org/accounting/delay-accounting.html>

use std::collections::{HashMap, HashSet};

use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

use super::widgets::{self as w, PlotWindow, Series, View, color, panel, sort_header, time_plot};
use crate::model::Model;
use crate::proto::monitor::ProcInfoEntry;

/// Sortable columns of the process table.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Col {
    /// Process id.
    Pid,
    /// Process id in the process's own pid namespace (`nstgid`,
    /// LibTaskMonitor v1.4.0).
    Cpid,
    /// Parent process id.
    Ppid,
    /// Command name (case-insensitive).
    Name,
    /// Context (cgroup/container) name.
    Context,
    /// CPU percent.
    #[default]
    Cpu,
    /// Accumulated CPU time.
    CpuTime,
    /// Resident set size.
    Rss,
    /// Proportional set size.
    Pss,
    /// Open file descriptors.
    Fds,
}

/// State of the Processes tab.
pub struct State {
    /// Filter text (name, context or PID).
    pub filter: String,
    /// Sort column.
    pub sort: Col,
    /// Sort descending.
    pub desc: bool,
    /// Show the parent/child tree instead of a flat list.
    pub tree: bool,
    /// PID shown in the detail pane.
    pub selected: Option<u32>,
}

impl Default for State {
    fn default() -> Self {
        Self { filter: String::new(), sort: Col::Cpu, desc: true, tree: false, selected: None }
    }
}

/// Orders two processes by a column, then by PID so the order is stable.
fn cmp(a: &ProcInfoEntry, b: &ProcInfoEntry, col: Col) -> std::cmp::Ordering {
    match col {
        Col::Pid => a.pid.cmp(&b.pid),
        Col::Cpid => a.nstgid.cmp(&b.nstgid),
        Col::Ppid => a.ppid.cmp(&b.ppid),
        Col::Name => a.comm.to_lowercase().cmp(&b.comm.to_lowercase()),
        Col::Context => a.ctx_name.cmp(&b.ctx_name),
        Col::Cpu => a.cpu_percent.cmp(&b.cpu_percent),
        Col::CpuTime => a.cpu_time.cmp(&b.cpu_time),
        Col::Rss => a.mem_rss.cmp(&b.mem_rss),
        Col::Pss => a.mem_pss.cmp(&b.mem_pss),
        Col::Fds => a.fd_count.cmp(&b.fd_count),
    }
    .then(a.pid.cmp(&b.pid))
}

/// The rows to draw, filtered and sorted.
///
/// In tree mode children follow their parent (sorted among siblings), and
/// a filter match keeps its ancestors so the path to it stays visible.
///
/// # Returns
/// `(entry, tree depth)` pairs; depth is 0 in flat mode.
fn rows<'a>(m: &'a Model, st: &State) -> Vec<(&'a ProcInfoEntry, usize)> {
    let f = st.filter.to_lowercase();
    let matches = |p: &ProcInfoEntry| {
        f.is_empty()
            || p.comm.to_lowercase().contains(&f)
            || p.ctx_name.to_lowercase().contains(&f)
            || p.pid.to_string() == f
    };
    let order = |a: &&ProcInfoEntry, b: &&ProcInfoEntry| {
        let o = cmp(a, b, st.sort);
        if st.desc { o.reverse() } else { o }
    };
    if !st.tree {
        let mut v: Vec<_> = m.procs.iter().filter(|p| matches(p)).collect();
        v.sort_by(order);
        return v.into_iter().map(|p| (p, 0)).collect();
    }
    // Tree: keep matching processes plus their ancestors.
    let by_pid: HashMap<u32, &ProcInfoEntry> = m.procs.iter().map(|p| (p.pid, p)).collect();
    let mut keep: HashSet<u32> = HashSet::new();
    for p in m.procs.iter().filter(|p| matches(p)) {
        let mut cur = Some(p);
        let mut guard = 0;
        while let Some(c) = cur {
            if !keep.insert(c.pid) || guard > 512 {
                break;
            }
            guard += 1;
            cur = by_pid.get(&c.ppid).copied().filter(|pp| pp.pid != c.pid);
        }
    }
    let mut children: HashMap<u32, Vec<&ProcInfoEntry>> = HashMap::new();
    let mut roots = Vec::new();
    for p in m.procs.iter().filter(|p| keep.contains(&p.pid)) {
        if p.ppid != p.pid && keep.contains(&p.ppid) {
            children.entry(p.ppid).or_default().push(p);
        } else {
            roots.push(p);
        }
    }
    roots.sort_by(order);
    for v in children.values_mut() {
        v.sort_by(order);
    }
    let mut out = Vec::new();
    let mut stack: Vec<(&ProcInfoEntry, usize)> = roots.into_iter().rev().map(|p| (p, 0)).collect();
    let mut seen = HashSet::new();
    while let Some((p, d)) = stack.pop() {
        if !seen.insert(p.pid) {
            continue;
        }
        out.push((p, d));
        if let Some(ch) = children.get(&p.pid) {
            for c in ch.iter().rev() {
                stack.push((c, d + 1));
            }
        }
    }
    out
}

/// Draws the Processes tab: filter bar, table and the detail pane of the
/// selected process.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `v` - Models and chart windows to draw from.
/// * `st` - Tab state.
pub fn show(ui: &mut Ui, v: &View, st: &mut State) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    ui.horizontal(|ui| {
        ui.label("Filter");
        ui.add(egui::TextEdit::singleline(&mut st.filter).hint_text("name, context or PID").desired_width(220.0));
        if !st.filter.is_empty() && ui.small_button("×").clicked() {
            st.filter.clear();
        }
        ui.checkbox(&mut st.tree, "Tree");
        ui.label(RichText::new(format!("{} processes", m.procs.len())).color(color::dim()));
        if m.procs_t.monotonic > 0 {
            ui.label(RichText::new(format!("snapshot at {}", w::fmt_axis_time(win.src, m.procs_t.get(win.src) as f64))).color(color::dim()));
        }
    });
    ui.add_space(4.0);

    if st.selected.is_some_and(|pid| !m.procs.iter().any(|p| p.pid == pid) && !m.proc_acct.contains_key(&pid)) {
        st.selected = None;
    }
    let list = rows(m, st);
    if let Some(pid) = st.selected {
        let full = ui.available_rect_before_wrap();
        let detail_w = 420.0_f32.min(full.width() * 0.45);
        let mut left = full;
        left.max.x -= detail_w + 12.0;
        let mut right = full;
        right.min.x = full.max.x - detail_w;
        ui.scope_builder(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
            table(ui, &list, st);
        });
        ui.painter().vline(left.max.x + 6.0, full.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        ui.scope_builder(egui::UiBuilder::new().max_rect(right).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
            detail(ui, m, hm, win, pid, st);
        });
        ui.allocate_rect(full, egui::Sense::hover());
    } else {
        table(ui, &list, st);
    }
}

/// The process table; clicking a row selects (or deselects) it.
fn table(ui: &mut Ui, list: &[(&ProcInfoEntry, usize)], st: &mut State) {
    let row_h = 20.0;
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::exact(64.0))
        .column(Column::exact(64.0))
        .column(Column::exact(64.0))
        .column(Column::remainder().at_least(120.0).clip(true))
        .column(Column::initial(130.0).at_least(60.0).clip(true))
        .column(Column::exact(92.0))
        .column(Column::exact(108.0))
        .column(Column::exact(84.0))
        .column(Column::exact(84.0))
        .column(Column::exact(52.0))
        .header(22.0, |mut h| {
            for (label, col) in [
                ("PID", Col::Pid),
                ("CPID", Col::Cpid),
                ("PPID", Col::Ppid),
                ("Name", Col::Name),
                ("Context", Col::Context),
                ("CPU%", Col::Cpu),
                ("CPU time", Col::CpuTime),
                ("RSS", Col::Rss),
                ("PSS", Col::Pss),
                ("FDs", Col::Fds),
            ] {
                h.col(|ui| sort_header(ui, label, col, &mut st.sort, &mut st.desc));
            }
        })
        .body(|body| {
            body.rows(row_h, list.len(), |mut row| {
                let (p, depth) = list[row.index()];
                row.set_selected(st.selected == Some(p.pid));
                row.col(|ui| {
                    ui.label(RichText::new(p.pid.to_string()).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(p.nstgid.to_string()).monospace().color(color::dim()));
                });
                row.col(|ui| {
                    ui.label(RichText::new(p.ppid.to_string()).monospace().color(color::dim()));
                });
                row.col(|ui| {
                    let indent = if depth > 0 { format!("{}· ", "   ".repeat(depth)) } else { String::new() };
                    ui.label(RichText::new(format!("{indent}{}", p.comm)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&p.ctx_name).monospace().color(color::dim()));
                });
                row.col(|ui| {
                    w::bar(ui, 40.0, 8.0, p.cpu_percent as f64);
                    ui.label(RichText::new(format!("{:>3}", p.cpu_percent)).monospace().color(w::load_text_color(p.cpu_percent as f64)));
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_ticks(p.cpu_time)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_kb(p.mem_rss)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(w::fmt_kb(p.mem_pss)).monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(p.fd_count.to_string()).monospace());
                });
                if row.response().clicked() {
                    st.selected = if st.selected == Some(p.pid) { None } else { Some(p.pid) };
                }
            });
        });
}

/// Detail pane of one process: CPU and memory charts and accounting.
///
/// # Arguments
/// * `m` - Model for the values (latest or at the cursor).
/// * `hm` - Model for the charts.
/// * `win` - Chart window.
/// * `pid` - Process to show.
/// * `st` - Tab state (the close button clears the selection).
fn detail(ui: &mut Ui, m: &Model, hm: &Model, win: PlotWindow, pid: u32, st: &mut State) {
    let info = m.procs.iter().find(|p| p.pid == pid);
    ui.horizontal(|ui| {
        let name = info.map(|p| p.comm.as_str()).or_else(|| m.proc_acct.get(&pid).map(|a| a.0.ac_comm.as_str())).unwrap_or("?");
        ui.label(RichText::new(format!("{name}  [{pid}]")).strong().size(16.0).color(color::accent_text()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("×").clicked() {
                st.selected = None;
            }
        });
    });
    egui::ScrollArea::vertical().show(ui, |ui| {
        if let Some(p) = info {
            egui::Grid::new("pinfo").num_columns(2).spacing([16.0, 2.0]).show(ui, |ui| {
                kv(ui, "CPID", p.nstgid.to_string());
                kv(ui, "Parent PID", p.ppid.to_string());
                kv(ui, "Context", format!("{} ({:x})", p.ctx_name, p.ctx_id));
                kv(ui, "CPU", format!("{}%", p.cpu_percent));
                kv(ui, "CPU time", w::fmt_ticks(p.cpu_time));
                kv(ui, "RSS", w::fmt_kb(p.mem_rss));
                kv(ui, "PSS", w::fmt_kb(p.mem_pss));
                kv(ui, "Open FDs", p.fd_count.to_string());
            });
        }
        if let Some(h) = hm.proc_hist.get(&pid) {
            ui.add_space(6.0);
            panel(ui, "CPU %", |ui| {
                time_plot(ui, "pcpu", 120.0, win, None, "%", vec![Series::new("cpu", color::cyan(), h.cpu.points_in(win.src, win.from, win.to)).filled()]);
            });
            ui.add_space(4.0);
            panel(ui, "Memory", |ui| {
                time_plot(
                    ui,
                    "pmem",
                    120.0,
                    win,
                    None,
                    "MiB",
                    vec![
                        Series::new("rss", color::purple(), h.rss.points_in(win.src, win.from, win.to)).filled(),
                        Series::new("pss", color::orange(), h.pss.points_in(win.src, win.from, win.to)),
                    ],
                );
            });
        }
        if let Some((a, _)) = m.proc_acct.get(&pid) {
            ui.add_space(6.0);
            panel(ui, "Accounting (taskstats)", |ui| {
                egui::Grid::new("pacct").num_columns(2).spacing([16.0, 2.0]).striped(true).show(ui, |ui| {
                    kv(ui, "UID / GID", format!("{} / {}", a.ac_uid, a.ac_gid));
                    kv(ui, "utime / stime", format!("{} / {} µs", a.ac_utime, a.ac_stime));
                    if let Some(c) = &a.cpu {
                        kv(ui, "CPU delay total", format!("{} ns ({} waits)", c.cpu_delay_total, c.cpu_count));
                        kv(ui, "CPU delay avg", format!("{} ns", c.cpu_delay_average));
                    }
                    if let Some(mm) = &a.mem {
                        kv(ui, "RSS high-water", w::fmt_kb(mm.hiwater_rss));
                        kv(ui, "VM high-water", w::fmt_kb(mm.hiwater_vm));
                    }
                    if let Some(c) = &a.ctx {
                        kv(ui, "Ctx switches vol/invol", format!("{} / {}", c.nvcsw, c.nivcsw));
                    }
                    if let Some(io) = &a.io {
                        kv(ui, "Storage read", w::fmt_bytes(io.read_bytes));
                        kv(ui, "Storage write", w::fmt_bytes(io.write_bytes));
                        kv(ui, "Read / write chars", format!("{} / {}", w::fmt_bytes(io.read_char), w::fmt_bytes(io.write_char)));
                        kv(ui, "Read / write syscalls", format!("{} / {}", io.read_syscalls, io.write_syscalls));
                        kv(ui, "Block I/O delay", format!("{} ns ({} waits)", io.blkio_delay_total, io.blkio_count));
                    }
                    if let Some(s) = &a.swp {
                        kv(ui, "Swap-in delay", format!("{} ns ({} waits)", s.swapin_delay_total, s.swapin_count));
                    }
                    if let Some(r) = &a.reclaim {
                        kv(ui, "Reclaim delay", format!("{} ns ({} waits)", r.freepages_delay_total, r.freepages_count));
                    }
                    if let Some(t) = &a.thrashing {
                        kv(ui, "Thrashing delay", format!("{} ns ({} waits)", t.thrashing_delay_total, t.thrashing_count));
                    }
                });
            });
        }
    });
}

/// One key/value row of a two-column `egui::Grid` (dim key, monospace value).
pub fn kv(ui: &mut Ui, k: &str, v: String) {
    ui.label(RichText::new(k).color(color::dim()));
    ui.label(RichText::new(v).monospace());
    ui.end_row();
}
