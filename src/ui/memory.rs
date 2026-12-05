//! Extended meminfo, VM counter rates and buddy allocator state.

use egui::{RichText, Ui};

use super::processes::kv;
use super::widgets::{self as w, FILL, Series, View, color, panel_h, time_plot};
use crate::model::{VM_FIELDS, vm_values};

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
                    v.fast,
                    None,
                    "MiB",
                    vec![
                        Series::new("available", color::green(), hm.mem_avail_mb.points_in(v.fast.src, v.fast.from, v.fast.to)),
                        Series::new("cached", color::cyan(), hm.mem_cached_mb.points_in(v.fast.src, v.fast.from, v.fast.to)),
                        Series::new("active", color::purple(), hm.mem_active_mb.points_in(v.fast.src, v.fast.from, v.fast.to)),
                        Series::new("inactive", color::blue(), hm.mem_inactive_mb.points_in(v.fast.src, v.fast.from, v.fast.to)),
                        Series::new("slab", color::orange(), hm.mem_slab_mb.points_in(v.fast.src, v.fast.from, v.fast.to)),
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
        // Tall enough for every /proc/meminfo line; the vmstat list scrolls.
        let table_row = ui.available_height().max(500.0);
        ui.columns(3, |c| {
            panel_h(&mut c[0], "/proc/meminfo", table_row, |ui| {
                let Some(mem) = &m.mem else {
                    ui.label(RichText::new("No data").color(color::dim()));
                    return;
                };
                egui::Grid::new("meminfo").num_columns(2).striped(true).spacing([16.0, 2.0]).show(ui, |ui| {
                    for (k, v) in [
                        ("MemTotal", mem.mem_total),
                        ("MemFree", mem.mem_free),
                        ("MemAvailable", mem.mem_available),
                        ("Cached", mem.mem_cached),
                        ("Active", mem.active),
                        ("Inactive", mem.inactive),
                        ("Slab", mem.slab),
                        ("KReclaimable", mem.kreclaimable),
                        ("SReclaimable", mem.sreclaimable),
                        ("SUnreclaim", mem.sunreclaim),
                        ("KernelStack", mem.kernel_stack),
                        ("SwapTotal", mem.swap_total),
                        ("SwapFree", mem.swap_free),
                        ("SwapCached", mem.swap_cached),
                        ("CmaTotal", mem.cma_total),
                        ("CmaFree", mem.cma_free),
                    ] {
                        kv(ui, k, w::fmt_kb(v));
                    }
                    kv(ui, "Available %", format!("{}%", mem.mem_percent));
                    kv(ui, "Swap free %", format!("{}%", mem.swap_percent));
                });
            });
            panel_h(&mut c[1], "/proc/vmstat", table_row, |ui| {
                let Some((vm, _)) = &m.vm else {
                    ui.label(RichText::new("No data").color(color::dim()));
                    return;
                };
                let vals = vm_values(vm);
                egui::ScrollArea::vertical().id_salt("vm").max_height(ui.available_height()).show(ui, |ui| {
                    egui::Grid::new("vmstat").num_columns(3).striped(true).spacing([16.0, 2.0]).show(ui, |ui| {
                        for hd in ["Counter", "Total", "Rate/s"] {
                            ui.label(RichText::new(hd).strong().color(color::dim()));
                        }
                        ui.end_row();
                        for k in 0..32 {
                            ui.label(RichText::new(VM_FIELDS[k]).monospace());
                            ui.label(RichText::new(w::fmt_count(vals[k] as f64)).monospace());
                            let r = m.vm_rates[k];
                            ui.label(RichText::new(w::fmt_count(r)).monospace().color(if r > 0.0 { color::yellow() } else { color::dim() }));
                            ui.end_row();
                        }
                    });
                });
            });
            panel_h(&mut c[2], "/proc/buddyinfo (free blocks per order)", table_row, |ui| {
                if m.buddy.is_empty() {
                    ui.label(RichText::new("No data").color(color::dim()));
                    return;
                }
                egui::ScrollArea::horizontal().id_salt("buddy").show(ui, |ui| {
                    let orders = m.buddy.iter().map(|b| b.data.split_whitespace().count()).max().unwrap_or(0);
                    egui::Grid::new("buddy").num_columns(orders + 2).striped(true).spacing([10.0, 2.0]).show(ui, |ui| {
                        ui.label(RichText::new("Node").strong().color(color::dim()));
                        ui.label(RichText::new("Zone").strong().color(color::dim()));
                        for o in 0..orders {
                            ui.label(RichText::new(o.to_string()).strong().color(color::dim()));
                        }
                        ui.end_row();
                        for b in &m.buddy {
                            ui.label(RichText::new(&b.name).monospace());
                            ui.label(RichText::new(&b.zone).monospace());
                            for v in b.data.split_whitespace() {
                                ui.label(RichText::new(v).monospace());
                            }
                            ui.end_row();
                        }
                    });
                });
            });
        });
    });
}
