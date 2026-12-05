// SPDX-License-Identifier: GPL-3.0-or-later

//! Saved-session playback: all samples of the session sorted by SystemTime,
//! a timeline strip of CPU total over the whole session, and a cursor.
//!
//! Tables show the state at the cursor (`now`, rebuilt on the UI thread from
//! the few samples just before it). Charts show `[cursor, cursor + interval]`
//! (`hist`, rebuilt on a worker thread because a long interval can mean many
//! thousands of samples).

use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use egui::{RichText, Ui};
use egui_plot::{GridMark, HoverPosition, Line, Plot, PlotPoints, Span, VLine};

use super::widgets::{self as w, PlotWindow, color};
use super::{SessionView, WINDOWS};
use crate::model::Model;
use crate::sample::{Payload, Sample, TimeSource};
use crate::store::SessionRow;

/// How far before the cursor to look for the latest value of each source.
/// Slow lanes on real devices are tens of seconds apart.
const LOOKBACK_SECS: u64 = 300;
/// Saved models only hold the shown window, so they keep every point in it.
const SAVED_CAP: usize = 1 << 24;

/// Identifies a built `hist` model: `(cursor, interval)`.
type Key = (u64, u64);

/// A saved session opened for playback.
pub struct Saved {
    /// The session as listed in the database.
    pub row: SessionRow,
    /// Metadata for the session strip.
    pub view: SessionView,
    /// Every sample, sorted by SystemTime (then MonotonicTime).
    samples: Arc<Vec<Arc<Sample>>>,
    /// CPU total (%) against SystemTime seconds, the whole session.
    timeline: Vec<[f64; 2]>,
    /// SystemTime seconds of the first sample.
    pub start: u64,
    /// SystemTime seconds of the last sample.
    pub end: u64,
    /// SystemTime seconds of the selected point.
    pub cursor: u64,
    /// State at the cursor, for tables and meters.
    pub now: Model,
    /// Cursor `now` was built for.
    now_at: u64,
    /// Series for the charts.
    pub hist: Model,
    /// Cursor and interval `hist` was built for.
    hist_key: Option<Key>,
    /// A `hist` being built on a worker thread.
    pending: Option<(Key, Receiver<Model>)>,
}

impl Saved {
    /// Sorts the samples and builds the models for the start of the session.
    /// Runs on the loader thread.
    ///
    /// # Arguments
    /// * `row` - The session row.
    /// * `view` - Metadata for the session strip.
    /// * `samples` - Every sample of the session, from
    ///   [`crate::store::load_session`], in any order.
    /// * `interval` - Chart interval in seconds (0 = to the end).
    pub fn new(row: SessionRow, view: SessionView, mut samples: Vec<Sample>, interval: u64) -> Self {
        samples.sort_by_key(|s| (s.times.system, s.times.monotonic));
        let timeline = samples
            .iter()
            .filter_map(|s| match &s.payload {
                Payload::SysProcStat(st) => st.cpu.as_ref().map(|c| [s.times.system as f64, c.all as f64]),
                _ => None,
            })
            .collect();
        let start = samples.first().map(|s| s.times.system).unwrap_or(row.start);
        let end = samples.last().map(|s| s.times.system).unwrap_or(start).max(start);
        let samples: Arc<Vec<Arc<Sample>>> = Arc::new(samples.into_iter().map(Arc::new).collect());
        let now = snapshot_at(&samples, start);
        let hist = history(&samples, start, interval);
        Self {
            row,
            view,
            samples,
            timeline,
            start,
            end,
            cursor: start,
            now,
            now_at: start,
            hist,
            hist_key: Some((start, interval)),
            pending: None,
        }
    }

