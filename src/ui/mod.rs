// SPDX-License-Identifier: GPL-3.0-or-later

//! egui application: top bar with tabs, session strip, the active view, and a
//! status bar. All network and SQLite work runs on background threads; this
//! module only drains their events and draws.
//!
//! # Data flow
//!
//! 1. [`TkmApp::connect`] starts a [`crate::client`] thread. Its callback tees
//!    every [`ClientEvent`] to the [`Recorder`] (when recording) and to an
//!    mpsc channel, then asks egui for a repaint.
//! 2. Each frame, [`TkmApp::drain_events`] feeds samples into the live
//!    [`Model`]; [`TkmApp::poll_loading`] picks up a saved session that
//!    [`TkmApp::open_saved`] loads on a worker thread.
//! 3. The active view draws from a [`View`]: the live model, or a saved
//!    session's [`Saved::now`] snapshot and [`Saved::hist`] history.
//!
//! The persistent part of the state ([`Settings`]) is stored by eframe
//! (`eframe::App::save`) and restored in [`TkmApp::new`].
//!
//! # See also
//!
//! - egui immediate mode: <https://docs.rs/egui>
//! - eframe application lifecycle: <https://docs.rs/eframe/latest/eframe/trait.App.html>

mod about;
mod assistant;
mod contexts;
mod headerbar;
mod io;
mod logs;
mod memory;
mod overview;
pub mod platform;
mod processes;
mod sessions;
mod snapshot;
pub mod themes;
mod timeline;
pub mod widgets;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Color32, RichText, Ui};

use crate::client::{self, ClientConfig, ClientEvent, ClientHandle, DeviceTarget, LaneInfo};
use crate::model::Model;
use crate::proto::{SCHEMA_VERSION, monitor};
use crate::sample::{Sample, TimeSource, Times, now_secs};
use crate::store::{DbTarget, PgConfig, Recorder, SessionRow};
use themes::ColorTheme;
use timeline::Saved;
use widgets::{PlotWindow, View, color};

/// Top-level views, in tab order (keys 1 to 7 select them).
///
/// A saved tab that no longer exists (Sessions, now a window) reads back
/// as [`Tab::Overview`] (see [`de_tab`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Tab {
    /// btop-style dashboard ([`overview`]).
    Overview,
    /// Process table with detail pane ([`processes`]).
    Processes,
    /// Per-context totals ([`contexts`]).
    Contexts,
    /// meminfo, vmstat and buddyinfo ([`memory`]).
    Memory,
    /// Disks and wireless ([`io`]).
    Io,
    /// Log entries the device forwards ([`logs`]).
    Logs,
    /// Chat with an AI assistant about the recorded sessions ([`assistant`]).
    Assistant,
}

impl Tab {
    /// Every tab, in the order shown in the top bar.
    const ALL: [Tab; 7] = [Tab::Overview, Tab::Processes, Tab::Contexts, Tab::Memory, Tab::Io, Tab::Logs, Tab::Assistant];

    /// Text of the tab in the top bar.
    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Processes => "Processes",
            Tab::Contexts => "Contexts",
            Tab::Memory => "Memory",
            Tab::Io => "Disks & Net",
            Tab::Logs => "Logs",
            Tab::Assistant => "Assistant",
        }
    }
    /// Keyboard shortcut that selects the tab (digits 1 to 7).
    ///
    /// # See also
    ///
    /// [`TkmApp::shortcuts`], which ignores the keys while a text field has focus.
    fn key(self) -> egui::Key {
        match self {
            Tab::Overview => egui::Key::Num1,
            Tab::Processes => egui::Key::Num2,
            Tab::Contexts => egui::Key::Num3,
            Tab::Memory => egui::Key::Num4,
            Tab::Io => egui::Key::Num5,
            Tab::Logs => egui::Key::Num6,
            Tab::Assistant => egui::Key::Num7,
        }
    }
}

/// Plot windows offered in the top bar, in seconds (0 = whole session).
const WINDOWS: [(u64, &str); 7] = [(10, "10 s"), (60, "1 min"), (300, "5 min"), (900, "15 min"), (3600, "1 h"), (21600, "6 h"), (0, "All")];

/// Application theme chosen in the settings window.
#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum AppTheme {
    /// Follow the OS light/dark setting.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl AppTheme {
    /// Every choice, in the order the settings window lists them.
    pub const ALL: [AppTheme; 3] = [AppTheme::System, AppTheme::Light, AppTheme::Dark];

    /// Text shown in the settings window.
    pub fn label(self) -> &'static str {
        match self {
            AppTheme::System => "Follow System Settings",
            AppTheme::Light => "Light",
            AppTheme::Dark => "Dark",
        }
    }

    /// The matching egui preference, for [`platform::apply_theme`].
    fn preference(self) -> egui::ThemePreference {
        match self {
            AppTheme::System => egui::ThemePreference::System,
            AppTheme::Light => egui::ThemePreference::Light,
            AppTheme::Dark => egui::ThemePreference::Dark,
        }
    }
}

/// Where recorded sessions are stored (connect dialog).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, serde::Serialize, serde::Deserialize)]
pub enum DbBackend {
    /// An SQLite file ([`Settings::db_path`]).
    #[default]
    Sqlite,
    /// A PostgreSQL server ([`Settings::pg`]).
    Postgres,
}

/// Everything the app remembers between runs.
///
/// Serialized with serde into eframe's storage under [`eframe::APP_KEY`];
/// `#[serde(default)]` lets an older file without the newer fields load.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Light/dark appearance of the native look (settings window).
    pub theme: AppTheme,
    /// Native look or a hardcoded color theme (settings window).
    pub color_theme: ColorTheme,
    /// Chart clock used at every start (settings window).
    pub default_time_source: TimeSource,
    /// Chart window in seconds used at every start (settings window; 0 = all).
    pub default_window_secs: u64,
    /// Device the connect dialog shows and [`TkmApp::connect`] uses.
    pub target: DeviceTarget,
    /// Most recently used devices, newest first (at most 8).
    pub recent: Vec<DeviceTarget>,
    /// Start a new session when the connection drops.
    pub auto_reconnect: bool,
    /// Record live sessions into the database ([`Self::db`]).
    pub record: bool,
    /// Which database records and lists sessions.
    pub db_backend: DbBackend,
    /// SQLite database for [`DbBackend::Sqlite`].
    pub db_path: PathBuf,
    /// PostgreSQL server for [`DbBackend::Postgres`]. Its password is saved
    /// only when [`Self::pg_remember`] is set (see `TkmApp::save`).
    pub pg: PgConfig,
    /// Keep the PostgreSQL password in the settings file (unencrypted).
    pub pg_remember: bool,
    /// Current chart clock in the top bar; starts from the default above.
    pub time_source: TimeSource,
    /// Current chart window in the top bar; starts from the default above.
    pub window_secs: u64,
    /// Tab shown at the last exit.
    #[serde(deserialize_with = "de_tab")]
    pub tab: Tab,
    /// Assistant provider, model and skills (keys and tokens live in the
    /// OS keychain, see [`crate::assistant::secrets`]).
    pub assistant: crate::assistant::AssistantSettings,
}

/// Reads [`Settings::tab`]; a tab that no longer exists, such as the old
/// Sessions tab, becomes [`Tab::Overview`] instead of failing the whole
/// settings file.
///
/// # Errors
/// When the value is not a tab name at all.
fn de_tab<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Tab, D::Error> {
    use serde::Deserialize;
    /// Every tab name a settings file may hold.
    #[derive(Deserialize)]
    enum Saved {
        /// [`Tab::Overview`].
        Overview,
        /// [`Tab::Processes`].
        Processes,
        /// [`Tab::Contexts`].
        Contexts,
        /// [`Tab::Memory`].
        Memory,
        /// [`Tab::Io`].
        Io,
        /// [`Tab::Logs`].
        Logs,
        /// [`Tab::Assistant`].
        Assistant,
        /// Any other name.
        #[serde(other)]
        Gone,
    }
    Ok(match Saved::deserialize(d)? {
        Saved::Overview | Saved::Gone => Tab::Overview,
        Saved::Processes => Tab::Processes,
        Saved::Contexts => Tab::Contexts,
        Saved::Memory => Tab::Memory,
        Saved::Io => Tab::Io,
        Saved::Logs => Tab::Logs,
        Saved::Assistant => Tab::Assistant,
    })
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: AppTheme::System,
            color_theme: ColorTheme::Native,
            default_time_source: TimeSource::Monotonic,
            default_window_secs: 300,
            target: DeviceTarget::default(),
            recent: Vec::new(),
            auto_reconnect: true,
            record: true,
            db_backend: DbBackend::Sqlite,
            db_path: default_db_path(),
            pg: PgConfig::default(),
            pg_remember: false,
            time_source: TimeSource::Monotonic,
            window_secs: 300,
            tab: Tab::Overview,
            assistant: Default::default(),
        }
    }
}

