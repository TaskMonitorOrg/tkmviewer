// SPDX-License-Identifier: GPL-3.0-or-later

//! Logs tab: the log entries TaskMonitor forwards from the device's system
//! logger (LibTaskMonitor v1.2.0 `LogPackage`s, `cpid` since v1.3.0,
//! microsecond times since v1.4.1).
//!
//! - Filters: lowest severity shown, and text in the message, plain or as a
//!   regular expression.
//! - The Time column is on the charts' clock, suffixed with the entry's
//!   microseconds on that clock (`system_time_usec` or
//!   `monotonic_time_usec`, LibTaskMonitor v1.4.1): `HH:MM:SS.uuuuuu` or
//!   `S.uuuuuu`. Receive time has no microseconds and shows whole seconds.
//! - PID is the process id in the root pid namespace, CPID (LibTaskMonitor
//!   v1.3.0) the same process as the logger saw it in its own namespace.
//! - The Context column shows the context *name*: the entry's `cid` looked up
//!   among the `ctx_id`/`ctx_name` pairs of the ProcInfo and ContextInfo
//!   samples ([`Logs::context_name`]).
//! - Errors and fatal entries are drawn on dark red, warnings on dark yellow.
//! - Selecting a row picks its time: every chart, table and meter shows the
//!   data of that moment ([`show`] returns the times, the app picks them).
//!   A time picked on a chart in another tab scrolls the table to the
//!   entries at that time.
//!
//! # See also
//! - Regular expression syntax: <https://docs.rs/regex/latest/regex/#syntax>

use egui::{Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};
use regex::{Regex, RegexBuilder};

use super::widgets::{self as w, TABLE_CELL_MARGIN, View, color};
use crate::model::{LogRow, Logs, log_priority};
use crate::proto::logger::log_entry::Priority;
use crate::sample::{TimeSource, Times};

/// Background of error and fatal rows.
pub const ERROR_BG: Color32 = Color32::from_rgb(0x8b, 0x00, 0x00);
/// Background of warning rows.
pub const WARN_BG: Color32 = Color32::from_rgb(0x7a, 0x62, 0x00);
/// Text on [`ERROR_BG`] and [`WARN_BG`].
const HIGHLIGHT_TEXT: Color32 = Color32::from_gray(0xf4);

/// Every priority, most severe first, as offered by the level filter.
const LEVELS: [Priority; 7] =
    [Priority::Fatal, Priority::Error, Priority::Warn, Priority::Notice, Priority::Info, Priority::Debug, Priority::Verbose];

/// Short upper-case name of a priority, as the Level column shows it.
pub fn level_name(p: Priority) -> &'static str {
    match p {
        Priority::Fatal => "FATAL",
        Priority::Error => "ERROR",
        Priority::Warn => "WARN",
        Priority::Notice => "NOTICE",
        Priority::Info => "INFO",
        Priority::Debug => "DEBUG",
        Priority::Verbose => "VERBOSE",
    }
}

/// Row background for a priority: dark red for errors (and fatal), dark
/// yellow for warnings, none otherwise.
pub fn highlight(p: Priority) -> Option<Color32> {
    match p {
        Priority::Fatal | Priority::Error => Some(ERROR_BG),
        Priority::Warn => Some(WARN_BG),
        _ => None,
    }
}

/// The message filter.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextFilter {
    /// Text to look for; empty matches everything.
    pub text: String,
    /// `text` is a regular expression.
    pub regex: bool,
    /// Upper and lower case differ.
    pub case: bool,
}

/// A [`TextFilter`] ready to match.
pub enum Matcher {
    /// Matches every message.
    All,
    /// Plain text: the needle, lower-cased unless the case matters.
    Text {
        /// Text to find, lower-cased unless `case`.
        needle: String,
        /// Upper and lower case differ.
        case: bool,
    },
    /// A compiled regular expression.
    Regex(Regex),
}

impl Matcher {
    /// Builds the matcher of a filter.
    ///
    /// # Errors
    /// The regular expression does not compile; the message says why.
    pub fn new(f: &TextFilter) -> Result<Self, String> {
        if f.text.is_empty() {
            return Ok(Matcher::All);
        }
        if f.regex {
            return RegexBuilder::new(&f.text)
                .case_insensitive(!f.case)
                .size_limit(1 << 22)
                .build()
                .map(Matcher::Regex)
                .map_err(|e| e.to_string());
        }
        let needle = if f.case { f.text.clone() } else { f.text.to_lowercase() };
        Ok(Matcher::Text { needle, case: f.case })
    }

