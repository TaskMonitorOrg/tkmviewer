// SPDX-License-Identifier: GPL-3.0-or-later

//! Extended meminfo, VM counter rates and buddy allocator state.
//!
//! # See also
//! - /proc/meminfo: <https://docs.kernel.org/filesystems/proc.html#meminfo>
//! - /proc/vmstat and /proc/buddyinfo: proc(5),
//!   <https://man7.org/linux/man-pages/man5/proc.5.html>

use egui::{RichText, Ui};

use super::widgets::{self as w, FILL, Series, View, color, panel, panel_h, time_plot};
use crate::model::{VM_FIELDS, vm_values};

/// Draws the Memory tab: breakdown and paging charts, the meminfo and
/// vmstat tables side by side, and the buddyinfo table across the full
/// width below them.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `v` - Models and chart windows to draw from.
pub fn show(ui: &mut Ui, v: &View) {
    let (m, hm, win) = (v.now, v.hist, v.win);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        const CHART_ROW: f32 = 270.0;
        ui.columns(2, |c| {
            panel_h(&mut c[0], "Memory breakdown", CHART_ROW, |ui| {
                time_plot(
                    ui,
                    "mem_breakdown",
                    FILL,
                    win,
                    None,
                    "MiB",
                    vec![
                        Series::new("available", color::green(), hm.mem_avail_mb.points_in(win.src, win.from, win.to)),
                        Series::new("cached", color::cyan(), hm.mem_cached_mb.points_in(win.src, win.from, win.to)),
                        Series::new("active", color::purple(), hm.mem_active_mb.points_in(win.src, win.from, win.to)),
                        Series::new("inactive", color::blue(), hm.mem_inactive_mb.points_in(win.src, win.from, win.to)),
                        Series::new("slab", color::orange(), hm.mem_slab_mb.points_in(win.src, win.from, win.to)),
                    ],
                );
            });
            panel_h(&mut c[1], "Paging (per second)", CHART_ROW, |ui| {
                if m.vm.is_none() {
                    ui.label(RichText::new("No VM statistics (SysProcVMStat not enabled on device).").color(color::dim()));
                }
                time_plot(
                    ui,
                    "vm_rates",
                    FILL,
                    win,
                    None,
                    "/s",
                    vec![
                        Series::new("major faults", color::red(), hm.vm_majfault.points_in(win.src, win.from, win.to)),
                        Series::new("swap in", color::orange(), hm.vm_swpin.points_in(win.src, win.from, win.to)),
                        Series::new("swap out", color::yellow(), hm.vm_swpout.points_in(win.src, win.from, win.to)),
                        Series::new("page in", color::cyan(), hm.vm_pgin.points_in(win.src, win.from, win.to)),
                        Series::new("page out", color::purple(), hm.vm_pgout.points_in(win.src, win.from, win.to)),
                    ],
                );
            });
        });
        ui.add_space(6.0);
        // The buddyinfo table below keeps all its rows (title, header and
        // a row per zone); meminfo and vmstat share what is left, at least
        // 260 pt, and scroll inside it.
        let buddy_h = 18.0 + 24.0 + 26.0 + 24.0 * m.buddy.len().max(1) as f32;
        let table_row = (ui.available_height() - 6.0 - buddy_h).max(260.0);
        ui.columns(2, |c| {
            panel_h(&mut c[0], "/proc/meminfo", table_row, |ui| {
                let Some(mem) = &m.mem else {
                    ui.label(RichText::new("No data").color(color::dim()));
                    return;
                };
                let rows = [
                    ("MemTotal", w::fmt_kb(mem.mem_total)),
                    ("MemFree", w::fmt_kb(mem.mem_free)),
                    ("MemAvailable", w::fmt_kb(mem.mem_available)),
                    ("Cached", w::fmt_kb(mem.mem_cached)),
                    ("Active", w::fmt_kb(mem.active)),
                    ("Inactive", w::fmt_kb(mem.inactive)),
                    ("Slab", w::fmt_kb(mem.slab)),
                    ("KReclaimable", w::fmt_kb(mem.kreclaimable)),
                    ("SReclaimable", w::fmt_kb(mem.sreclaimable)),
                    ("SUnreclaim", w::fmt_kb(mem.sunreclaim)),
                    ("KernelStack", w::fmt_kb(mem.kernel_stack)),
                    ("SwapTotal", w::fmt_kb(mem.swap_total)),
                    ("SwapFree", w::fmt_kb(mem.swap_free)),
                    ("SwapCached", w::fmt_kb(mem.swap_cached)),
                    ("CmaTotal", w::fmt_kb(mem.cma_total)),
                    ("CmaFree", w::fmt_kb(mem.cma_free)),
                    ("Available %", format!("{}%", mem.mem_percent)),
                    ("Swap free %", format!("{}%", mem.swap_percent)),
                ];
                let h = ui.available_height() - 22.0;
                w::stretch_table(ui, "meminfo", &["Field", "Value"], 2, rows.len(), Some(h), |ui, r, c| {
                    if c == 0 {
                        ui.label(RichText::new(rows[r].0).color(color::dim()));
                    } else {
                        ui.label(RichText::new(&rows[r].1).monospace());
                    }
                });
            });
            panel_h(&mut c[1], "/proc/vmstat", table_row, |ui| {
                let Some((vm, _)) = &m.vm else {
                    ui.label(RichText::new("No data").color(color::dim()));
                    return;
                };
                let vals = vm_values(vm);
                let h = ui.available_height() - 22.0;
                w::stretch_table(ui, "vmstat", &["Counter", "Total", "Rate/s"], 3, 32, Some(h), |ui, k, c| {
                    match c {
                        0 => ui.label(RichText::new(VM_FIELDS[k]).monospace()),
                        1 => ui.label(RichText::new(w::fmt_count(vals[k] as f64)).monospace()),
                        _ => {
                            let r = m.vm_rates[k];
                            ui.label(RichText::new(w::fmt_count(r)).monospace().color(if r > 0.0 { color::yellow() } else { color::dim() }))
                        }
                    };
                });
            });
        });
        ui.add_space(6.0);
        // Full width: one column per allocation order, "Node" takes the spare width.
        panel(ui, "/proc/buddyinfo (free blocks per order)", |ui| {
            if m.buddy.is_empty() {
                ui.label(RichText::new("No data").color(color::dim()));
                return;
            }
            let orders = m.buddy.iter().map(|b| b.data.split_whitespace().count()).max().unwrap_or(0);
            let order_names: Vec<String> = (0..orders).map(|o| o.to_string()).collect();
            let headers: Vec<&str> = ["Node", "Zone"].into_iter().chain(order_names.iter().map(String::as_str)).collect();
            w::stretch_table(ui, "buddy", &headers, orders + 2, m.buddy.len(), None, |ui, r, c| {
                let b = &m.buddy[r];
                let t = match c {
                    0 => b.name.as_str(),
                    1 => b.zone.as_str(),
                    n => b.data.split_whitespace().nth(n - 2).unwrap_or(""),
                };
                ui.label(RichText::new(t).monospace());
            });
        });
    });
}