impl Settings {
    /// The database the chosen backend points at.
    pub fn db(&self) -> DbTarget {
        match self.db_backend {
            DbBackend::Sqlite => DbTarget::Sqlite(self.db_path.clone()),
            DbBackend::Postgres => DbTarget::Postgres(self.pg.clone()),
        }
    }

    /// Points the settings at a database: its backend and its file or
    /// server.
    pub fn set_db(&mut self, db: DbTarget) {
        match db {
            DbTarget::Sqlite(p) => {
                self.db_backend = DbBackend::Sqlite;
                self.db_path = p;
            }
            DbTarget::Postgres(c) => {
                self.db_backend = DbBackend::Postgres;
                self.pg = c;
            }
        }
    }
}

/// Default database location: `tkmviewer/tkmviewer.db` in the platform data
/// folder, or the current directory when there is none.
///
/// # Returns
///
/// For example `~/Library/Application Support/tkmviewer/tkmviewer.db` on
/// macOS, `~/.local/share/tkmviewer/tkmviewer.db` on Linux and
/// `%APPDATA%\tkmviewer\tkmviewer.db` on Windows.
///
/// # See also
///
/// [`dirs::data_dir`](https://docs.rs/dirs/latest/dirs/fn.data_dir.html)
pub fn default_db_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("tkmviewer")
        .join("tkmviewer.db")
}

/// Session metadata shown in the session strip.
#[derive(Clone)]
pub struct SessionView {
    /// Session name, as [`crate::store::session_name`] builds it.
    pub name: String,
    /// Session hash the device assigned.
    pub hash: String,
    /// `name (address:port)` of the device.
    pub device: String,
    /// CPU cores the device reported.
    pub core_count: u32,
    /// LibTaskMonitor version of the device (empty for saved sessions).
    pub libtkm_version: String,
    /// Update lanes from `SessionInfo` (empty for saved sessions).
    pub lanes: Vec<LaneInfo>,
    /// Keep-alive interval in microseconds (0 for saved sessions).
    pub keep_alive_us: u64,
    /// Start time, host seconds since the Unix epoch.
    pub started: u64,
    /// End time, when the session has ended.
    pub ended: Option<u64>,
}

/// Connection state shown in the status bar.
#[derive(Clone, PartialEq)]
enum ConnState {
    /// No client running.
    Idle,
    /// TCP connect in progress; the attempt number (1 = first).
    Connecting(u32),
    /// Connected; waiting for the device's `SessionInfo`.
    Handshake,
    /// Session running; samples arrive.
    Live,
    /// Connection dropped, with the reason.
    Lost(String),
}

/// Background load of a saved session ([`TkmApp::open_saved`]).
pub enum Loading {
    /// Nothing loading.
    Idle,
    /// A worker thread is reading a session.
    Running {
        /// Receives the loaded session or an error message.
        rx: Receiver<Result<Saved, String>>,
        /// Name of the session, for the status bar.
        what: String,
    },
}

/// Per-view UI state that survives across frames.
#[derive(Default)]
pub struct ViewState {
    /// Processes tab: sort, filter, selection.
    pub procs: processes::State,
    /// Contexts tab: sort and selection.
    pub contexts: contexts::State,
    /// Sessions window: cached session list.
    pub sessions: sessions::State,
    /// Logs tab: filters, selection and scroll position.
    pub logs: logs::State,
    /// Assistant tab: the chat and its settings window.
    pub assistant: assistant::State,
}

/// The eframe application.
///
/// # See also
///
/// [`eframe::App`] for the per-frame [`ui`](eframe::App::ui) and
/// [`save`](eframe::App::save) hooks this type implements.
pub struct TkmApp {
    /// Persistent settings.
    settings: Settings,
    /// Sender cloned into the client callback.
    events_tx: Sender<ClientEvent>,
    /// Drained every frame by [`Self::drain_events`].
    events_rx: Receiver<ClientEvent>,
    /// Running network client, if any.
    client: Option<ClientHandle>,
    /// SQLite recorder, shared with the client callback.
    recorder: Option<Arc<Recorder>>,
    /// Connection state for the status bar.
    conn: ConnState,
    /// Model fed by the live session.
    live: Model,
    /// Metadata of the live (or last live) session.
    live_session: Option<SessionView>,
    /// Saved session being browsed; takes precedence over live data.
    saved: Option<Saved>,
    /// Saved session load in progress.
    loading: Loading,
    /// Connect dialog open.
    show_connect: bool,
    /// Settings window open.
    show_settings: bool,
    /// The sessions window is open.
    show_sessions: bool,
    /// The About window is open.
    show_about: bool,
    /// Application icon for the About window, loaded when first shown.
    about_icon: Option<egui::TextureHandle>,
    /// The macOS About menu item opens [`Self::about_window`] (see
    /// `about::menu`); tried every frame until it succeeds.
    #[cfg(target_os = "macos")]
    about_menu_done: bool,
    /// Recent messages: (host time, text, is error); at most 200.
    log: VecDeque<(u64, String, bool)>,
    /// Per-view UI state.
    vs: ViewState,
    /// Screenshot tour, when `TKMVIEWER_SNAPSHOT_DIR` is set.
    tour: Option<snapshot::Tour>,
    /// Recent live samples, oldest first, so a click on a chart can show
    /// the values at that time (see [`Self::trim_live_samples`]).
    live_samples: VecDeque<Arc<Sample>>,
    /// Time picked by clicking a chart, while one is picked.
    inspect: Option<Inspect>,
    /// Screenshot tours: pick this many seconds before the chart's right
    /// edge once data is there (`TKMVIEWER_SNAPSHOT_PICK`).
    tour_pick: Option<f64>,
    /// A log entry the Assistant asked to jump to, waiting for its session
    /// (`tkmSessions.Id`) to finish loading.
    pending_jump: Option<(i64, Times)>,
}

/// A time picked on a chart and the values at that time.
struct Inspect {
    /// Clock the time was picked on.
    src: TimeSource,
    /// Picked time, seconds on `src`.
    x: f64,
    /// What the pick belongs to: saved session id (or `None` live), the
    /// timeline cursor and the interval. A change drops the pick.
    key: (Option<i64>, u64, u64),
    /// Tables and meters at `x` ([`timeline::snapshot_on`]).
    model: Model,
}

/// Live samples kept for picking at most this far back, in seconds (on top
/// of the interval when that is shorter).
const LIVE_KEEP_SECS: u64 = 3600;

/// Live, a log entry at most this many seconds newer than the newest
/// sample picks the newest values (logs arrive on the fast lane, ahead of
/// slower sources).
const LOG_PICK_SLACK_SECS: f64 = 5.0;

/// Width of the saved-session picker at the right of the session strip.
const PICKER_W: f32 = 295.0;