    /// True when the message passes the filter.
    pub fn is_match(&self, msg: &str) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Text { needle, case: true } => msg.contains(needle.as_str()),
            Matcher::Text { needle, case: false } => msg.to_lowercase().contains(needle.as_str()),
            Matcher::Regex(r) => r.is_match(msg),
        }
    }
}

/// What the filtered row list was built from; a change rebuilds it.
#[derive(Clone, PartialEq, Eq, Default)]
struct FilterKey {
    /// Which [`Logs`] (its address: live model or saved session).
    logs: usize,
    /// Entries received so far.
    total: u64,
    /// Sequence number of the oldest row kept.
    first: u64,
    /// Rows kept.
    len: usize,
    /// Lowest severity shown.
    level: i32,
    /// Message filter.
    text: TextFilter,
}

/// State of the Logs tab.
pub struct State {
    /// Lowest severity shown (entries at this level and more severe).
    pub level: Priority,
    /// Message filter.
    pub text: TextFilter,
    /// Keep the newest entry in view while nothing is picked.
    pub follow: bool,
    /// Selected row, by [`LogRow::seq`].
    pub selected: Option<u64>,
    /// The picked chart time the table last scrolled to.
    scrolled_to: Option<f64>,
    /// Indexes into [`Logs::rows`] of the rows that pass the filters.
    shown: Vec<usize>,
    /// What `shown` was built from.
    key: Option<FilterKey>,
    /// Why the regular expression does not compile.
    error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            level: Priority::Verbose,
            text: TextFilter::default(),
            follow: true,
            selected: None,
            scrolled_to: None,
            shown: Vec::new(),
            key: None,
            error: None,
        }
    }
}

/// Indexes of the rows that pass the filters, oldest first.
///
/// # Arguments
/// * `rows` - The log rows.
/// * `level` - Lowest severity shown.
/// * `m` - Message filter.
pub fn filter_rows<'a>(rows: impl IntoIterator<Item = &'a LogRow>, level: Priority, m: &Matcher) -> Vec<usize> {
    rows.into_iter()
        .enumerate()
        .filter(|(_, r)| log_priority(r.entry.prio) as i32 <= level as i32 && m.is_match(&r.entry.message))
        .map(|(i, _)| i)
        .collect()
}

/// Position in `shown` of the first row in the second of time `x` on
/// `src`, or after it (the last row when every row is earlier). Entries are
/// timed in whole seconds, a chart click is not.
///
/// # Arguments
/// * `rows` - The log rows.
/// * `shown` - Indexes into `rows`, oldest first.
/// * `src`, `x` - The picked time and its clock.
pub fn row_at(rows: &std::collections::VecDeque<LogRow>, shown: &[usize], src: TimeSource, x: f64) -> Option<usize> {
    if shown.is_empty() {
        return None;
    }
    // Rows arrive in time order, but a late package may be out of step:
    // take the first row at or after x rather than bisecting.
    let x = x.floor();
    Some(shown.iter().position(|&i| rows[i].times.get(src) as f64 >= x).unwrap_or(shown.len() - 1))
}

/// Draws the Logs tab.
///
/// # Arguments
/// * `ui` - The central panel.
/// * `v` - Models and chart window; `v.win.mark` is the picked time.
/// * `logs` - The session's log entries.
/// * `st` - Tab state.
///
/// # Returns
/// The times of a row the user just selected, for the app to pick.
pub fn show(ui: &mut Ui, v: &View, logs: &Logs, st: &mut State) -> Option<Times> {
    let win = v.win;
    toolbar(ui, logs, st);
    ui.add_space(4.0);
    refilter(logs, st);
    if logs.rows.is_empty() {
        ui.add_space(12.0);
        ui.label(RichText::new("No log entries yet. TaskMonitor 1.8.0 and later forward the entries applications send to its logger.").color(color::dim()));
        return None;
    }

    // A time picked on a chart: bring the entries of that moment into view.
    let mut scroll = None;
    match win.mark {
        Some(x) if st.scrolled_to != Some(x) => {
            st.scrolled_to = Some(x);
            if let Some(pos) = row_at(&logs.rows, &st.shown, win.src, x) {
                st.selected = Some(logs.rows[st.shown[pos]].seq);
                scroll = Some(pos);
            }
        }
        None => st.scrolled_to = None,
        _ => {}
    }
    let picked = table(ui, logs, st, win.src, scroll, st.follow && win.mark.is_none());
    if let Some(t) = picked {
        // The pick comes from this table: it must not scroll it.
        st.scrolled_to = Some(t.get(win.src) as f64);
    }
    picked
}

