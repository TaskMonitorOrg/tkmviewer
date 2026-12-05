//! Extended meminfo, VM counter rates and buddy allocator state.

use egui::{RichText, Ui};

use super::processes::kv;
use super::widgets::{self as w, PlotWindow, Series, color, panel, time_plot};
use crate::model::{Model, VM_FIELDS, vm_values};

pub fn show(ui: &mut Ui, m: &Model, win: PlotWindow) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.columns(2, |c| {
            panel(&mut c[0], "Memory breakdown", |ui| {
                time_plot(
                    ui,
                    "mem_breakdown",
                    220.0,
                    win,
                    None,
                    "MiB",
                    vec![
                        Series::new("available", color::GREEN, m.mem_avail_mb.points(win.src, win.from)),
                        Series::new("cached", color::CYAN, m.mem_cached_mb.points(win.src, win.from)),
                        Series::new("active", color::PURPLE, m.mem_active_mb.points(win.src, win.from)),
                        Series::new("inactive", color::BLUE, m.mem_inactive_mb.points(win.src, win.from)),
                        Series::new("slab", color::ORANGE, m.mem_slab_mb.points(win.src, win.from)),
                    ],
                );
            });
            panel(&mut c[1], "Paging (per second)", |ui| {
                if m.vm.is_none() {
                    ui.label(RichText::new("No VM statistics (SysProcVMStat not enabled on device).").color(color::DIM));
                }
                time_plot(
                    ui,
                    "vm_rates",
                    220.0,
                    win,
                    None,
                    "/s",
                    vec![
                        Series::new("major faults", color::RED, m.vm_majfault.points(win.src, win.from)),
                        Series::new("swap in", color::ORANGE, m.vm_swpin.points(win.src, win.from)),
                        Series::new("swap out", color::YELLOW, m.vm_swpout.points(win.src, win.from)),
                        Series::new("page in", color::CYAN, m.vm_pgin.points(win.src, win.from)),
                        Series::new("page out", color::PURPLE, m.vm_pgout.points(win.src, win.from)),
                    ],
                );
            });
        });
        ui.add_space(6.0);
        ui.columns(3, |c| {
            panel(&mut c[0], "/proc/meminfo", |ui| {
                let Some(mem) = &m.mem else {
                    ui.label(RichText::new("No data").color(color::DIM));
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
            panel(&mut c[1], "/proc/vmstat", |ui| {
                let Some((vm, _)) = &m.vm else {
                    ui.label(RichText::new("No data").color(color::DIM));
                    return;
                };
                let vals = vm_values(vm);
                egui::ScrollArea::vertical().id_salt("vm").max_height(420.0).show(ui, |ui| {
                    egui::Grid::new("vmstat").num_columns(3).striped(true).spacing([16.0, 2.0]).show(ui, |ui| {
                        for h in ["Counter", "Total", "Rate/s"] {
                            ui.label(RichText::new(h).strong().color(color::DIM));
                        }
                        ui.end_row();
                        for k in 0..32 {
                            ui.label(RichText::new(VM_FIELDS[k]).monospace());
                            ui.label(RichText::new(w::fmt_count(vals[k] as f64)).monospace());
                            let r = m.vm_rates[k];
                            ui.label(RichText::new(w::fmt_count(r)).monospace().color(if r > 0.0 { color::YELLOW } else { color::DIM }));
                            ui.end_row();
                        }
                    });
                });
            });
            panel(&mut c[2], "/proc/buddyinfo (free blocks per order)", |ui| {
                if m.buddy.is_empty() {
                    ui.label(RichText::new("No data").color(color::DIM));
                    return;
                }
                egui::ScrollArea::horizontal().id_salt("buddy").show(ui, |ui| {
                    let orders = m.buddy.iter().map(|b| b.data.split_whitespace().count()).max().unwrap_or(0);
                    egui::Grid::new("buddy").num_columns(orders + 2).striped(true).spacing([10.0, 2.0]).show(ui, |ui| {
                        ui.label(RichText::new("Node").strong().color(color::DIM));
                        ui.label(RichText::new("Zone").strong().color(color::DIM));
                        for o in 0..orders {
                            ui.label(RichText::new(o.to_string()).strong().color(color::DIM));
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