impl TkmApp {
    /// Creates the app: sets up fonts and themes, restores [`Settings`],
    /// applies the default time source and window, and connects or opens the
    /// connect dialog.
    ///
    /// # Arguments
    ///
    /// * `cc` - eframe creation context (egui context and storage).
    /// * `connect` - device from the command line; connects at once.
    /// * `db` - database from `--db`; overrides the stored one.
    ///
    /// # Returns
    ///
    /// The app. Without `connect`, the connect dialog opens when no device
    /// was used before. `TKMVIEWER_SNAPSHOT_SESSION` opens a saved session
    /// instead (screenshot tours, see [`snapshot`]).
    pub fn new(cc: &eframe::CreationContext<'_>, connect: Option<DeviceTarget>, db: Option<DbTarget>) -> Self {
        platform::setup(&cc.egui_ctx);
        let mut settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        if let Some(db) = db {
            settings.set_db(db);
        }
        settings.time_source = settings.default_time_source;
        settings.window_secs = settings.default_window_secs;
        platform::apply_theme(&cc.egui_ctx, settings.theme.preference(), settings.color_theme);
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            settings,
            events_tx: tx,
            events_rx: rx,
            client: None,
            recorder: None,
            conn: ConnState::Idle,
            live: Model::new(),
            live_session: None,
            saved: None,
            loading: Loading::Idle,
            show_connect: std::env::var_os("TKMVIEWER_SNAPSHOT_CONNECT").is_some(),
            show_settings: std::env::var_os("TKMVIEWER_SNAPSHOT_SETTINGS").is_some(),
            show_sessions: std::env::var_os("TKMVIEWER_SNAPSHOT_SESSIONS").is_some(),
            show_about: std::env::var_os("TKMVIEWER_SNAPSHOT_ABOUT").is_some(),
            about_icon: None,
            #[cfg(target_os = "macos")]
            about_menu_done: false,
            log: VecDeque::new(),
            vs: ViewState::default(),
            tour: snapshot::Tour::from_env(),
            live_samples: VecDeque::new(),
            inspect: None,
            tour_pick: std::env::var("TKMVIEWER_SNAPSHOT_PICK").ok().and_then(|v| v.parse().ok()),
            pending_jump: None,
        };
        app.vs.sessions.dirty = true;
        // Developer aid for the screenshot tour: force the chart clock.
        if let Ok(v) = std::env::var("TKMVIEWER_SNAPSHOT_TIME")
            && let Some(src) = TimeSource::ALL.into_iter().find(|s| s.column().to_lowercase().starts_with(&v.to_lowercase()))
        {
            app.settings.time_source = src;
        }
        // Developer aid for the screenshot tour: open a saved session by id,
        // optionally with the cursor N seconds after its start.
        if let Some(id) = std::env::var("TKMVIEWER_SNAPSHOT_SESSION").ok().and_then(|v| v.parse::<i64>().ok()) {
            if let Some(row) = crate::store::list_sessions(&app.settings.db()).ok().and_then(|r| r.into_iter().find(|r| r.id == id)) {
                app.open_saved(row, &cc.egui_ctx);
            }
            return app;
        }
        if let Some(t) = connect {
            app.settings.target = t;
            app.connect(&cc.egui_ctx);
        } else if app.settings.recent.is_empty() {
            app.show_connect = true;
        }
        app
    }

    /// Logs a message (via [`log`]) and keeps it for the status bar.
    ///
    /// # Arguments
    ///
    /// * `msg` - the message.
    /// * `error` - logged as a warning and shown in red when true.
    fn note(&mut self, msg: impl Into<String>, error: bool) {
        let msg = msg.into();
        if error {
            log::warn!("{msg}");
        } else {
            log::info!("{msg}");
        }
        self.log.push_back((now_secs(), msg, error));
        while self.log.len() > 200 {
            self.log.pop_front();
        }
    }

    /// Connects to [`Settings::target`]: stops any running client, moves the
    /// target to the front of the recent list, opens the recorder if
    /// recording is on, and spawns a new client.
    ///
    /// The client callback records each event before forwarding it, so the
    /// database does not depend on the UI keeping up. A failure to open the
    /// database is noted and the session runs unrecorded.
    ///
    /// # Arguments
    ///
    /// * `ctx` - egui context, cloned into the callback to request repaints.
    ///
    /// # See also
    ///
    /// [`client::spawn`], [`Recorder::open`]
    fn connect(&mut self, ctx: &egui::Context) {
        self.disconnect();
        let target = self.settings.target.clone();
        self.settings.recent.retain(|t| t != &target);
        self.settings.recent.insert(0, target.clone());
        self.settings.recent.truncate(8);

        if self.settings.record {
            let db = self.settings.db();
            if self.recorder.as_ref().is_none_or(|r| r.target != db) {
                self.recorder = None;
                match Recorder::open(&db) {
                    Ok(r) => self.recorder = Some(Arc::new(r)),
                    Err(e) => self.note(format!("cannot open database {}: {e}", db.detail()), true),
                }
            }
        } else {
            self.recorder = None;
        }

        let tx = self.events_tx.clone();
        let rec = self.recorder.clone();
        let ctx = ctx.clone();
        let cfg = ClientConfig {
            target,
            auto_reconnect: self.settings.auto_reconnect,
            descriptor_id: "TkmViewer".into(),
        };
        self.client = Some(client::spawn(cfg, move |ev| {
            if let Some(rec) = &rec {
                match &ev {
                    ClientEvent::SessionStarted { info, target, started, .. } => {
                        rec.begin_session(info.clone(), target.clone(), *started)
                    }
                    ClientEvent::Sample(s) => rec.sample(s.clone()),
                    ClientEvent::Disconnected { .. } => rec.end_session(now_secs()),
                    _ => {}
                }
            }
            let _ = tx.send(ev);
            ctx.request_repaint();
        }));
        self.saved = None;
    }

    /// Asks the running client to stop; it reports
    /// [`ClientEvent::Finished`] when it has.
    fn disconnect(&mut self) {
        if let Some(c) = &self.client {
            c.stop();
        }
    }

    /// True while a client thread is running (connected or retrying).
    fn is_connected(&self) -> bool {
        self.client.as_ref().is_some_and(|c| !c.is_finished())
    }

    /// Applies every pending [`ClientEvent`]: connection state, a fresh
    /// [`Model`] per session, samples, device errors and disconnects.
    ///
    /// Warns when the device's LibTaskMonitor version differs from the
    /// vendored schema ([`SCHEMA_VERSION`]).
    fn drain_events(&mut self) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                ClientEvent::Connecting { attempt, target } => {
                    self.conn = ConnState::Connecting(attempt);
                    if attempt == 1 {
                        self.note(format!("connecting to {}:{}", target.address, target.port), false);
                    }
                }
                ClientEvent::Connected { peer } => {
                    self.conn = ConnState::Handshake;
                    self.note(format!("connected to {peer}"), false);
                }
                ClientEvent::SessionStarted { info, lanes, target, started } => {
                    let view = session_view(&info, lanes, &target, started);
                    if !info.libtkm_version.is_empty() && info.libtkm_version != SCHEMA_VERSION {
                        self.note(
                            format!("device libtkm {} differs from viewer schema {SCHEMA_VERSION}", info.libtkm_version),
                            true,
                        );
                    }
                    self.note(format!("session {} started", widgets::fmt_session(&view.hash)), false);
                    self.live = Model::new();
                    self.live_samples.clear();
                    self.inspect = None;
                    self.live_session = Some(view);
                    self.conn = ConnState::Live;
                    self.vs.sessions.dirty = true;
                }
                ClientEvent::Sample(s) => {
                    self.live.ingest(&s);
                    self.live_samples.push_back(s);
                    self.trim_live_samples();
                }
                ClientEvent::Status(s) => {
                    if s.what == monitor::status::What::Error as i32 {
                        self.note(format!("device error for {}: {}", s.request_id, s.reason), true);
                    }
                }
                ClientEvent::Disconnected { reason } => {
                    if let Some(v) = &mut self.live_session {
                        v.ended.get_or_insert(now_secs());
                    }
                    self.note(format!("disconnected: {reason}"), true);
                    self.conn = ConnState::Lost(reason);
                    self.vs.sessions.dirty = true;
                }
                ClientEvent::Finished => {
                    self.client = None;
                    if !matches!(self.conn, ConnState::Lost(_)) {
                        self.conn = ConnState::Idle;
                    }
                }
            }
        }
    }

    /// Picks up a saved session once its worker thread is done.
    ///
    /// `TKMVIEWER_SNAPSHOT_CURSOR=N` puts the timeline cursor N seconds after
    /// the session start (screenshot tours).
    fn poll_loading(&mut self) {
        if let Loading::Running { rx, .. } = &self.loading {
            match rx.try_recv() {
                Ok(Ok(mut saved)) => {
                    self.note(format!("opened saved session {}", saved.row.name), false);
                    if let Some(off) = std::env::var("TKMVIEWER_SNAPSHOT_CURSOR").ok().and_then(|v| v.parse::<u64>().ok()) {
                        saved.cursor = (saved.start + off).min(saved.end);
                    }
                    let id = saved.row.id;
                    self.saved = Some(saved);
                    self.loading = Loading::Idle;
                    if let Some((want, t)) = self.pending_jump.take()
                        && want == id
                    {
                        self.pick_log(t);
                    }
                }
                Ok(Err(e)) => {
                    self.note(e, true);
                    self.loading = Loading::Idle;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.loading = Loading::Idle,
            }
        }
    }

    /// Loads a recorded session on a worker thread; [`Self::poll_loading`]
    /// shows it when ready.
    ///
    /// # Arguments
    ///
    /// * `row` - the session, from [`crate::store::list_sessions`].
    /// * `ctx` - egui context, repainted as rows load and when done.
    ///
    /// # Errors
    ///
    /// A load failure ([`crate::store::load_session`]) is noted in the status
    /// bar; the current view stays.
    pub fn open_saved(&mut self, row: SessionRow, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let db = self.settings.db();
        let ctx = ctx.clone();
        let what = row.name.clone();
        let interval = self.settings.window_secs;
        std::thread::spawn(move || {
            let mut samples = Vec::new();
            let res = crate::store::load_session(&db, row.id, |s| samples.push(s), |_| ctx.request_repaint())
                .map(|_| {
                    let view = SessionView {
                        name: row.name.clone(),
                        hash: row.hash.clone(),
                        device: format!("{} ({}:{})", row.device_name, row.device_address, row.device_port),
                        core_count: row.core_count,
                        libtkm_version: String::new(),
                        lanes: Vec::new(),
                        keep_alive_us: 0,
                        started: row.start,
                        ended: (row.end != 0).then_some(row.end),
                    };
                    Saved::new(row, view, samples, interval)
                })
                .map_err(|e| format!("cannot load session: {e}"));
            let _ = tx.send(res);
            ctx.request_repaint();
        });
        self.loading = Loading::Running { rx, what };
    }

    /// The data the views show: the saved session's snapshot when one is
    /// open, else the live model.
    fn model(&self) -> (&Model, Option<&SessionView>) {
        match &self.saved {
            Some(s) => (&s.now, Some(&s.view)),
            None => (&self.live, self.live_session.as_ref()),
        }
    }

    /// The chart window every plot uses: one interval wide
    /// ([`Settings::window_secs`]).
    ///
    /// # Returns
    ///
    /// For a saved session, [`Saved::window`]: the interval from the timeline
    /// cursor. Live, the last interval up to the newest sample; while the
    /// session is younger than the interval the left part stays empty, so
    /// the width never changes. "All" (0) spans the whole session.
    fn window(&self) -> PlotWindow {
        if let Some(s) = &self.saved {
            return s.window(self.settings.window_secs, self.settings.time_source);
        }
        let m = &self.live;
        let src = self.settings.time_source;
        let to = m.now_x(src);
        let from = if self.settings.window_secs == 0 {
            m.first_times.map(|t| t.get(src) as f64).unwrap_or(to).min(to - 10.0)
        } else {
            to - self.settings.window_secs as f64
        };
        PlotWindow { src, from, to, mark: None }
    }

    /// Drops live samples older than the interval (at most
    /// [`LIVE_KEEP_SECS`]) plus five minutes, the look-back a pick needs to
    /// find each source's last value.
    fn trim_live_samples(&mut self) {
        let keep = match self.settings.window_secs {
            0 => LIVE_KEEP_SECS,
            w => w.min(LIVE_KEEP_SECS),
        } + 300;
        let newest = self.live_samples.back().map(|s| s.times.monotonic).unwrap_or(0);
        while self.live_samples.front().is_some_and(|s| s.times.monotonic + keep < newest) {
            self.live_samples.pop_front();
        }
    }

    /// What a pick belongs to (see [`Inspect::key`]).
    fn inspect_key(&self) -> (Option<i64>, u64, u64) {
        match &self.saved {
            Some(s) => (Some(s.row.id), s.cursor, self.settings.window_secs),
            None => (None, 0, self.settings.window_secs),
        }
    }

    /// Picks time `x` (seconds on the current chart clock), clicked on a
    /// chart: tables and meters then show each source's last value at or
    /// before it, if there is one.
    ///
    /// # Returns
    ///
    /// False when there is no sample by `x`; the values stay as they were.
    fn pick(&mut self, x: f64) -> bool {
        let src = self.settings.time_source;
        let model = match &self.saved {
            Some(s) => timeline::snapshot_on(s.samples(), src, x),
            None => timeline::snapshot_on(self.live_samples.make_contiguous(), src, x),
        };
        // Before the first sample there is nothing to show: keep the values.
        if model.samples == 0 {
            return false;
        }
        self.inspect = Some(Inspect { src, x, key: self.inspect_key(), model });
        true
    }

    /// Picks the time of a log entry selected in the Logs tab, so every
    /// chart, table and meter shows the data of that moment.
    ///
    /// A saved session moves its timeline cursor first when the entry is
    /// outside the chart interval. Live, an entry slightly newer than the
    /// newest sample picks the newest values; one older than the interval
    /// cannot be picked (its samples are gone) and is only noted.
    ///
    /// # Arguments
    ///
    /// * `t` - The entry's times ([`crate::model::LogRow::times`]).
    fn pick_log(&mut self, t: Times) {
        let src = self.settings.time_source;
        let interval = self.settings.window_secs;
        if let Some(s) = &mut self.saved {
            let inside = t.system >= s.cursor && (interval == 0 || t.system <= s.cursor.saturating_add(interval));
            if !inside {
                s.set_cursor(if interval == 0 { s.start } else { t.system.saturating_sub(interval / 2) });
            }
        }
        let win = self.window();
        let mut x = t.get(src) as f64;
        if self.saved.is_none() && x > win.to && x <= win.to + LOG_PICK_SLACK_SECS {
            x = win.to;
        }
        if x < win.from || x > win.to {
            self.note(format!("log entry at {} is outside the chart interval", widgets::fmt_axis_time(src, x)), false);
            return;
        }
        if !self.pick(x) {
            self.note(format!("no data at {} yet", widgets::fmt_axis_time(src, x)), false);
        }
    }

    /// Drops the pick when it no longer fits: another clock, interval,
    /// cursor or session, or (live) the time has scrolled out of the chart.
    fn check_pick(&mut self, win: &PlotWindow) {
        let key = self.inspect_key();
        let src = self.settings.time_source;
        if self.inspect.as_ref().is_some_and(|i| i.src != src || i.key != key || i.x < win.from || i.x > win.to) {
            self.inspect = None;
        }
    }

    /// Top bar: tabs, time source and window combo boxes, connect and
    /// disconnect, and the settings button. On macOS it starts after the
    /// traffic lights ([`platform::titlebar_inset`]).
    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            // macOS: the traffic lights sit here, over the unified title bar.
            ui.add_space(platform::titlebar_inset());
            // Linux header bar: window buttons GNOME puts on the left.
            if platform::client_decorations() && !headerbar::layout().left.is_empty() {
                headerbar::buttons(ui, &headerbar::layout().left);
                ui.add_space(8.0);
            }
            for t in Tab::ALL {
                let sel = self.settings.tab == t;
                let text = RichText::new(t.label());
                if ui.selectable_label(sel, if sel { text.strong() } else { text }).clicked() {
                    self.settings.tab = t;
                }
            }
            // The combo boxes are named by their tooltips. Narrow windows get
            // short time source names so nothing overlaps the tabs.
            let roomy = ui.available_width() > 620.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Linux header bar: window buttons on the right, added from
                // the edge inwards.
                if platform::client_decorations() && !headerbar::layout().right.is_empty() {
                    let right: Vec<_> = headerbar::layout().right.iter().rev().copied().collect();
                    headerbar::buttons(ui, &right);
                    ui.add_space(8.0);
                }
                if ui
                    .button(RichText::new("⚙").size(16.0))
                    .on_hover_text(if platform::OS == platform::Os::MacOs { "Settings (⌘,)" } else { "Settings (Ctrl+,)" })
                    .clicked()
                {
                    self.show_settings = true;
                }
                let tip = if platform::OS == platform::Os::MacOs { "Recorded sessions (⌘O)" } else { "Recorded sessions (Ctrl+O)" };
                if widgets::sessions_button(ui, self.show_sessions).on_hover_text(tip).clicked() {
                    self.show_sessions = true;
                    self.vs.sessions.dirty = true;
                }
                let connected = self.is_connected();
                let t = &self.settings.target;
                let tip = match &self.conn {
                    _ if !connected => "Not connected. Click to open the connect dialog and start a live session.".to_string(),
                    ConnState::Connecting(_) => format!("Connecting to {}:{}. Click to stop trying.", t.address, t.port),
                    _ => format!("Connected to {}:{}. Click to disconnect; the recorded session is kept.", t.address, t.port),
                };
                if widgets::connect_toggle(ui, connected).on_hover_text(tip).clicked() {
                    if connected {
                        self.disconnect();
                    } else {
                        self.show_connect = true;
                    }
                }
                ui.separator();
                let cur = WINDOWS.iter().find(|w| w.0 == self.settings.window_secs).map(|w| w.1).unwrap_or("custom");
                let hint = if self.saved.is_some() {
                    "Charts show this long from the timeline point"
                } else {
                    "Every chart shows this long, up to the newest sample"
                };
                egui::ComboBox::from_id_salt("window")
                    .selected_text(cur)
                    .width(70.0)
                    .show_ui(ui, |ui| {
                        for (secs, label) in WINDOWS {
                            ui.selectable_value(&mut self.settings.window_secs, secs, label);
                        }
                    })
                    .response
                    .on_hover_ui(|ui| {
                        ui.label(RichText::new(if self.saved.is_some() { "Interval" } else { "Window" }).strong());
                        ui.label(hint);
                    });
                let short = |s: TimeSource| s.label().trim_end_matches(" time");
                let src_text = if roomy { self.settings.time_source.label() } else { short(self.settings.time_source) };
                egui::ComboBox::from_id_salt("timesrc")
                    .selected_text(src_text)
                    .width(if roomy { 120.0 } else { 84.0 })
                    .show_ui(ui, |ui| {
                        for s in TimeSource::ALL {
                            ui.selectable_value(&mut self.settings.time_source, s, s.label());
                        }
                    })
                    .response
                    .on_hover_ui(|ui| {
                        ui.label(RichText::new("Time Source").strong());
                        ui.label("Clock for the chart time axis. Monotonic shows the device's raw CLOCK_MONOTONIC seconds.");
                    });
            });
        });
    }

    /// Line under the tabs: mode icon ([`widgets::mode_icon`]), session
    /// picker when not connected, session facts, and for a saved session the
    /// timeline ([`timeline::strip`]).
    fn session_strip(&mut self, ui: &mut Ui) {
        let mut back_to_live = false;
        let mut open_row = None;
        let connected = self.is_connected();
        self.vs.sessions.update(&self.settings.db(), ui.ctx());
        let pick = self.inspect.as_ref().map(|i| (i.src, i.x));
        let live = self.saved.is_none();
        let mut clear_pick = false;
        // Shown while a chart time is picked: when, and how to go back.
        let pick_badge = |ui: &mut Ui, clear: &mut bool| {
            if let Some((src, x)) = pick {
                ui.separator();
                ui.label(RichText::new(format!("values at {}", widgets::fmt_axis_time(src, x))).strong().color(color::yellow()))
                    .on_hover_text("Tables and meters show each source's last value at or before the time picked on a chart");
                let back = if live { "Back to latest values (Esc)" } else { "Back to the values at the interval end (Esc)" };
                if ui.small_button("×").on_hover_text(back).clicked() {
                    *clear = true;
                }
            }
        };
        {
            let (model, view) = self.model();
            let saved = self.saved.as_ref().map(|s| (s.row.id, s.row.name.clone(), s.sample_count()));
            let loading = match &self.loading {
                Loading::Running { what, .. } => Some(what.clone()),
                _ => None,
            };
            let to_live = self.live_session.is_some();
            ui.horizontal(|ui| {
                // Right side: the saved-session picker (only without a live
                // connection) and, while a saved session is shown, the button
                // that leaves it. The session details take the rest.
                let sp = ui.spacing().item_spacing.x;
                let h = ui.spacing().interact_size.y;
                let mut right_w = 0.0;
                if !connected {
                    right_w += PICKER_W + 2.0 * ui.spacing().button_padding.x + h + sp;
                }
                if saved.is_some() {
                    right_w += h * 1.2 + sp;
                }
                if loading.is_some() {
                    right_w += 180.0;
                }
                let left_w = (ui.available_width() - right_w).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, h),
                    egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                    |ui| {
                        let Some(v) = view else {
                            ui.label(RichText::new("No session. Connect to a TaskMonitor device or pick a saved session.").color(color::dim()));
                            return;
                        };
                        if let Some((_, _, count)) = &saved {
                            widgets::mode_icon(ui, widgets::Mode::Saved);
                            ui.label(RichText::new(&v.device).strong().color(color::title()));
                            ui.label(RichText::new(format!("session {}", widgets::fmt_session(&v.hash))).color(color::dim()));
                            ui.label(RichText::new(format!("{} cores", v.core_count)).color(color::dim()));
                            ui.label(RichText::new(format!("{count} samples")).color(color::dim()));
                            pick_badge(ui, &mut clear_pick);
                            return;
                        }
                        widgets::mode_icon(ui, widgets::Mode::Live);
                        ui.label(RichText::new(&v.device).strong().color(color::title()));
                        ui.label(RichText::new(format!("session {}", widgets::fmt_session(&v.hash))).color(color::dim()));
                        ui.label(RichText::new(format!("{} cores", v.core_count)).color(color::dim()));
                        if !v.libtkm_version.is_empty() {
                            let ok = v.libtkm_version == SCHEMA_VERSION;
                            let txt = format!("libtkm {}", v.libtkm_version);
                            if ok {
                                ui.label(RichText::new(txt).color(color::dim()));
                            } else {
                                ui.label(RichText::new(format!("! {txt}")).color(color::yellow()))
                                    .on_hover_text(format!("This viewer was built against LibTaskMonitor {SCHEMA_VERSION} schemas"));
                            }
                        }
                        for l in v.lanes.iter().filter(|l| !l.sources.is_empty()) {
                            let srcs: Vec<&str> = l.sources.iter().map(|s| s.as_str_name()).collect();
                            ui.label(RichText::new(format!("{} {}", l.name, widgets::fmt_interval(l.interval))).color(color::accent_text()))
                                .on_hover_text(srcs.join(", "));
                        }
                        if let Some(t) = model.last_times {
                            let age = now_secs().saturating_sub(t.receive);
                            ui.label(RichText::new(format!("{} samples, last {} s ago", model.samples, age)).color(color::dim()));
                        }
                        pick_badge(ui, &mut clear_pick);
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Shown (disabled) whenever the picker is, so the picker
                    // keeps its place when a session is opened or closed.
                    if saved.is_some() || !connected {
                        let tip = if to_live { "Back to the live session" } else { "Close the saved session" };
                        let resp = ui
                            .add_enabled_ui(saved.is_some(), |ui| widgets::leave_saved_button(ui, to_live))
                            .inner
                            .on_hover_text(tip)
                            .on_disabled_hover_text("No saved session is open");
                        if resp.clicked() {
                            back_to_live = true;
                        }
                    }
                    // With no live connection, any recorded session can be picked here.
                    if !connected {
                        egui::ComboBox::from_id_salt("session_pick")
                            .selected_text(saved.as_ref().map(|s| s.1.clone()).unwrap_or_else(|| "Open a saved session…".into()))
                            .width(PICKER_W)
                            .show_ui(ui, |ui| {
                                if self.vs.sessions.is_loading() {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(RichText::new("Reading sessions…").color(color::dim()));
                                    });
                                } else if let Some(e) = &self.vs.sessions.error {
                                    ui.label(RichText::new(e).color(color::yellow()));
                                } else if self.vs.sessions.rows.is_empty() {
                                    ui.label(RichText::new("No sessions in the database").color(color::dim()));
                                }
                                for r in self.vs.sessions.rows.iter().rev() {
                                    let sel = saved.as_ref().is_some_and(|s| s.0 == r.id);
                                    let dur = if r.end > r.start { widgets::fmt_uptime(r.end - r.start) } else { "open".into() };
                                    if ui.selectable_label(sel, format!("{}  ({dur})", r.name)).clicked() && !sel {
                                        open_row = Some(r.clone());
                                    }
                                }
                            });
                    }
                    if let Some(what) = &loading {
                        ui.label(RichText::new(format!("loading {what}…")).color(color::dim()));
                        ui.spinner();
                    }
                });
            });
        }
        if clear_pick {
            self.inspect = None;
        }
        let interval = self.settings.window_secs;
        if let Some(s) = &mut self.saved {
            ui.add_space(2.0);
            timeline::strip(ui, s, interval);
        }
        if back_to_live {
            self.saved = None;
        }
        if let Some(r) = open_row {
            let ctx = ui.ctx().clone();
            self.open_saved(r, &ctx);
        }
    }

    /// Bottom bar: connection state, recorder statistics, sample age and
    /// the latest message.
    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (dot, txt) = match &self.conn {
                ConnState::Idle => (color::dim(), "offline".to_string()),
                ConnState::Connecting(1) => (color::yellow(), "connecting…".to_string()),
                ConnState::Connecting(n) => (color::yellow(), format!("reconnecting (attempt {n})…")),
                ConnState::Handshake => (color::yellow(), "waiting for session…".to_string()),
                ConnState::Live => (color::green(), format!("live: {}:{}", self.settings.target.address, self.settings.target.port)),
                ConnState::Lost(r) => (color::red(), format!("disconnected: {r}")),
            };
            ui.label(RichText::new("•").color(dot).size(18.0));
            ui.label(txt);
            ui.separator();
            match &self.recorder {
                Some(r) => {
                    let rows = r.stats.rows.load(Ordering::Relaxed);
                    ui.label(RichText::new(format!("recording: {rows} rows written to {}", r.target.label())).color(color::dim()))
                        .on_hover_text(r.target.detail());
                    if let Some(e) = r.stats.last_error.lock().unwrap().as_ref() {
                        ui.label(RichText::new(format!("! {e}")).color(color::red()));
                    }
                }
                None => {
                    ui.label(RichText::new("not recording").color(color::dim()));
                }
            }
            if let Loading::Running { what, .. } = &self.loading {
                ui.separator();
                ui.spinner();
                ui.label(format!("loading {what}…"));
            }
            if let Some((_, msg, err)) = self.log.back() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui.label(RichText::new(msg).color(if *err { color::yellow() } else { color::dim() }));
                    r.on_hover_ui(|ui| {
                        for (t, m, e) in self.log.iter().rev().take(20) {
                            ui.label(RichText::new(format!("{}  {m}", widgets::fmt_epoch(*t))).color(if *e { color::yellow() } else { color::title() }));
                        }
                    });
                });
            }
        });
    }

    /// Connect dialog: device name, address and port, recent devices,
    /// auto-reconnect, recording and database path. Enter in a field or the
    /// Connect button calls [`Self::connect`].
    fn connect_window(&mut self, ctx: &egui::Context) {
        if !self.show_connect {
            return;
        }
        let mut open = true;
        let mut go = false;
        egui::Window::new("Connect to TaskMonitor")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("connect").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Device name");
                    ui.text_edit_singleline(&mut self.settings.target.name);
                    ui.end_row();
                    ui.label("Address");
                    let r = ui.text_edit_singleline(&mut self.settings.target.address);
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        go = true;
                    }
                    ui.end_row();
                    ui.label("TCP port");
                    ui.add(egui::DragValue::new(&mut self.settings.target.port).range(1..=65535));
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut self.settings.auto_reconnect, "Reconnect automatically (new session each time)");
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut self.settings.record, "Record sessions");
                    ui.end_row();
                    ui.label("Storage");
                    ui.horizontal(|ui| {
                        let before = self.settings.db_backend;
                        ui.radio_value(&mut self.settings.db_backend, DbBackend::Sqlite, "SQLite file");
                        ui.radio_value(&mut self.settings.db_backend, DbBackend::Postgres, "PostgreSQL server");
                        if self.settings.db_backend != before {
                            self.vs.sessions.dirty = true;
                        }
                    });
                    ui.end_row();
                    match self.settings.db_backend {
                        DbBackend::Sqlite => {
                            ui.label("Database");
                            ui.horizontal(|ui| {
                                let change = widgets::button_width(ui, "Change…") + ui.spacing().item_spacing.x;
                                widgets::path_label(ui, &self.settings.db_path, (ui.available_width() - change).max(40.0));
                                if ui.small_button("Change…").clicked()
                                    && let Some(p) = rfd::FileDialog::new()
                                        .add_filter("SQLite database", &["db", "sqlite", "sqlite3"])
                                        .set_file_name("tkmviewer.db")
                                        .save_file()
                                {
                                    self.settings.db_path = p;
                                    self.vs.sessions.dirty = true;
                                }
                            });
                            ui.end_row();
                        }
                        DbBackend::Postgres => {
                            if self.pg_fields(ui) {
                                go = true;
                            }
                        }
                    }
                });
                ui.label(
                    RichText::new("Polling intervals come from the device (taskmonitor.conf) in its session reply.")
                        .small()
                        .color(color::dim()),
                );
                if !self.settings.recent.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Recent").color(color::dim()));
                    let mut pick = None;
                    for t in &self.settings.recent {
                        if ui.link(format!("{}  {}:{}", t.name, t.address, t.port)).clicked() {
                            pick = Some(t.clone());
                        }
                    }
                    if let Some(t) = pick {
                        self.settings.target = t;
                    }
                }
                ui.separator();
                if ui.button(RichText::new("Connect").strong()).clicked() {
                    go = true;
                }
            });
        if go {
            self.connect(ctx);
            self.show_connect = false;
        } else if !open {
            self.show_connect = false;
        }
    }

    /// PostgreSQL rows of the connect dialog's grid: server and port,
    /// database, user, password, "Remember password" and a connection test
    /// that lists the server's sessions in the background.
    ///
    /// # Returns
    /// True when Enter was pressed in a field (connect).
    fn pg_fields(&mut self, ui: &mut Ui) -> bool {
        let mut enter = false;
        let mut check = |r: egui::Response| {
            if r.lost_focus() && r.ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                enter = true;
            }
        };
        let pg = &mut self.settings.pg;
        ui.label("Server");
        ui.horizontal(|ui| {
            check(ui.add(egui::TextEdit::singleline(&mut pg.host).hint_text("host or address").desired_width(150.0)));
            ui.label("port");
            ui.add(egui::DragValue::new(&mut pg.port).range(1..=65535));
        });
        ui.end_row();
        ui.label("Database");
        check(ui.add(egui::TextEdit::singleline(&mut pg.dbname).hint_text("taskmonitor")));
        ui.end_row();
        ui.label("User");
        check(ui.text_edit_singleline(&mut pg.user));
        ui.end_row();
        ui.label("Password");
        check(ui.add(egui::TextEdit::singleline(&mut pg.password).password(true)));
        ui.end_row();
        ui.label("");
        ui.checkbox(&mut self.settings.pg_remember, "Remember password")
            .on_hover_text("Stores the password unencrypted in TkmViewer's settings file");
        ui.end_row();
        ui.label("");
        ui.horizontal(|ui| {
            let st = &mut self.vs.sessions;
            if ui.add_enabled(!st.is_loading(), egui::Button::new("Test connection")).clicked() {
                st.dirty = true;
            }
            if st.is_loading() {
                ui.spinner();
            } else if st.target.as_ref() == Some(&self.settings.db()) {
                match &st.error {
                    Some(e) => ui.label(RichText::new(e).color(color::yellow())),
                    None => {
                        let n = st.rows.len();
                        ui.label(RichText::new(format!("Connected: {n} session{}", if n == 1 { "" } else { "s" })).color(color::green()))
                    }
                };
            }
        });
        ui.end_row();
        enter
    }

    /// Application settings. Changes apply at once and are saved with the
    /// rest of the app state; the defaults are also what the next start uses.
    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.heading("Settings");
            ui.add_space(8.0);
            let s = &mut self.settings;
            egui::Grid::new("settings_grid").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                let before = (s.theme, s.color_theme);
                ui.label("Theme");
                egui::ComboBox::from_id_salt("set_color_theme").width(200.0).selected_text(s.color_theme.label()).show_ui(ui, |ui| {
                    for t in ColorTheme::ALL {
                        ui.selectable_value(&mut s.color_theme, t, t.label());
                    }
                });
                ui.end_row();

                // Color themes are dark, so light/dark only applies to Native.
                let native = s.color_theme == ColorTheme::Native;
                ui.add_enabled(native, egui::Label::new("Appearance"));
                ui.add_enabled_ui(native, |ui| {
                    egui::ComboBox::from_id_salt("set_theme").width(200.0).selected_text(s.theme.label()).show_ui(ui, |ui| {
                        for t in AppTheme::ALL {
                            ui.selectable_value(&mut s.theme, t, t.label());
                        }
                    });
                })
                .response
                .on_disabled_hover_text("Color themes are dark; light and dark apply to the Native theme.");
                if (s.theme, s.color_theme) != before {
                    platform::apply_theme(ctx, s.theme.preference(), s.color_theme);
                }
                ui.end_row();

                ui.label("Default time source");
                let before = s.default_time_source;
                egui::ComboBox::from_id_salt("set_timesrc").width(200.0).selected_text(s.default_time_source.label()).show_ui(ui, |ui| {
                    for t in TimeSource::ALL {
                        ui.selectable_value(&mut s.default_time_source, t, t.label());
                    }
                });
                if s.default_time_source != before {
                    s.time_source = s.default_time_source;
                }
                ui.end_row();

                ui.label("Default interval");
                let before = s.default_window_secs;
                let cur = WINDOWS.iter().find(|w| w.0 == s.default_window_secs).map(|w| w.1).unwrap_or("custom");
                egui::ComboBox::from_id_salt("set_window").width(200.0).selected_text(cur).show_ui(ui, |ui| {
                    for (secs, label) in WINDOWS {
                        ui.selectable_value(&mut s.default_window_secs, secs, label);
                    }
                });
                if s.default_window_secs != before {
                    s.window_secs = s.default_window_secs;
                }
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new("Defaults apply at every start; the top bar changes them for this run only.")
                    .small()
                    .color(color::dim()),
            );
            ui.add_space(8.0);
            let mut about = false;
            ui.horizontal(|ui| {
                about = ui.button("About TkmViewer…").clicked();
                if ui.button("Assistant…").on_hover_text("AI provider, sign-in and skills").clicked() {
                    self.vs.assistant.show_settings = true;
                    ui.close();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Done").clicked() {
                        ui.close();
                    }
                });
            });
            if about {
                self.show_about = true;
                ui.close();
            }
        });
        if modal.should_close() {
            self.show_settings = false;
        }
    }

    /// The About window ([`about::show`]): opened from the macOS application
    /// menu or the settings window; Close, Esc or a click outside closes it.
    fn about_window(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        {
            if !self.about_menu_done {
                self.about_menu_done = about::menu::install(ctx);
            }
            if about::menu::take_request() {
                self.show_about = true;
            }
        }
        if !self.show_about {
            return;
        }
        let icon = self.about_icon.get_or_insert_with(|| {
            let i = platform::icon();
            let img = egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
            ctx.load_texture("about_icon", img, egui::TextureOptions::LINEAR)
        });
        let modal = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(400.0);
            about::show(ui, icon);
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    ui.close();
                }
            });
        });
        if modal.should_close() {
            self.show_about = false;
        }
    }

    /// Recorded sessions in a modal window: the database, its sessions, and
    /// Open and Delete. It closes when a session is opened (Open session or
    /// a double click), on Close, on Esc or on a click outside it.
    fn sessions_window(&mut self, ctx: &egui::Context) {
        if !self.show_sessions {
            return;
        }
        let live_hash = self.live_session.as_ref().filter(|_| self.conn == ConnState::Live).map(|v| v.hash.clone());
        let connected = self.is_connected();
        let screen = ctx.content_rect().size();
        let width = (screen.x - 80.0).clamp(420.0, 1000.0);
        // Room for the heading, the database row, buttons and Close.
        let table_h = (screen.y - 320.0).clamp(120.0, 480.0);
        let mut open_row = None;
        let modal = egui::Modal::new(egui::Id::unique("sessions")).show(ctx, |ui| {
            ui.set_width(width);
            ui.heading("Sessions");
            ui.add_space(6.0);
            open_row = sessions::show(ui, &mut self.settings, live_hash.as_deref(), connected, &mut self.vs.sessions, table_h);
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    ui.close();
                }
            });
        });
        // A delete confirmation on top takes Esc and outside clicks for itself.
        if modal.should_close() && self.vs.sessions.confirm_delete.is_none() {
            self.show_sessions = false;
        }
        if let Some(row) = open_row {
            self.show_sessions = false;
            self.open_saved(row, ctx);
        }
    }

    /// What the Assistant tab needs from the app: the database, its
    /// sessions, the open session, the chart interval and a picked time.
    fn assistant_env(&self) -> assistant::Env {
        let rows = self.vs.sessions.rows.clone();
        let open_session = match &self.saved {
            Some(s) => Some(s.row.id),
            None => self.live_session.as_ref().and_then(|v| rows.iter().find(|r| r.hash == v.hash).map(|r| r.id)),
        };
        let w = self.settings.window_secs;
        let interval = match &self.saved {
            Some(s) if w > 0 => Some((s.cursor, s.cursor + w)),
            Some(s) => Some((s.start, s.end)),
            None if w > 0 => self.live.last_times.map(|t| (t.system.saturating_sub(w), t.system)),
            None => None,
        };
        let picked = self.inspect.as_ref().filter(|i| i.src == TimeSource::System).map(|i| i.x as u64);
        assistant::Env { db: self.settings.db(), sessions: rows, open_session, interval, picked }
    }

    /// Carries out the Assistant's jump to a log entry: shows the Logs tab
    /// and picks the entry's time, opening its session first when another
    /// one is shown.
    fn assistant_jump(&mut self, env: &assistant::Env, session: Option<i64>, times: Times, ctx: &egui::Context) {
        self.settings.tab = Tab::Logs;
        match session {
            Some(id) if Some(id) != env.open_session => match env.sessions.iter().find(|r| r.id == id) {
                Some(r) => {
                    self.pending_jump = Some((id, times));
                    self.open_saved(r.clone(), ctx);
                }
                None => self.note(format!("session {id} is not in the database"), true),
            },
            _ => self.pick_log(times),
        }
    }

    /// Keyboard shortcuts: Cmd/Ctrl+, opens the settings, Cmd/Ctrl+O the
    /// sessions; 1 to 6 pick a tab
    /// ([`Tab::key`]) unless a text field has focus.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            self.show_settings = true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O)) {
            self.show_sessions = true;
            self.vs.sessions.dirty = true;
        }
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        if self.inspect.is_some() && !self.show_settings && !self.show_connect && !self.show_sessions && !self.show_about && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.inspect = None;
        }
        ctx.input(|i| {
            for t in Tab::ALL {
                if i.key_pressed(t.key()) {
                    self.settings.tab = t;
                }
            }
        });
    }
}

