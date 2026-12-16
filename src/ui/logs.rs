// SPDX-License-Identifier: GPL-3.0-or-later

//! Logs tab: the log entries TaskMonitor forwards from the device's system
//! logger (LibTaskMonitor v1.2.0 `LogPackage`s, `cpid` since v1.3.0,
//! microsecond times since v1.4.1).
//!
//! - Filters: lowest severity shown, and text in the message, the App name
//!   and the Context name, plain or (all three) as regular expressions. An
//!   entry is shown when it passes every filter.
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
//! - Colour tags ([`Tag`]): the row context menu puts one of five colours on
//!   the selected rows, or takes it off. Tags live in memory only, for the
//!   running app, and a tagged row is drawn in its colour.
//! - Selection: click selects a row, Ctrl/Cmd-click adds or removes one,
//!   Shift-click selects a range. Ctrl/Cmd+C or the context menu copies the
//!   selected rows to the clipboard as aligned text ([`format_rows`]).
//! - Clicking a row picks its time: every chart, table and meter shows the
//!   data of that moment ([`show`] returns the times, the app picks them).
//!   A time picked on a chart in another tab scrolls the table to the
//!   entries at that time.
//!
//! # See also
//! - Regular expression syntax: <https://docs.rs/regex/latest/regex/#syntax>

use std::collections::{BTreeSet, HashMap};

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

/// A colour tag on log rows, kept in memory only (never stored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tag {
    /// Green.
    Green,
    /// Blue.
    Blue,
    /// Purple.
    Purple,
    /// Magenta.
    Magenta,
    /// Cyan.
    Cyan,
}

impl Tag {
    /// Every tag, in menu order.
    pub const ALL: [Tag; 5] = [Tag::Green, Tag::Blue, Tag::Purple, Tag::Magenta, Tag::Cyan];

    /// Name shown in the menu.
    pub fn name(self) -> &'static str {
        match self {
            Tag::Green => "Green",
            Tag::Blue => "Blue",
            Tag::Purple => "Purple",
            Tag::Magenta => "Magenta",
            Tag::Cyan => "Cyan",
        }
    }

    /// Row background; dark enough for [`HIGHLIGHT_TEXT`] on it.
    pub fn color(self) -> Color32 {
        match self {
            Tag::Green => Color32::from_rgb(0x1e, 0x6e, 0x34),
            Tag::Blue => Color32::from_rgb(0x1f, 0x4a, 0xa0),
            Tag::Purple => Color32::from_rgb(0x5a, 0x2d, 0x8c),
            Tag::Magenta => Color32::from_rgb(0x96, 0x1c, 0x78),
            Tag::Cyan => Color32::from_rgb(0x0b, 0x6e, 0x7a),
        }
    }
}

/// The tagged rows of one log, by tag: for each colour the
/// [`LogRow::seq`]s that carry it. A row has at most one tag.
#[derive(Debug, Clone, Default)]
pub struct Tags {
    /// Rows of each tag.
    rows: HashMap<Tag, BTreeSet<u64>>,
}

impl Tags {
    /// The tag of a row, if any.
    pub fn get(&self, seq: u64) -> Option<Tag> {
        Tag::ALL.into_iter().find(|t| self.rows.get(t).is_some_and(|s| s.contains(&seq)))
    }

    /// Puts `tag` on the rows (replacing any other tag), or takes their tag
    /// off with `None`.
    pub fn set(&mut self, seqs: impl IntoIterator<Item = u64>, tag: Option<Tag>) {
        for seq in seqs {
            for s in self.rows.values_mut() {
                s.remove(&seq);
            }
            if let Some(t) = tag {
                self.rows.entry(t).or_default().insert(seq);
            }
        }
        self.rows.retain(|_, s| !s.is_empty());
    }

    /// The rows that carry `tag`, oldest first.
    #[cfg(test)]
    pub fn rows(&self, tag: Tag) -> impl Iterator<Item = u64> + '_ {
        self.rows.get(&tag).into_iter().flatten().copied()
    }
}

/// The text filters: message, App name and Context name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextFilter {
    /// Text to look for in the message; empty matches everything.
    pub text: String,
    /// Text to look for in the App name; empty matches everything.
    pub app: String,
    /// Text to look for in the Context name (or, for a context no process
    /// list has named, its id in hex); empty matches everything.
    pub context: String,
    /// The three texts are regular expressions.
    pub regex: bool,
    /// Upper and lower case differ.
    pub case: bool,
}