/// Filter bar: level, message text, regex and case switches, follow, and
/// the row counts.
fn toolbar(ui: &mut Ui, logs: &Logs, st: &mut State) {
    ui.horizontal(|ui| {
        ui.label("Level");
        egui::ComboBox::from_id_salt("log_level")
            .selected_text(if st.level == Priority::Verbose { "All".to_string() } else { format!("{} and worse", level_name(st.level)) })
            .show_ui(ui, |ui| {
                for p in LEVELS {
                    let text = if p == Priority::Verbose { "All".to_string() } else if p == Priority::Fatal { "FATAL".to_string() } else { format!("{} and worse", level_name(p)) };
                    ui.selectable_value(&mut st.level, p, text);
                }
            });
        ui.add_space(8.0);
        ui.label("Message");
        let hint = if st.text.regex { "regular expression" } else { "text" };
        let edit = egui::TextEdit::singleline(&mut st.text.text).hint_text(hint).desired_width(260.0);
        let edit = if st.error.is_some() { edit.text_color(color::red()) } else { edit };
        let resp = ui.add(edit);
        if let Some(e) = &st.error {
            resp.on_hover_text(e);
        }
        if !st.text.text.is_empty() && ui.small_button("×").clicked() {
            st.text.text.clear();
        }
        ui.checkbox(&mut st.text.regex, "Regex").on_hover_text("Match the message with a regular expression");
        ui.checkbox(&mut st.text.case, "Match case");
        ui.checkbox(&mut st.follow, "Follow").on_hover_text("Keep the newest entry in view while no time is picked");
        let kept = logs.rows.len();
        let mut count = format!("{} of {kept} entries", st.shown.len());
        if logs.total > kept as u64 {
            count += &format!(" (newest {kept} of {} received)", logs.total);
        }
        ui.label(RichText::new(count).color(color::dim()));
        if st.error.is_some() {
            ui.label(RichText::new("invalid regex").color(color::red()));
        }
    });
}

/// Rebuilds the filtered row list when the rows or the filters changed.
fn refilter(logs: &Logs, st: &mut State) {
    let key = FilterKey {
        logs: logs as *const Logs as usize,
        total: logs.total,
        first: logs.rows.front().map(|r| r.seq).unwrap_or(0),
        len: logs.rows.len(),
        level: st.level as i32,
        text: st.text.clone(),
    };
    if st.key.as_ref() == Some(&key) {
        return;
    }
    match Matcher::new(&st.text) {
        Ok(m) => {
            st.shown = filter_rows(&logs.rows, st.level, &m);
            st.error = None;
        }
        // Keep the last good result while the expression is being typed.
        Err(e) => st.error = Some(e),
    }
    if st.error.is_some() && st.key.as_ref().is_none_or(|k| k.logs != key.logs || k.first != key.first) {
        st.shown.clear();
    }
    st.key = Some(key);
}

/// Time of a log row on clock `src`, followed by the entry's microseconds
/// on that clock (`.uuuuuu`, LibTaskMonitor v1.4.1); receive time, which has
/// none, stays in whole seconds.
fn row_time(r: &LogRow, src: TimeSource) -> String {
    let secs = w::fmt_axis_time(src, r.times.get(src) as f64);
    match src {
        TimeSource::System => format!("{secs}.{:06}", r.entry.system_time_usec),
        TimeSource::Monotonic => format!("{secs}.{:06}", r.entry.monotonic_time_usec),
        TimeSource::Receive => secs,
    }
}