/// Builds the session strip data for a live session.
///
/// # Arguments
///
/// * `info` - the device's `SessionInfo` reply.
/// * `lanes` - update lanes derived from it ([`client::lanes_of`]).
/// * `target` - device connected to.
/// * `started` - host start time, seconds since the Unix epoch.
fn session_view(info: &monitor::SessionInfo, lanes: Vec<LaneInfo>, target: &DeviceTarget, started: u64) -> SessionView {
    SessionView {
        name: crate::store::session_name(target, started),
        hash: info.hash.clone(),
        device: format!("{} ({}:{})", target.name, target.address, target.port),
        core_count: info.core_count,
        libtkm_version: info.libtkm_version.clone(),
        lanes,
        keep_alive_us: info.keep_alive_interval,
        started,
        ended: None,
    }
}

impl eframe::App for TkmApp {
    /// One frame: drain events, run the tour, draw the bars, the active view
    /// and the dialogs, and schedule a repaint within a second so sample ages
    /// stay current.
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        platform::sync_theme(&ctx);
        self.drain_events();
        self.poll_loading();
        self.shortcuts(&ctx);
        let has_data = self.model().0.samples > 0;
        if let Some(tour) = &mut self.tour
            && let Some(tab) = tour.tick(&ctx, has_data) {
                self.settings.tab = tab;
                if tab == Tab::Processes && self.vs.procs.selected.is_none() {
                    self.vs.procs.selected = self.model().0.procs.iter().max_by_key(|p| p.cpu_percent).map(|p| p.pid);
                }
                // Show the processes of the busiest context too.
                if tab == Tab::Contexts && self.vs.contexts.selected.is_none() {
                    self.vs.contexts.selected = self.model().0.contexts.iter().max_by_key(|c| c.total_cpu_percent).map(|c| c.ctx_id);
                }
            }