    /// Number of samples in the session.
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    /// Chart window from the cursor.
    ///
    /// The cursor is a SystemTime, so for the other clocks it maps through
    /// the sample at (or just before) the cursor. The window stops at the
    /// session end and is at least 10 s wide.
    ///
    /// # Arguments
    /// * `interval` - Window length in seconds (0 = to the end).
    /// * `src` - Clock of the chart axis.
    pub fn window(&self, interval: u64, src: TimeSource) -> PlotWindow {
        let at = |t: u64| {
            let i = upper(&self.samples, t).saturating_sub(1);
            self.samples.get(i).map(|s| s.times.get(src) as f64 + (t as f64 - s.times.system as f64))
        };
        let from = at(self.cursor).unwrap_or(self.cursor as f64);
        // An interval longer than the rest of the session stops at its end.
        let end = self.samples.last().map(|s| s.times.get(src) as f64).unwrap_or(from);
        let to = if interval == 0 { end } else { (from + interval as f64).min(end) };
        PlotWindow { src, from, to: to.max(from + 10.0) }
    }

    /// Keeps `now` and `hist` in step with the cursor and interval.
    ///
    /// `now` is rebuilt right away (it only needs the samples just before
    /// the cursor); `hist` is rebuilt on a worker thread and swapped in when
    /// ready, while the previous one stays on screen. Call every frame.
    ///
    /// # Arguments
    /// * `interval` - Chart interval in seconds (0 = to the end).
    /// * `ctx` - For repaint requests while a build is pending.
    pub fn update(&mut self, interval: u64, ctx: &egui::Context) {
        if self.now_at != self.cursor {
            self.now = snapshot_at(&self.samples, self.cursor);
            self.now_at = self.cursor;
        }
        if let Some((key, rx)) = &self.pending {
            match rx.try_recv() {
                Ok(m) => {
                    self.hist = m;
                    self.hist_key = Some(*key);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(30));
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
            }
        }
        let key = (self.cursor, interval);
        if self.hist_key != Some(key) {
            let (tx, rx) = mpsc::channel();
            let samples = self.samples.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(history(&samples, key.0, key.1));
                ctx.request_repaint();
            });
            self.pending = Some((key, rx));
        }
    }

    /// Whether a chart model is being built.
    pub fn is_building(&self) -> bool {
        self.pending.is_some()
    }

    /// Moves the cursor, clamped to the session.
    fn set_cursor(&mut self, t: u64) {
        self.cursor = t.clamp(self.start, self.end);
    }
}

/// Index of the first sample after `t`.
fn upper(samples: &[Arc<Sample>], t: u64) -> usize {
    samples.partition_point(|s| s.times.system <= t)
}

/// The samples needed to know every source's value at `t`: per source the
/// last two (two so rates such as disk ops/s can be computed), and every
/// process accounting record, within `LOOKBACK_SECS`. Oldest first.
fn tail_at(samples: &[Arc<Sample>], t: u64) -> Vec<Arc<Sample>> {
    let mut per_kind: HashMap<Discriminant<Payload>, usize> = HashMap::new();
    let mut out = Vec::new();
    for s in samples[..upper(samples, t)].iter().rev() {
        if s.times.system + LOOKBACK_SECS < t {
            break;
        }
        let n = per_kind.entry(discriminant(&s.payload)).or_default();
        if *n < 2 || matches!(s.payload, Payload::ProcAcct(_)) {
            *n += 1;
            out.push(s.clone());
        }
    }
    out.reverse();
    out
}

/// The state at `t` for tables and meters (built from [`tail_at`]).
fn snapshot_at(samples: &[Arc<Sample>], t: u64) -> Model {
    let mut m = Model::with_caps(SAVED_CAP, SAVED_CAP);
    for s in tail_at(samples, t) {
        m.ingest(&s);
    }
    m
}

/// Series from `t` to `t + interval` (0 = to the end), with the state just
/// before `t` as a prefix so rates start at the left edge.
fn history(samples: &[Arc<Sample>], t: u64, interval: u64) -> Model {
    let mut m = Model::with_caps(SAVED_CAP, SAVED_CAP);
    for s in tail_at(samples, t) {
        m.ingest(&s);
    }
    let from = upper(samples, t);
    let to = if interval == 0 { samples.len() } else { upper(samples, t.saturating_add(interval)) };
    for s in &samples[from..to.max(from)] {
        m.ingest(s);
    }
    m
}