/// A field of [`TextFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The message.
    Message,
    /// The App name.
    App,
    /// The Context name.
    Context,
}

/// One text filter ready to match.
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
    /// Builds a matcher for `text`.
    ///
    /// # Arguments
    /// * `text` - Text or expression; empty matches everything.
    /// * `regex` - `text` is a regular expression.
    /// * `case` - Upper and lower case differ.
    ///
    /// # Errors
    /// The regular expression does not compile; the message says why.
    pub fn of(text: &str, regex: bool, case: bool) -> Result<Self, String> {
        if text.is_empty() {
            return Ok(Matcher::All);
        }
        if regex {
            return RegexBuilder::new(text)
                .case_insensitive(!case)
                .size_limit(1 << 22)
                .build()
                .map(Matcher::Regex)
                .map_err(|e| e.to_string());
        }
        let needle = if case { text.to_string() } else { text.to_lowercase() };
        Ok(Matcher::Text { needle, case })
    }

    /// True when it matches everything.
    pub fn is_all(&self) -> bool {
        matches!(self, Matcher::All)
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

/// The three text filters of a [`TextFilter`], ready to match.
pub struct Matchers {
    /// Message filter.
    pub message: Matcher,
    /// App name filter.
    pub app: Matcher,
    /// Context name filter.
    pub context: Matcher,
}

impl Matchers {
    /// Builds the matchers of a filter; the Regex and Match case switches
    /// apply to all three texts.
    ///
    /// # Errors
    /// The fields whose regular expression does not compile, each with why.
    pub fn new(f: &TextFilter) -> Result<Self, Vec<(Field, String)>> {
        let mut errors = Vec::new();
        let mut build = |field, text: &str| {
            Matcher::of(text, f.regex, f.case).unwrap_or_else(|e| {
                errors.push((field, e));
                Matcher::All
            })
        };
        let m = Self { message: build(Field::Message, &f.text), app: build(Field::App, &f.app), context: build(Field::Context, &f.context) };
        if errors.is_empty() { Ok(m) } else { Err(errors) }
    }
}

/// The Context column's text of a row: the context name, or the context id
/// in hex while no process list has named it.
///
/// # Returns
/// The text, and whether it is a name.
pub fn context_text<'a>(logs: &'a Logs, r: &LogRow) -> (std::borrow::Cow<'a, str>, bool) {
    match logs.context_name(r.entry.cid, r.entry.pid) {
        Some(n) => (n.into(), true),
        None => (format!("{:x}", r.entry.cid).into(), false),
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
    /// Text filters.
    text: TextFilter,
    /// Context names known (they name rows' contexts as process lists come).
    ctx_names: usize,
    /// Processes with a context name.
    pid_ctx: usize,
}

/// State of the Logs tab.
pub struct State {
    /// Lowest severity shown (entries at this level and more severe).
    pub level: Priority,
    /// Text filters.
    pub text: TextFilter,
    /// Keep the newest entry in view while nothing is picked.
    pub follow: bool,
    /// Selected rows, by [`LogRow::seq`].
    pub selected: BTreeSet<u64>,
    /// The row a Shift-click selects a range from.
    anchor: Option<u64>,
    /// Colour tags of each log (by its address, as [`FilterKey::logs`]);
    /// in memory only.
    tags: HashMap<usize, Tags>,
    /// The picked chart time the table last scrolled to.
    scrolled_to: Option<f64>,
    /// Indexes into [`Logs::rows`] of the rows that pass the filters.
    shown: Vec<usize>,
    /// What `shown` was built from.
    key: Option<FilterKey>,
    /// The text filters whose regular expression does not compile, each
    /// with why.
    errors: Vec<(Field, String)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            level: Priority::Verbose,
            text: TextFilter::default(),
            follow: true,
            selected: BTreeSet::new(),
            anchor: None,
            tags: HashMap::new(),
            scrolled_to: None,
            shown: Vec::new(),
            key: None,
            errors: Vec::new(),
        }
    }
}