        let clear = |f: egui::Frame| if platform::client_decorations() { f.fill(Color32::TRANSPARENT) } else { f };
        let style = ctx.global_style();
        if platform::client_decorations() {
            // Linux: a libadwaita-style header bar holds the toolbar and the
            // window buttons; the session strip sits below it.
            let slot = headerbar::begin(ui);
            let frame = egui::Frame::side_top_panel(&style).fill(Color32::TRANSPARENT).inner_margin(egui::Margin::symmetric(8, 0));
            let header = egui::Panel::top("top").frame(frame).exact_size(headerbar::HEIGHT).show_separator_line(false).show(ui, |ui| {
                headerbar::drag_area(ui);
                ui.add_space(((headerbar::HEIGHT - ui.spacing().interact_size.y) / 2.0).max(0.0));
                self.top_bar(ui);
            });
            headerbar::finish(ui, slot, header.response.rect);
            egui::Panel::top("strip").frame(clear(egui::Frame::side_top_panel(&style))).show(ui, |ui| {
                ui.add_space(4.0);
                self.session_strip(ui);
                ui.add_space(2.0);
            });
        } else {
            egui::Panel::top("top").show(ui, |ui| {
                if platform::unified_titlebar() {
                    // With the title bar hidden, the top bar is where the window
                    // is dragged from (and double-clicked to zoom), as in Finder.
                    headerbar::drag_area(ui);
                }
                ui.add_space(if platform::OS == platform::Os::MacOs { 6.0 } else { 4.0 });
                self.top_bar(ui);
                ui.add_space(2.0);
                self.session_strip(ui);
                ui.add_space(2.0);
            });
        }
        egui::Panel::bottom("status").frame(clear(egui::Frame::side_top_panel(&style))).show(ui, |ui| self.status_bar(ui));