/// The log table.
///
/// # Arguments
/// * `src` - Clock of the Time column (the charts' clock).
/// * `scroll` - Row (position in `st.shown`) to bring into view.
/// * `stick` - Keep the newest row in view.
///
/// # Returns
/// The times of the row clicked this frame.
fn table(ui: &mut Ui, logs: &Logs, st: &mut State, src: TimeSource, scroll: Option<usize>, stick: bool) -> Option<Times> {
    let mut picked = None;
    let mut tb = TableBuilder::new(ui)
        .id_salt("logs_table")
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .cell_margin(TABLE_CELL_MARGIN)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .auto_shrink([false, false])
        .stick_to_bottom(stick)
        .column(Column::initial(124.0).at_least(60.0))
        .column(Column::initial(64.0).at_least(50.0))
        .column(Column::initial(130.0).at_least(60.0).clip(true))
        .column(Column::initial(64.0).at_least(40.0))
        .column(Column::initial(64.0).at_least(40.0))
        .column(Column::initial(140.0).at_least(60.0).clip(true))
        .column(Column::remainder().at_least(160.0).clip(true));
    if let Some(r) = scroll {
        tb = tb.scroll_to_row(r, Some(egui::Align::Center));
    }
    tb.header(22.0, |mut h| {
        for (label, tip) in [
            ("Time", ""),
            ("Level", ""),
            ("App", ""),
            ("PID", "Process id in the root pid namespace"),
            ("CPID", "Process id as the logging process sees it, in its own pid namespace (a container's numbering)"),
            ("Context", ""),
            ("Message", ""),
        ] {
            h.col(|ui| {
                let l = ui.label(RichText::new(label).strong().color(color::dim()));
                if !tip.is_empty() {
                    l.on_hover_text(tip);
                }
            });
        }
    })
    .body(|body| {
        body.rows(20.0, st.shown.len(), |mut row| {
            let r = &logs.rows[st.shown[row.index()]];
            let prio = log_priority(r.entry.prio);
            let selected = st.selected == Some(r.seq);
            row.set_selected(selected);
            // Highlighted rows keep their color unless selected.
            let bg = highlight(prio).filter(|_| !selected);
            let fg = |text: RichText, dim: bool| match bg {
                Some(_) => text.color(HIGHLIGHT_TEXT),
                None if dim => text.color(color::dim()),
                None => text,
            };
            let cell_bg = |ui: &mut Ui| {
                if let Some(c) = bg {
                    let m = TABLE_CELL_MARGIN;
                    let rect = ui.max_rect().expand2(egui::vec2(m.left as f32, m.top as f32));
                    ui.painter().rect_filled(rect, 0.0, c);
                }
            };
            row.col(|ui| {
                cell_bg(ui);
                ui.label(fg(RichText::new(row_time(r, src)).monospace(), true));
            });
            row.col(|ui| {
                cell_bg(ui);
                let text = RichText::new(level_name(prio)).monospace();
                ui.label(if bg.is_some() { fg(text.strong(), false) } else { text });
            });
            row.col(|ui| {
                cell_bg(ui);
                ui.label(fg(RichText::new(&r.entry.app_name).monospace(), false));
            });
            row.col(|ui| {
                cell_bg(ui);
                ui.label(fg(RichText::new(r.entry.pid.to_string()).monospace(), true));
            });
            row.col(|ui| {
                cell_bg(ui);
                ui.label(fg(RichText::new(r.entry.cpid.to_string()).monospace(), true));
            });
            row.col(|ui| {
                cell_bg(ui);
                match logs.context_name(r.entry.cid, r.entry.pid) {
                    Some(name) => ui.label(fg(RichText::new(name).monospace(), false)),
                    None => ui
                        .label(fg(RichText::new(format!("{:x}", r.entry.cid)).monospace(), true))
                        .on_hover_text("Context id; no process list has named it yet"),
                };
            });
            row.col(|ui| {
                cell_bg(ui);
                let one_line = r.entry.message.replace('\n', " ⏎ ");
                ui.add(egui::Label::new(fg(RichText::new(one_line).monospace(), false)).truncate())
                    .on_hover_text(&r.entry.message);
            });
            if row.response().clicked() {
                if selected {
                    st.selected = None;
                } else {
                    st.selected = Some(r.seq);
                    picked = Some(r.times);
                }
            }
        });
    });
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::logger::LogEntry;

    fn row(seq: u64, sys: u64, prio: Priority, msg: &str) -> LogRow {
        LogRow {
            seq,
            times: Times { system: sys, monotonic: sys - 1000, receive: sys + 1 },
            entry: LogEntry { prio: prio as i32, message: msg.into(), ..Default::default() },
        }
    }

    fn rows() -> std::collections::VecDeque<LogRow> {
        [
            row(0, 2000, Priority::Info, "service started"),
            row(1, 2001, Priority::Warn, "Disk almost full"),
            row(2, 2002, Priority::Error, "write failed: errno=28"),
            row(3, 2004, Priority::Debug, "retry 3"),
            row(4, 2005, Priority::Fatal, "giving up"),
        ]
        .into()
    }

    fn matcher(text: &str, regex: bool, case: bool) -> Matcher {
        Matcher::new(&TextFilter { text: text.into(), regex, case }).unwrap()
    }

    #[test]
    fn level_keeps_that_severity_and_worse() {
        let r = rows();
        assert_eq!(filter_rows(&r, Priority::Verbose, &Matcher::All), [0, 1, 2, 3, 4]);
        assert_eq!(filter_rows(&r, Priority::Warn, &Matcher::All), [1, 2, 4]);
        assert_eq!(filter_rows(&r, Priority::Fatal, &Matcher::All), [4]);
    }

    #[test]
    fn text_and_regex_filters() {
        let r = rows();
        assert_eq!(filter_rows(&r, Priority::Verbose, &matcher("disk", false, false)), [1]);
        assert!(filter_rows(&r, Priority::Verbose, &matcher("disk", false, true)).is_empty(), "case matters");
        assert_eq!(filter_rows(&r, Priority::Verbose, &matcher(r"errno=\d+|^retry", true, false)), [2, 3]);
        assert_eq!(filter_rows(&r, Priority::Error, &matcher("^(write|giving)", true, false)), [2, 4]);
        assert!(Matcher::new(&TextFilter { text: "(unclosed".into(), regex: true, case: false }).is_err());
    }

    #[test]
    fn time_has_the_microseconds_of_its_clock() {
        let mut r = row(0, 2000, Priority::Info, "x");
        r.entry.system_time_usec = 4_512;
        r.entry.monotonic_time_usec = 999_999;
        assert!(row_time(&r, TimeSource::System).ends_with(":20.004512"), "{}", row_time(&r, TimeSource::System));
        assert_eq!(row_time(&r, TimeSource::Monotonic), "1000.999999");
        assert!(!row_time(&r, TimeSource::Receive).contains('.'));
    }

    #[test]
    fn picked_time_finds_the_row() {
        let r = rows();
        let all: Vec<usize> = (0..r.len()).collect();
        assert_eq!(row_at(&r, &all, TimeSource::System, 2002.0), Some(2));
        assert_eq!(row_at(&r, &all, TimeSource::System, 2002.7), Some(2), "the clicked second");
        assert_eq!(row_at(&r, &all, TimeSource::System, 2003.0), Some(3), "first row after the gap");
        assert_eq!(row_at(&r, &all, TimeSource::Monotonic, 1001.0), Some(1));
        assert_eq!(row_at(&r, &all, TimeSource::Receive, 9999.0), Some(4), "after the end: the last row");
        assert_eq!(row_at(&r, &[1, 4], TimeSource::System, 2002.0), Some(1), "positions among the shown rows");
        assert_eq!(row_at(&r, &[], TimeSource::System, 0.0), None);
    }

    #[test]
    fn errors_are_dark_red_and_warnings_dark_yellow() {
        assert_eq!(highlight(Priority::Error), Some(ERROR_BG));
        assert_eq!(highlight(Priority::Fatal), Some(ERROR_BG));
        assert_eq!(highlight(Priority::Warn), Some(WARN_BG));
        assert_eq!(highlight(Priority::Info), None);
        // Dark: red/yellow hues, well below mid brightness.
        let [r, g, b, _] = ERROR_BG.to_array();
        assert!(r > 100 && g < 30 && b < 30);
        let [r, g, b, _] = WARN_BG.to_array();
        assert!(r > 90 && g > 70 && b < 30 && r < 160);
    }
}
