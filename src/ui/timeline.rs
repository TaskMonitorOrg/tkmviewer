// SPDX-License-Identifier: GPL-3.0-or-later

//! Saved-session playback: all samples of the session sorted by SystemTime,
//! a timeline strip of CPU total over the whole session, and a cursor.
//!
//! Charts show `[cursor, cursor + interval]`, always one interval wide. Tables
//! and meters show, per source, the last sample in that interval (`now`,
//! rebuilt on the UI thread from the few samples just before the interval
//! end). The chart series (`hist`) are rebuilt on a worker thread, because
//! a long interval can mean many thousands of samples.

use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use egui::{RichText, Ui};
use egui_plot::{GridMark, HoverPosition, Line, Plot, PlotPoints, Span, VLine};

use super::widgets::{self as w, PlotWindow, color};
use super::{SessionView, WINDOWS};
use crate::model::{Logs, Model};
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
    /// Every log entry of the session, in sample order, and the context
    /// names of the whole session.
    pub logs: Logs,
    /// CPU total (%) against SystemTime seconds, the whole session.
    timeline: Vec<[f64; 2]>,
    /// SystemTime seconds of the first sample.
    pub start: u64,
    /// SystemTime seconds of the last sample.
    pub end: u64,
    /// SystemTime seconds of the selected point.
    pub cursor: u64,
    /// State at the end of the chart interval, for tables and meters.
    pub now: Model,
    /// Cursor and interval `now` was built for.
    now_key: Key,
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
        let mut logs = Logs::with_cap(usize::MAX);
        for s in &samples {
            logs.ingest(s);
        }
        let samples: Arc<Vec<Arc<Sample>>> = Arc::new(samples.into_iter().map(Arc::new).collect());
        let now = snapshot_in(&samples, start, interval_end(start, end, interval));
        let hist = history(&samples, start, interval);
        Self {
            row,
            view,
            samples,
            logs,
            timeline,
            start,
            end,
            cursor: start,
            now,
            now_key: (start, interval),
            hist,
            hist_key: Some((start, interval)),
            pending: None,
        }
    }

    /// Number of samples in the session.
    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    /// Every sample of the session, sorted by SystemTime.
    pub fn samples(&self) -> &[Arc<Sample>] {
        &self.samples
    }

    /// Chart window from the cursor.
    ///
    /// The cursor is a SystemTime, so for the other clocks it maps through
    /// the sample at (or just before) the cursor. The window is exactly
    /// `interval` wide, also past the session end; "All" runs to the end and
    /// is at least 10 s wide.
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
        // Every chart is exactly one interval wide, also near the session
        // end (the rest stays empty); "All" runs to the end.
        let to = if interval == 0 {
            self.samples.last().map(|s| s.times.get(src) as f64).unwrap_or(from).max(from + 10.0)
        } else {
            from + interval as f64
        };
        PlotWindow { src, from, to, mark: None }
    }

    /// Keeps `now` and `hist` in step with the cursor and interval.
    ///
    /// `now` is rebuilt right away (it only needs the samples just before
    /// the interval end); `hist` is rebuilt on a worker thread and swapped in when
    /// ready, while the previous one stays on screen. Call every frame.
    ///
    /// # Arguments
    /// * `interval` - Chart interval in seconds (0 = to the end).
    /// * `ctx` - For repaint requests while a build is pending.
    pub fn update(&mut self, interval: u64, ctx: &egui::Context) {
        if self.now_key != (self.cursor, interval) {
            self.now = snapshot_in(&self.samples, self.cursor, interval_end(self.cursor, self.end, interval));
            self.now_key = (self.cursor, interval);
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
    pub(super) fn set_cursor(&mut self, t: u64) {
        self.cursor = t.clamp(self.start, self.end);
    }
}

/// Index of the first sample after `t`.
fn upper(samples: &[Arc<Sample>], t: u64) -> usize {
    samples.partition_point(|s| s.times.system <= t)
}

/// SystemTime seconds where the chart interval starting at `cursor` ends
/// (`end`, the session end, for "All").
fn interval_end(cursor: u64, end: u64, interval: u64) -> u64 {
    if interval == 0 { end } else { cursor.saturating_add(interval) }
}

/// The samples needed to know every source's value at `t`: per source the
/// last two (two so rates such as disk ops/s can be computed), and every
/// process accounting record, within `LOOKBACK_SECS`. Oldest first.
///
/// # Arguments
/// * `samples` - The session, sorted by SystemTime.
/// * `t` - SystemTime seconds; samples after it are ignored.
/// * `since` - `Some(s)`: a source whose newest sample is older than `s` is
///   left out, and so are accounting records older than `s`. `None`: no
///   lower bound besides the lookback.
fn tail_at(samples: &[Arc<Sample>], t: u64, since: Option<u64>) -> Vec<Arc<Sample>> {
    let mut per_kind: HashMap<Discriminant<Payload>, usize> = HashMap::new();
    let mut out = Vec::new();
    let since = since.unwrap_or(0);
    for s in samples[..upper(samples, t)].iter().rev() {
        if s.times.system + LOOKBACK_SECS < t {
            break;
        }
        let acct = matches!(s.payload, Payload::ProcAcct(_));
        let n = per_kind.entry(discriminant(&s.payload)).or_default();
        // Newest sample of this source is before the interval: none in it.
        if *n == 0 && s.times.system < since {
            *n = usize::MAX;
        }
        if acct && s.times.system < since {
            continue;
        }
        if *n < 2 || (acct && *n != usize::MAX) {
            *n += 1;
            out.push(s.clone());
        }
    }
    out.reverse();
    out
}

/// The state at a time picked on a chart: per source, the last sample at or
/// before `x` on clock `src` (with the one before it, for rates), within
/// `LOOKBACK_SECS`. A source with no sample by then stays empty.
///
/// # Arguments
/// * `samples` - Oldest first: a saved session, or the live buffer.
/// * `src` - Clock of `x`.
/// * `x` - Seconds on `src`, as clicked on a chart.
pub fn snapshot_on(samples: &[Arc<Sample>], src: TimeSource, x: f64) -> Model {
    let mut per_kind: HashMap<Discriminant<Payload>, usize> = HashMap::new();
    let mut out = Vec::new();
    for s in samples.iter().rev() {
        let t = s.times.get(src) as f64;
        if t > x {
            continue;
        }
        if t + (LOOKBACK_SECS as f64) < x {
            break;
        }
        let n = per_kind.entry(discriminant(&s.payload)).or_default();
        if *n < 2 || matches!(s.payload, Payload::ProcAcct(_)) {
            *n += 1;
            out.push(s.clone());
        }
    }
    let mut m = Model::with_caps(SAVED_CAP, SAVED_CAP);
    for s in out.iter().rev() {
        m.ingest(s);
    }
    m
}

/// The state for tables and meters: per source, the last sample in
/// `[from, to]` (with the one before it, for rates). Sources without a
/// sample in the interval stay empty, as in live mode before they arrive.
fn snapshot_in(samples: &[Arc<Sample>], from: u64, to: u64) -> Model {
    let mut m = Model::with_caps(SAVED_CAP, SAVED_CAP);
    for s in tail_at(samples, to, Some(from)) {
        m.ingest(&s);
    }
    m
}

/// Series from `t` to `t + interval` (0 = to the end), with the state just
/// before `t` as a prefix so rates start at the left edge.
fn history(samples: &[Arc<Sample>], t: u64, interval: u64) -> Model {
    let mut m = Model::with_caps(SAVED_CAP, SAVED_CAP);
    for s in tail_at(samples, t, None) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::monitor;
    use crate::sample::Times;

    /// A sample at SystemTime `t` seconds.
    fn at(t: u64, payload: Payload) -> Arc<Sample> {
        Arc::new(Sample { times: Times { system: t, monotonic: t, receive: t }, payload })
    }

    /// CPU every second for 100 s; meminfo once, at 10 s.
    fn session() -> Vec<Arc<Sample>> {
        let mut v: Vec<_> = (0..=100)
            .map(|t| {
                let cpu = monitor::CpuStat { name: "cpu".into(), all: t as u32, usr: 0, sys: 0, iow: 0 };
                at(t, Payload::SysProcStat(monitor::SysProcStat { cpu: Some(cpu), core: Vec::new() }))
            })
            .collect();
        v.insert(11, at(10, Payload::SysProcMemInfo(monitor::SysProcMemInfo::default())));
        v
    }

    #[test]
    fn snapshot_shows_last_sample_in_interval() {
        let s = session();
        let m = snapshot_in(&s, 50, 60);
        assert_eq!(m.cpu.as_ref().and_then(|c| c.cpu.as_ref()).map(|c| c.all), Some(60));
        // meminfo has no sample in [50, 60]: left empty.
        assert!(m.mem.is_none());
        let m = snapshot_in(&s, 0, 20);
        assert_eq!(m.cpu.as_ref().and_then(|c| c.cpu.as_ref()).map(|c| c.all), Some(20));
        assert!(m.mem.is_some());
    }

    #[test]
    fn snapshot_on_takes_last_sample_at_or_before_the_click() {
        let s = session();
        let m = snapshot_on(&s, TimeSource::Monotonic, 42.5);
        assert_eq!(m.cpu.as_ref().and_then(|c| c.cpu.as_ref()).map(|c| c.all), Some(42));
        assert!(m.mem.is_some(), "meminfo from 10 s is the last one before 42.5 s");
        let m = snapshot_on(&s, TimeSource::Monotonic, 5.0);
        assert!(m.mem.is_none(), "no meminfo yet at 5 s");
    }

    /// PIDs of the process list in `m`, sorted.
    fn pids(m: &Model) -> Vec<u32> {
        let mut v: Vec<u32> = m.procs.iter().map(|p| p.pid).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn process_list_follows_proc_info_through_the_database() {
        use crate::store;
        // Every 2 s a new list: PIDs come and go, names repeat.
        let lists: [&[u32]; 4] = [&[1, 2, 3], &[1, 3, 7], &[1, 7, 8, 9], &[1, 9]];
        let path = std::env::temp_dir().join(format!("tkmviewer-test-{}-churn.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = store::DbTarget::Sqlite(path.clone());
        {
            let rec = store::Recorder::open(&db).unwrap();
            rec.begin_session(monitor::SessionInfo { hash: "churn".into(), ..Default::default() }, Default::default(), 0);
            for (i, list) in lists.iter().enumerate() {
                let t = 100 + 2 * i as u64;
                let entry = list.iter().map(|&pid| monitor::ProcInfoEntry { pid, comm: "sh".into(), ..Default::default() }).collect();
                rec.sample(at(t, Payload::ProcInfo(monitor::ProcInfo { entry })));
                rec.sample(at(t, Payload::SysProcStat(monitor::SysProcStat::default())));
            }
            rec.end_session(200);
        }
        let row = store::list_sessions(&db).unwrap().remove(0);
        let mut got = vec![];
        store::load_session(&db, row.id, |s| got.push(s), |_| {}).unwrap();
        let _ = std::fs::remove_file(&path);
        let samples: Vec<Arc<Sample>> = {
            let mut v = got;
            v.sort_by_key(|s| (s.times.system, s.times.monotonic));
            v.into_iter().map(Arc::new).collect()
        };
        for (i, list) in lists.iter().enumerate() {
            let t = 100 + 2 * i as u64;
            // Saved session, interval ending at t; and a click at t + 1.
            assert_eq!(pids(&snapshot_in(&samples, t.saturating_sub(1), t)), list.to_vec(), "saved at {t}");
            assert_eq!(pids(&snapshot_on(&samples, TimeSource::System, t as f64 + 1.0)), list.to_vec(), "pick at {t}");
        }
    }

    #[test]
    fn interval_end_runs_to_session_end_for_all() {
        assert_eq!(interval_end(40, 100, 10), 50);
        assert_eq!(interval_end(40, 100, 0), 100);
    }
}