        if let Some(s) = &mut self.saved {
            s.update(self.settings.window_secs, &ctx);
        }
        let mut win = self.window();
        // Picked once the tour has waited for a fair amount of data.
        if self.model().0.samples >= 150
            && self.saved.as_ref().is_none_or(|s| !s.is_building())
            && let Some(off) = self.tour_pick.take()
        {
            self.pick(win.to - off);
        }
        self.check_pick(&win);
        win.mark = self.inspect.as_ref().map(|i| i.x);
        let tab = self.settings.tab;
        let mut log_pick = None;
        let assistant_env = (tab == Tab::Assistant).then(|| self.assistant_env());
        let mut assistant_action = None;
        egui::CentralPanel::default().frame(clear(egui::Frame::central_panel(&style))).show(ui, |ui| {
            let v = match &self.saved {
                Some(s) => View { now: &s.now, hist: &s.hist, win },
                None => View { now: &self.live, hist: &self.live, win },
            };
            let v = match &self.inspect {
                Some(i) => View { now: &i.model, ..v },
                None => v,
            };
            match tab {
                Tab::Overview => overview::show(ui, &v, &mut self.vs),
                Tab::Processes => processes::show(ui, &v, &mut self.vs.procs),
                Tab::Contexts => contexts::show(ui, &v, &mut self.vs.contexts),
                Tab::Memory => memory::show(ui, &v),
                Tab::Io => io::show(ui, &v),
                Tab::Logs => {
                    let logs = match &self.saved {
                        Some(s) => &s.logs,
                        None => &self.live.logs,
                    };
                    log_pick = logs::show(ui, &v, logs, &mut self.vs.logs);
                }
                Tab::Assistant => {
                    if let Some(env) = &assistant_env {
                        assistant_action = assistant::show(ui, &mut self.vs.assistant, &mut self.settings.assistant, env);
                    }
                }
            }
        });
        if let (Some(env), Some(assistant::Action::Jump { session, times })) = (&assistant_env, assistant_action) {
            self.assistant_jump(env, session, times, &ctx);
        }
        if let Some(x) = widgets::take_plot_click(&ctx) {
            self.pick(x);
        }
        if let Some(t) = log_pick {
            self.pick_log(t);
        }