/// Indexes of the rows that pass the filters, oldest first.
///
/// # Arguments
/// * `rows` - The log rows.
/// * `level` - Lowest severity shown.
/// * `m` - Text filters.
/// * `context` - The Context column's text of a row ([`context_text`]);
///   asked only when the Context filter is set.
pub fn filter_rows<'a, 'c>(
    rows: impl IntoIterator<Item = &'a LogRow>,
    level: Priority,
    m: &Matchers,
    context: impl Fn(&LogRow) -> std::borrow::Cow<'c, str>,
) -> Vec<usize> {
    rows.into_iter()
        .enumerate()
        .filter(|(_, r)| {
            log_priority(r.entry.prio) as i32 <= level as i32
                && m.message.is_match(&r.entry.message)
                && m.app.is_match(&r.entry.app_name)
                && (m.context.is_all() || m.context.is_match(&context(r)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The rows as aligned plain text, one line per row under a header line:
/// Time, Level, App, PID, CPID, Context and Message. Lines of a multi-line
/// message continue under the Message column.
///
/// # Arguments
/// * `logs` - The log (for context names).
/// * `rows` - The rows, in order.
/// * `src` - Clock of the Time column.
pub fn format_rows<'a>(logs: &Logs, rows: impl IntoIterator<Item = &'a LogRow>, src: TimeSource) -> String {
    const HEAD: [&str; 7] = ["Time", "Level", "App", "PID", "CPID", "Context", "Message"];
    let lines: Vec<[String; 7]> = rows
        .into_iter()
        .map(|r| {
            [
                row_time(r, src),
                level_name(log_priority(r.entry.prio)).to_string(),
                r.entry.app_name.clone(),
                r.entry.pid.to_string(),
                r.entry.cpid.to_string(),
                context_text(logs, r).0.into_owned(),
                r.entry.message.trim_end().to_string(),
            ]
        })
        .collect();
    let mut width = HEAD.map(|h| h.chars().count());
    for l in &lines {
        for (w, c) in width.iter_mut().zip(l.iter()).take(6) {
            *w = (*w).max(c.chars().count());
        }
    }
    let indent: usize = width[..6].iter().map(|w| w + 2).sum();
    let mut out = String::new();
    let mut push = |cells: [&str; 7]| {
        let mut line = String::new();
        for (i, c) in cells.iter().enumerate().take(6) {
            // PID and CPID right-aligned, the rest left-aligned.
            if i == 3 || i == 4 {
                line += &format!("{c:>w$}  ", w = width[i]);
            } else {
                line += &format!("{c:<w$}  ", w = width[i]);
            }
        }
        let mut msg = cells[6].lines();
        line += msg.next().unwrap_or("");
        for more in msg {
            line += &format!("\n{:indent$}{more}", "");
        }
        out += line.trim_end();
        out.push('\n');
    };
    push(HEAD);
    for l in &lines {
        push([&l[0], &l[1], &l[2], &l[3], &l[4], &l[5], &l[6]]);
    }
    out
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

/// What the user asked for on the selected rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Copy them to the clipboard as text.
    Copy,
    /// Select every row shown.
    SelectAll,
    /// Put a tag on them, or take it off (`None`).
    Tag(Option<Tag>),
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
                let seq = logs.rows[st.shown[pos]].seq;
                st.selected = BTreeSet::from([seq]);
                st.anchor = Some(seq);
                scroll = Some(pos);
            }
        }
        None => st.scrolled_to = None,
        _ => {}
    }
    let (picked, mut action) = table(ui, logs, st, win.src, scroll, st.follow && win.mark.is_none());
    if let Some(t) = picked {
        // The pick comes from this table: it must not scroll it.
        st.scrolled_to = Some(t.get(win.src) as f64);
    }

    // Ctrl/Cmd+C and Ctrl/Cmd+A while no text field has the keyboard.
    if action.is_none() && ui.memory(|m| m.focused().is_none()) {
        action = ui.input(|i| {
            if i.events.iter().any(|e| matches!(e, egui::Event::Copy)) {
                Some(Action::Copy)
            } else if i.modifiers.command && i.key_pressed(egui::Key::A) {
                Some(Action::SelectAll)
            } else {
                None
            }
        });
    }
    match action {
        Some(Action::Copy) if !st.selected.is_empty() => {
            let rows = st.shown.iter().map(|&i| &logs.rows[i]).filter(|r| st.selected.contains(&r.seq));
            ui.ctx().copy_text(format_rows(logs, rows, win.src));
        }
        Some(Action::SelectAll) => {
            st.selected = st.shown.iter().map(|&i| logs.rows[i].seq).collect();
        }
        Some(Action::Tag(tag)) => {
            let id = logs_id(logs);
            st.tags.entry(id).or_default().set(st.selected.iter().copied(), tag);
        }
        _ => {}
    }
    picked
}

/// Identifies a [`Logs`] (live model or saved session) by its address.
fn logs_id(logs: &Logs) -> usize {
    logs as *const Logs as usize
}

/// A labelled filter text field with a clear button.
///
/// # Arguments
/// * `label` - Label before the field.
/// * `text` - The filter text.
/// * `regex` - The text is a regular expression (for the hint).
/// * `width` - Field width.
/// * `error` - Why the expression does not compile, if it does not.
fn filter_edit(ui: &mut Ui, label: &str, text: &mut String, regex: bool, width: f32, error: Option<&str>) {
    ui.label(label);
    let hint = if regex { "regular expression" } else { "text" };
    let edit = egui::TextEdit::singleline(text).hint_text(hint).desired_width(width);
    let edit = if error.is_some() { edit.text_color(color::red()) } else { edit };
    let resp = ui.add(edit);
    if let Some(e) = error {
        resp.on_hover_text(e);
    }
    if !text.is_empty() && ui.small_button("×").on_hover_text("Clear").clicked() {
        text.clear();
    }
    ui.add_space(6.0);
}

/// Filter bar: level, message, App and Context texts, regex and case
/// switches, follow, and the row counts.
fn toolbar(ui: &mut Ui, logs: &Logs, st: &mut State) {
    ui.horizontal_wrapped(|ui| {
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
        let err = |f: Field| st.errors.iter().find(|(e, _)| *e == f).map(|(_, m)| m.clone());
        let (e_msg, e_app, e_ctx) = (err(Field::Message), err(Field::App), err(Field::Context));
        filter_edit(ui, "Message", &mut st.text.text, st.text.regex, 220.0, e_msg.as_deref());
        filter_edit(ui, "App", &mut st.text.app, st.text.regex, 110.0, e_app.as_deref());
        filter_edit(ui, "Context", &mut st.text.context, st.text.regex, 110.0, e_ctx.as_deref());
        ui.checkbox(&mut st.text.regex, "Regex").on_hover_text("Match the message, App and Context with regular expressions");
        ui.checkbox(&mut st.text.case, "Match case");
        ui.checkbox(&mut st.follow, "Follow").on_hover_text("Keep the newest entry in view while no time is picked");
        let kept = logs.rows.len();
        let mut count = format!("{} of {kept} entries", st.shown.len());
        if logs.total > kept as u64 {
            count += &format!(" (newest {kept} of {} received)", logs.total);
        }
        if st.selected.len() > 1 {
            count += &format!(", {} selected", st.selected.len());
        }
        ui.label(RichText::new(count).color(color::dim()));
        if !st.errors.is_empty() {
            ui.label(RichText::new("invalid regex").color(color::red()));
        }
    });
}

/// Rebuilds the filtered row list when the rows or the filters changed.
fn refilter(logs: &Logs, st: &mut State) {
    let key = FilterKey {
        logs: logs_id(logs),
        total: logs.total,
        first: logs.rows.front().map(|r| r.seq).unwrap_or(0),
        len: logs.rows.len(),
        level: st.level as i32,
        text: st.text.clone(),
        ctx_names: logs.ctx_names.len(),
        pid_ctx: logs.pid_ctx.len(),
    };
    if st.key.as_ref() == Some(&key) {
        return;
    }
    // Another log, or the same one started over (a new connection): the
    // selection, and for a restart the tags, are of rows no longer there.
    if let Some(old) = &st.key {
        let restarted = old.logs == key.logs && key.total < old.total;
        if old.logs != key.logs || restarted {
            st.selected.clear();
            st.anchor = None;
        }
        if restarted {
            st.tags.remove(&key.logs);
        }
    }
    match Matchers::new(&st.text) {
        Ok(m) => {
            st.shown = filter_rows(&logs.rows, st.level, &m, |r| context_text(logs, r).0);
            st.errors.clear();
        }
        // Keep the last good result while an expression is being typed.
        Err(e) => st.errors = e,
    }
    if !st.errors.is_empty() && st.key.as_ref().is_none_or(|k| k.logs != key.logs || k.first != key.first) {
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
/// The times of the row clicked this frame, and what the row context menu
/// asked for.
fn table(ui: &mut Ui, logs: &Logs, st: &mut State, src: TimeSource, scroll: Option<usize>, stick: bool) -> (Option<Times>, Option<Action>) {
    let mut picked = None;
    let mut action = None;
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
    let no_tags = Tags::default();
    let tags = st.tags.get(&logs_id(logs)).unwrap_or(&no_tags);
    let shown = &st.shown;
    let selection = &mut st.selected;
    let anchor = &mut st.anchor;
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
        body.rows(20.0, shown.len(), |mut row| {
            let pos = row.index();
            let r = &logs.rows[shown[pos]];
            let prio = log_priority(r.entry.prio);
            let selected = selection.contains(&r.seq);
            let tag = tags.get(r.seq);
            row.set_selected(selected);
            // Tagged and highlighted rows keep their color unless selected;
            // a tag beats the severity color.
            let bg = if selected { None } else { tag.map(Tag::color).or_else(|| highlight(prio)) };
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
                // A selected tagged row shows its tag as a strip at the left.
                if let Some(t) = tag.filter(|_| selected) {
                    let m = TABLE_CELL_MARGIN;
                    let rect = ui.max_rect().expand2(egui::vec2(m.left as f32, m.top as f32));
                    ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(5.0, rect.height())), 0.0, t.color());
                }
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
                match context_text(logs, r) {
                    (name, true) => ui.label(fg(RichText::new(name).monospace(), false)),
                    (id, false) => ui.label(fg(RichText::new(id).monospace(), true)).on_hover_text("Context id; no process list has named it yet"),
                };
            });
            row.col(|ui| {
                cell_bg(ui);
                let one_line = r.entry.message.replace('\n', " ⏎ ");
                ui.add(egui::Label::new(fg(RichText::new(one_line).monospace(), false)).truncate())
                    .on_hover_text(&r.entry.message);
            });
            let resp = row.response();
            if resp.clicked() {
                let mods = resp.ctx.input(|i| i.modifiers);
                if mods.shift && let Some(a) = anchor.and_then(|a| shown.iter().position(|&i| logs.rows[i].seq == a)) {
                    // Range from the anchor; Ctrl/Cmd keeps the rest.
                    if !mods.command {
                        selection.clear();
                    }
                    selection.extend(shown[a.min(pos)..=a.max(pos)].iter().map(|&i| logs.rows[i].seq));
                } else if mods.command {
                    if !selection.remove(&r.seq) {
                        selection.insert(r.seq);
                    }
                    *anchor = Some(r.seq);
                } else if selected && selection.len() == 1 {
                    selection.clear();
                    *anchor = None;
                } else {
                    *selection = BTreeSet::from([r.seq]);
                    *anchor = Some(r.seq);
                    picked = Some(r.times);
                }
            }
            // Right-click on a row outside the selection selects that row.
            if resp.secondary_clicked() && !selected {
                *selection = BTreeSet::from([r.seq]);
                *anchor = Some(r.seq);
            }
            resp.context_menu(|ui| {
                let n = if selection.contains(&r.seq) { selection.len() } else { 1 };
                let rows = if n == 1 { "row".to_string() } else { format!("{n} rows") };
                if ui.button(format!("Copy {rows}")).clicked() {
                    action = Some(Action::Copy);
                    ui.close();
                }
                if ui.button("Select all").clicked() {
                    action = Some(Action::SelectAll);
                    ui.close();
                }
                ui.separator();
                ui.label(RichText::new(format!("Tag {rows}")).color(color::dim()));
                for t in Tag::ALL {
                    let text = RichText::new(format!("■  {}", t.name()));
                    let text = if tag == Some(t) && n == 1 { text.strong() } else { text };
                    if ui.button(text.color(t.color())).clicked() {
                        action = Some(Action::Tag(Some(t)));
                        ui.close();
                    }
                }
                let any_tagged = if n == 1 { tag.is_some() } else { selection.iter().any(|&s| tags.get(s).is_some()) };
                if ui.add_enabled(any_tagged, egui::Button::new("Remove tag")).clicked() {
                    action = Some(Action::Tag(None));
                    ui.close();
                }
            });
        });
    });
    (picked, action)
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

    fn matcher(text: &str, regex: bool, case: bool) -> Matchers {
        Matchers::new(&TextFilter { text: text.into(), regex, case, ..Default::default() }).unwrap()
    }

    fn all() -> Matchers {
        matcher("", false, false)
    }

    /// Context of a test row: its cid in hex.
    fn ctx(r: &LogRow) -> std::borrow::Cow<'static, str> {
        format!("{:x}", r.entry.cid).into()
    }

    #[test]
    fn level_keeps_that_severity_and_worse() {
        let r = rows();
        assert_eq!(filter_rows(&r, Priority::Verbose, &all(), ctx), [0, 1, 2, 3, 4]);
        assert_eq!(filter_rows(&r, Priority::Warn, &all(), ctx), [1, 2, 4]);
        assert_eq!(filter_rows(&r, Priority::Fatal, &all(), ctx), [4]);
    }

    #[test]
    fn text_and_regex_filters() {
        let r = rows();
        assert_eq!(filter_rows(&r, Priority::Verbose, &matcher("disk", false, false), ctx), [1]);
        assert!(filter_rows(&r, Priority::Verbose, &matcher("disk", false, true), ctx).is_empty(), "case matters");
        assert_eq!(filter_rows(&r, Priority::Verbose, &matcher(r"errno=\d+|^retry", true, false), ctx), [2, 3]);
        assert_eq!(filter_rows(&r, Priority::Error, &matcher("^(write|giving)", true, false), ctx), [2, 4]);
        let bad = Matchers::new(&TextFilter { app: "(unclosed".into(), regex: true, ..Default::default() }).err().unwrap();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, Field::App);
    }

    fn tagged_rows() -> std::collections::VecDeque<LogRow> {
        let mut r = rows();
        for (row, (app, cid)) in r.iter_mut().zip([("init", 0x10), ("diskmon", 0x20), ("diskmon", 0x20), ("netd", 0x30), ("init", 0x10)]) {
            row.entry.app_name = app.into();
            row.entry.cid = cid;
        }
        r
    }

    #[test]
    fn app_and_context_filters() {
        let r = tagged_rows();
        let f = |text: &str, app: &str, context: &str, regex: bool| {
            let m = Matchers::new(&TextFilter { text: text.into(), app: app.into(), context: context.into(), regex, case: false }).unwrap();
            filter_rows(&r, Priority::Verbose, &m, ctx)
        };
        assert_eq!(f("", "DISK", "", false), [1, 2], "App, any case");
        assert_eq!(f("", "", "30", false), [3], "Context");
        assert_eq!(f("", "^(init|netd)$", "", true), [0, 3, 4], "regex on App");
        assert_eq!(f("", "", "^[12]0$", true), [0, 1, 2, 4], "regex on Context");
        assert_eq!(f("full|fail", "disk", "20", true), [1, 2], "all three");
        assert_eq!(f("retry", "init", "", false), Vec::<usize>::new(), "every filter must pass");
    }

    #[test]
    fn a_row_has_one_tag_and_it_comes_off() {
        let mut t = Tags::default();
        t.set([1, 2, 3], Some(Tag::Green));
        t.set([2], Some(Tag::Cyan));
        assert_eq!(t.get(1), Some(Tag::Green));
        assert_eq!(t.get(2), Some(Tag::Cyan));
        assert_eq!(t.rows(Tag::Green).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(t.rows(Tag::Cyan).collect::<Vec<_>>(), [2]);
        t.set([1, 2], None);
        assert_eq!((t.get(1), t.get(2), t.get(3)), (None, None, Some(Tag::Green)));
        assert_eq!(t.rows(Tag::Cyan).count(), 0);
        assert_eq!(t.get(99), None);
    }

    #[test]
    fn copied_rows_are_aligned_text() {
        let mut r = tagged_rows();
        r[2].entry.message = "write failed\nerrno=28".into();
        r[1].entry.pid = 1234;
        let logs = Logs::default();
        let text = format_rows(&logs, r.iter().skip(1).take(2), TimeSource::Monotonic);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("Time ") && lines[0].ends_with("Message"), "{text}");
        let msg_col = lines[0].find("Message").unwrap();
        assert_eq!(lines[1].find("Disk almost full"), Some(msg_col), "{text}");
        assert_eq!(lines[2].find("write failed"), Some(msg_col), "{text}");
        assert_eq!(lines[3].find("errno=28"), Some(msg_col), "continuation under Message: {text}");
        assert!(lines[1].contains("WARN") && lines[1].contains("diskmon") && lines[1].contains(" 1234 "), "{text}");
        assert!(lines[2].contains("ERROR") && lines[2].contains(" 20 "), "context id when unnamed: {text}");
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