/// SystemTime seconds as local `YYYY-mm-dd HH:MM:SS`.
fn fmt_time(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

/// The timeline strip: step buttons, the cursor time, and CPU total over the
/// whole session. Click or drag on the chart to move the cursor.
///
/// The buttons jump to the start or end and step back or forward by one
/// interval (one minute when the interval is "All"). The shaded span shows
/// what the charts cover.
///
/// # Arguments
/// * `ui` - Where to add the strip.
/// * `s` - The session; its cursor is updated.
/// * `interval` - Chart interval in seconds (0 = to the end).
pub fn strip(ui: &mut Ui, s: &mut Saved, interval: u64) {
    let step = if interval == 0 { 60 } else { interval };
    ui.horizontal(|ui| {
        ui.label(RichText::new("Timeline").strong().color(color::title()));
        if ui.small_button("|<").on_hover_text("Session start").clicked() {
            s.set_cursor(s.start);
        }
        if ui.small_button("<").on_hover_text(format!("Back {}", w::fmt_uptime(step))).clicked() {
            s.set_cursor(s.cursor.saturating_sub(step));
        }
        if ui.small_button(">").on_hover_text(format!("Forward {}", w::fmt_uptime(step))).clicked() {
            s.set_cursor(s.cursor + step);
        }
        if ui.small_button(">|").on_hover_text("Last interval of the session").clicked() {
            s.set_cursor(s.end.saturating_sub(step));
        }
        ui.label(RichText::new(fmt_time(s.cursor)).monospace().strong().color(color::accent_text()));
        let label = WINDOWS.iter().find(|w| w.0 == interval).map(|w| w.1).unwrap_or("?");
        let span = if interval == 0 {
            format!("charts: to session end ({})", w::fmt_uptime(s.end.saturating_sub(s.cursor)))
        } else {
            format!("charts: next {label}")
        };
        ui.label(RichText::new(span).color(color::dim()));
        ui.label(
            RichText::new(format!(
                "at +{} of {}",
                w::fmt_uptime(s.cursor - s.start),
                w::fmt_uptime(s.end - s.start)
            ))
            .color(color::dim()),
        );
        if s.is_building() {
            ui.spinner();
        }
    });

    let (start, end) = (s.start as f64, (s.end as f64).max(s.start as f64 + 1.0));
    let sel_to = if interval == 0 { end } else { (s.cursor + interval) as f64 };
    let resp = Plot::new("timeline")
        .height(64.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show_x(false)
        .show_y(false)
        .y_axis_min_width(36.0)
        .y_axis_formatter(|m: GridMark, _r| if m.value >= 99.0 { "100%".into() } else { String::new() })
        .x_axis_formatter(|m: GridMark, _r| w::fmt_axis_time(TimeSource::System, m.value))
        .label_formatter(|pos: &HoverPosition<'_>| {
            let p = match pos {
                HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => position,
            };
            Some(w::fmt_axis_time(TimeSource::System, p.x))
        })
        .show(ui, |pui| {
            pui.set_plot_bounds_x(start..=end);
            pui.set_plot_bounds_y(0.0..=100.0);
            pui.span(
                Span::new("interval", s.cursor as f64..=sel_to)
                    .fill(color::accent_text().gamma_multiply(0.18))
                    .border_width(0.0),
            );
            pui.line(
                Line::new("cpu total", PlotPoints::from(s.timeline.clone()))
                    .color(color::cyan())
                    .width(1.2)
                    .fill(0.0)
                    .fill_alpha(0.2),
            );
            pui.vline(VLine::new("cursor", s.cursor as f64).color(color::yellow()).width(2.0));
            pui.pointer_coordinate()
        });
    let r = &resp.response;
    if (r.clicked() || r.dragged())
        && let Some(p) = resp.inner
    {
        s.set_cursor(p.x.round().max(0.0) as u64);
    }
}