        self.connect_window(&ctx);
        self.settings_window(&ctx);
        self.sessions_window(&ctx);
        self.about_window(&ctx);
        assistant::settings_window(&ctx, &mut self.vs.assistant, &mut self.settings.assistant);
        if platform::client_decorations() {
            headerbar::resize_edges(&ctx);
        }

        // Keep "last sample N s ago" fresh without busy repainting.
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }

    /// Transparent behind the rounded corners of the Linux header bar
    /// window; eframe's default elsewhere.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if platform::client_decorations() {
            [0.0; 4]
        } else {
            visuals.panel_fill.to_normalized_gamma_f32()
        }
    }

    /// Stores [`Settings`]; eframe calls this periodically and at exit.
    ///
    /// The PostgreSQL password is left out unless the user asked to
    /// remember it.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.settings.pg_remember {
            eframe::set_value(storage, eframe::APP_KEY, &self.settings);
        } else {
            let password = std::mem::take(&mut self.settings.pg.password);
            eframe::set_value(storage, eframe::APP_KEY, &self.settings);
            self.settings.pg.password = password;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_with_the_old_sessions_tab_still_load() {
        let s: Settings = ron::from_str("(tab: Sessions, window_secs: 60)").unwrap();
        assert_eq!(s.tab, Tab::Overview);
        assert_eq!(s.window_secs, 60);
        let s: Settings = ron::from_str("(tab: Memory)").unwrap();
        assert_eq!(s.tab, Tab::Memory);
    }

    #[test]
    fn color_theme_defaults_to_native_and_round_trips() {
        let s: Settings = ron::from_str("(theme: Dark)").unwrap();
        assert_eq!(s.color_theme, ColorTheme::Native);
        let mut s = Settings::default();
        assert_eq!(s.color_theme, ColorTheme::Native);
        s.color_theme = ColorTheme::Nord;
        let back: Settings = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.color_theme, ColorTheme::Nord);
    }
}
