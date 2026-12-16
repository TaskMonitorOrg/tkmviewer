// SPDX-License-Identifier: GPL-3.0-or-later

//! Assistant tab: a chat with Claude about the recorded sessions
//! ([`crate::assistant`]), and the assistant settings window.
//!
//! - The scope bar picks what the question is about: the open session, a
//!   set of ticked sessions, or all; optionally only the chart interval.
//! - Answers stream in as Markdown. Charts, log entries and tables the model
//!   asks for are drawn natively, inline; a click on a log entry jumps the
//!   viewer to that moment (opening its session if needed).
//! - Tool calls show folded, with their SQL and what they returned.
//!
//! # See also
//! - egui_commonmark: <https://docs.rs/egui_commonmark>

use std::collections::BTreeSet;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use egui::{Color32, RichText, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use egui_extras::{Column, TableBuilder};
use egui_plot::{GridMark, HoverPosition, Legend, Line, Plot, PlotPoints};

use super::logs::{ERROR_BG, WARN_BG};
use super::widgets::{TABLE_CELL_MARGIN, color};
use crate::assistant::claude::{self, TurnParams};
use crate::assistant::skills::{self, SkillRef};
use crate::assistant::{
    AssistantSettings, Block, CLAUDE_MODELS, ChartBlock, ChatMessage, ClaudeAuth, EFFORTS, Event, LogsBlock, ProviderKind, Role, Scope,
    TableBlock, Turn, secrets,
};
use crate::sample::Times;
use crate::store::{DbTarget, SessionRow};

/// What the question is about.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeMode {
    /// The session shown in the viewer.
    #[default]
    Open,
    /// The sessions ticked in the scope bar.
    Chosen,
    /// Every session in the database.
    All,
}

/// Assistant tab state that lives while the app runs.
pub struct State {
    /// Messages shown.
    pub messages: Vec<ChatMessage>,
    /// Conversation in the provider's format, continued by the next turn.
    pub history: Vec<serde_json::Value>,
    /// Text being typed.
    pub input: String,
    /// The running turn.
    pub turn: Option<Turn>,
    /// What the turn is doing.
    pub status: String,
    /// Token use of the last turn.
    pub usage: String,
    /// Markdown cache.
    md: CommonMarkCache,
    /// Scope mode.
    pub scope: ScopeMode,
    /// Sessions ticked for [`ScopeMode::Chosen`].
    pub chosen: BTreeSet<i64>,
    /// Limit the question to the chart interval.
    pub use_interval: bool,
    /// Fetched skill links.
    pub skill_cache: skills::Cache,
    /// Assistant settings window open.
    pub show_settings: bool,
    /// API key typed in the settings window (never shown back).
    key_input: String,
    /// Result of the last keychain action.
    key_status: String,
    /// Output of `ant auth status` or of a login.
    ant_log: Vec<String>,
    /// Lines from a running `ant auth login`/`logout`.
    ant_rx: Option<Receiver<String>>,
    /// Scroll the chat to the bottom on the next frame.
    scroll_down: bool,
    /// Provider of the conversation so far.
    used: Option<ProviderKind>,
    /// The Copilot conversation (CLI and session), while it lasts.
    #[cfg(feature = "copilot")]
    copilot: Option<crate::assistant::copilot::Chat>,
    /// GitHub token typed in the settings window (never shown back).
    gh_input: String,
    /// Copilot model ids from the last status check.
    copilot_models: Arc<Mutex<Vec<String>>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            history: Vec::new(),
            input: String::new(),
            turn: None,
            status: String::new(),
            usage: String::new(),
            md: CommonMarkCache::default(),
            scope: ScopeMode::Open,
            chosen: BTreeSet::new(),
            use_interval: false,
            skill_cache: Arc::new(Mutex::new(Default::default())),
            show_settings: false,
            key_input: String::new(),
            key_status: String::new(),
            ant_log: Vec::new(),
            ant_rx: None,
            scroll_down: false,
            used: None,
            #[cfg(feature = "copilot")]
            copilot: None,
            gh_input: String::new(),
            copilot_models: Arc::default(),
        }
    }
}

impl State {
    /// Forgets the provider conversation (the shown messages stay) and ends
    /// the Copilot CLI, if one runs.
    fn end_conversation(&mut self) {
        self.history.clear();
        self.used = None;
        #[cfg(feature = "copilot")]
        {
            self.copilot = None;
        }
    }
}

/// What the rest of the app provides to the tab.
pub struct Env {
    /// The database the app reads.
    pub db: DbTarget,
    /// Sessions in the database (newest first).
    pub sessions: Vec<SessionRow>,
    /// `tkmSessions.Id` of the session shown, when it is in the database.
    pub open_session: Option<i64>,
    /// The chart interval, device epoch seconds.
    pub interval: Option<(u64, u64)>,
    /// A time picked on a chart, device epoch seconds.
    pub picked: Option<u64>,
}

/// What the tab asks the app to do.
pub enum Action {
    /// Jump to a log entry's moment, in its session.
    Jump {
        /// Session of the entry, if known.
        session: Option<i64>,
        /// The entry's times.
        times: Times,
    },
}

/// Draws the Assistant tab.
pub fn show(ui: &mut Ui, st: &mut State, set: &mut AssistantSettings, env: &Env) -> Option<Action> {
    drain(st);
    let mut action = None;
    egui::Panel::top("assistant_scope").show(ui, |ui| {
        ui.add_space(2.0);
        scope_bar(ui, st, set, env);
        ui.add_space(4.0);
    });
    egui::Panel::bottom("assistant_input").show(ui, |ui| {
        ui.add_space(6.0);
        input_box(ui, st, set, env);
        ui.add_space(4.0);
    });
    egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        ui.set_max_width(ui.available_width().min(1100.0));
        if st.messages.is_empty() {
            empty_state(ui, st);
        }
        let n = st.messages.len();
        for (i, m) in st.messages.iter().enumerate() {
            ui.push_id(i, |ui| {
                if let Some(a) = message(ui, &mut st.md, m, i + 1 == n && st.turn.is_some()) {
                    action = Some(a);
                }
            });
            ui.add_space(10.0);
        }
        if st.scroll_down {
            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
            st.scroll_down = false;
        }
    });
    action
}

/// Applies the running turn's events.
fn drain(st: &mut State) {
    let Some(turn) = &st.turn else { return };
    let mut finished = false;
    while let Ok(ev) = turn.rx.try_recv() {
        let Some(msg) = st.messages.last_mut() else { break };
        match ev {
            Event::Text(t) => match msg.blocks.last_mut() {
                Some(Block::Text(s)) => s.push_str(&t),
                _ => msg.blocks.push(Block::Text(t)),
            },
            Event::Thinking(t) => match msg.blocks.last_mut() {
                Some(Block::Thinking(s)) => s.push_str(&t),
                _ => msg.blocks.push(Block::Thinking(t)),
            },
            Event::Block(b) => msg.blocks.push(b),
            Event::Status(s) => st.status = s,
            Event::Done { history, usage } => {
                st.history = history;
                st.usage = usage;
                finished = true;
            }
            Event::Failed(e) => {
                msg.blocks.push(Block::Notice(e));
                // The question stays shown, but the next turn continues
                // from the conversation before it.
                finished = true;
            }
        }
    }
    if finished {
        st.turn = None;
        st.status.clear();
    }
}

/// First-run hints.
fn empty_state(ui: &mut Ui, st: &mut State) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Ask about the recorded sessions").heading().color(color::title()));
        ui.add_space(6.0);
        ui.label(RichText::new("The assistant queries the logs and performance tables itself and answers with charts, log excerpts and tables.").color(color::dim()));
        ui.add_space(12.0);
        for q in [
            "Were there out-of-memory kills, and which processes were affected?",
            "Which processes used the most memory, and did any of them keep growing?",
            "Summarize the errors in the logs and when they happened.",
            "Was there CPU or memory pressure? Show it over time.",
            "Which processes exited with a non-zero code or were killed by a signal?",
        ] {
            if ui.link(q).clicked() {
                st.input = q.to_string();
            }
        }
    });
}

/// Scope picker, interval switch, provider and New chat.
fn scope_bar(ui: &mut Ui, st: &mut State, set: &mut AssistantSettings, env: &Env) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Scope").color(color::dim()));
        let label = match st.scope {
            ScopeMode::Open => "Open session",
            ScopeMode::Chosen => "Chosen sessions",
            ScopeMode::All => "All sessions",
        };
        egui::ComboBox::from_id_salt("assistant_scope_mode").selected_text(label).width(130.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut st.scope, ScopeMode::Open, "Open session");
            ui.selectable_value(&mut st.scope, ScopeMode::Chosen, "Chosen sessions");
            ui.selectable_value(&mut st.scope, ScopeMode::All, "All sessions");
        });
        match st.scope {
            ScopeMode::Open => {
                let txt = match env.open_session.and_then(|id| env.sessions.iter().find(|r| r.id == id)) {
                    Some(r) => r.name.clone(),
                    None => "no recorded session is open".into(),
                };
                ui.label(RichText::new(txt).color(color::dim()));
            }
            ScopeMode::Chosen => {
                let n = st.chosen.len();
                ui.menu_button(format!("{n} session{} ▾", if n == 1 { "" } else { "s" }), |ui| {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for r in &env.sessions {
                            let mut on = st.chosen.contains(&r.id);
                            if ui.checkbox(&mut on, &r.name).changed() {
                                if on {
                                    st.chosen.insert(r.id);
                                } else {
                                    st.chosen.remove(&r.id);
                                }
                            }
                        }
                    });
                });
            }
            ScopeMode::All => {}
        }
        ui.separator();
        let tip = match env.interval {
            Some((a, b)) => format!("{} to {}", fmt_local(a as f64, true), fmt_local(b as f64, true)),
            None => "The charts show the whole session".into(),
        };
        ui.add_enabled(env.interval.is_some(), egui::Checkbox::new(&mut st.use_interval, "Only the chart interval"))
            .on_hover_text(tip)
            .on_disabled_hover_text("Open a saved session or connect, with an interval other than All");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("⚙").on_hover_text("Assistant settings: provider, sign-in, skills").clicked() {
                st.show_settings = true;
            }
            let busy = st.turn.is_some();
            if ui.add_enabled(!busy && !st.messages.is_empty(), egui::Button::new("New chat")).clicked() {
                st.messages.clear();
                st.usage.clear();
                st.end_conversation();
            }
            let who = match set.provider {
                ProviderKind::Claude => format!("{} · {}", set.claude_model, set.effort),
                ProviderKind::Copilot => {
                    let m = if set.copilot_model.trim().is_empty() { "default model" } else { set.copilot_model.trim() };
                    format!("GitHub Copilot · {m}")
                }
            };
            ui.label(RichText::new(who).color(color::dim()));
        });
    });
}

/// The prompt box with Send and Stop.
fn input_box(ui: &mut Ui, st: &mut State, set: &mut AssistantSettings, env: &Env) {
    let busy = st.turn.is_some();
    ui.horizontal(|ui| {
        if busy {
            ui.spinner();
            ui.label(RichText::new(&st.status).color(color::dim()));
        } else if !st.usage.is_empty() {
            ui.label(RichText::new(format!("Last answer: {} tokens", st.usage)).small().color(color::dim()));
        }
    });
    let mut go = false;
    ui.horizontal(|ui| {
        let w = ui.available_width() - 90.0;
        let r = ui.add(
            egui::TextEdit::multiline(&mut st.input)
                .desired_rows(2)
                .desired_width(w.max(100.0))
                .hint_text("Ask about the sessions… (Enter sends, Shift+Enter for a new line)"),
        );
        if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift) {
            // The Enter already added a newline.
            if st.input.ends_with('\n') {
                st.input.pop();
            }
            go = true;
        }
        ui.vertical(|ui| {
            if busy {
                if ui.button("Stop").clicked()
                    && let Some(t) = &st.turn
                {
                    t.stop();
                }
            } else if ui.add_enabled(!st.input.trim().is_empty(), egui::Button::new(RichText::new("Send").strong())).clicked() {
                go = true;
            }
        });
    });
    if go && !busy && !st.input.trim().is_empty() {
        send(ui.ctx(), st, set, env);
    }
}

/// Starts a turn with the typed question.
fn send(ctx: &egui::Context, st: &mut State, set: &AssistantSettings, env: &Env) {
    let question = std::mem::take(&mut st.input).trim().to_string();
    st.messages.push(ChatMessage { role: Role::User, blocks: vec![Block::Text(question.clone())] });
    st.messages.push(ChatMessage { role: Role::Assistant, blocks: Vec::new() });
    st.scroll_down = true;
    if st.used.is_some_and(|u| u != set.provider) {
        st.end_conversation();
        if let Some(m) = st.messages.last_mut() {
            m.blocks.push(Block::Notice(format!("Switched to {}; it starts without the earlier messages.", set.provider.label())));
        }
    }
    #[cfg(not(feature = "copilot"))]
    if set.provider == ProviderKind::Copilot {
        if let Some(m) = st.messages.last_mut() {
            m.blocks.push(Block::Notice("This TkmViewer was built without GitHub Copilot (feature copilot). Pick Claude in the assistant settings.".into()));
        }
        return;
    }
    let ids: Vec<i64> = match st.scope {
        ScopeMode::Open => env.open_session.into_iter().collect(),
        ScopeMode::Chosen => st.chosen.iter().copied().collect(),
        ScopeMode::All => Vec::new(),
    };
    let scope = Scope {
        sessions: ids
            .iter()
            .map(|id| {
                let d = env
                    .sessions
                    .iter()
                    .find(|r| r.id == *id)
                    .map(|r| {
                        format!(
                            "{} on {} ({}:{}), {} cores, recorded {} to {} UTC",
                            r.name,
                            r.device_name,
                            r.device_address,
                            r.device_port,
                            r.core_count,
                            crate::assistant::fmt_utc(r.start),
                            if r.end == 0 { "now or unknown".into() } else { crate::assistant::fmt_utc(r.end) }
                        )
                    })
                    .unwrap_or_default();
                (*id, d)
            })
            .collect(),
        interval: env.interval.filter(|_| st.use_interval),
        picked: env.picked,
    };
    let db_label = match &env.db {
        DbTarget::Sqlite(p) => format!("SQLite file {}", p.display()),
        DbTarget::Postgres(c) => format!("PostgreSQL database {} on {}:{}", c.dbname, c.host, c.port),
    };
    st.status = "Starting…".into();
    st.used = Some(set.provider);
    #[cfg(feature = "copilot")]
    if set.provider == ProviderKind::Copilot {
        use crate::assistant::{CopilotAuth, copilot};
        let token = match set.copilot_auth {
            CopilotAuth::Token => secrets::get(secrets::COPILOT_TOKEN).ok().flatten(),
            CopilotAuth::CliLogin => None,
        };
        if set.copilot_auth == CopilotAuth::Token && token.is_none() {
            if let Some(m) = st.messages.last_mut() {
                m.blocks.push(Block::Notice("No GitHub token is saved. Add one in the assistant settings, or sign in with the Copilot CLI.".into()));
            }
            st.status.clear();
            return;
        }
        let p = copilot::AskParams {
            settings: set.clone(),
            token,
            db: env.db.clone(),
            scope: scope.describe(&db_label),
            question,
            skill_cache: st.skill_cache.clone(),
        };
        let chat = st.copilot.get_or_insert_with(copilot::Chat::start);
        st.turn = Some(chat.ask(p, ctx.clone()));
        return;
    }
    let api_key = match set.claude_auth {
        ClaudeAuth::ApiKey => secrets::get(secrets::ANTHROPIC_KEY).ok().flatten().or_else(|| std::env::var("ANTHROPIC_API_KEY").ok()),
        ClaudeAuth::ConsoleLogin => None,
    };
    let p = TurnParams {
        settings: set.clone(),
        api_key,
        db: env.db.clone(),
        scope: scope.describe(&db_label),
        question,
        history: st.history.clone(),
        skill_cache: st.skill_cache.clone(),
    };
    st.turn = Some(claude::spawn_turn(p, ctx.clone()));
}

/// One chat message.
fn message(ui: &mut Ui, md: &mut CommonMarkCache, m: &ChatMessage, running: bool) -> Option<Action> {
    let mut action = None;
    match m.role {
        Role::User => {
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                egui::Frame::new()
                    .fill(color::accent().gamma_multiply(0.18))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width() * 0.8);
                        for b in &m.blocks {
                            if let Block::Text(t) = b {
                                ui.label(t);
                            }
                        }
                    });
            });
        }
        Role::Assistant => {
            if m.blocks.is_empty() && running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Thinking…").color(color::dim()));
                });
            }
            for (k, b) in m.blocks.iter().enumerate() {
                ui.push_id(k, |ui| match b {
                    Block::Text(t) => {
                        CommonMarkViewer::new().show(ui, md, t);
                    }
                    Block::Thinking(t) => {
                        egui::CollapsingHeader::new(RichText::new("Reasoning").color(color::dim())).show(ui, |ui| {
                            ui.label(RichText::new(t).color(color::dim()));
                        });
                    }
                    Block::Tool(n) => {
                        let head = RichText::new(format!("{} {}", if n.error { "⚠" } else { "▸" }, n.name))
                            .monospace()
                            .color(if n.error { color::yellow() } else { color::dim() });
                        egui::CollapsingHeader::new(head).show(ui, |ui| {
                            if !n.input.is_empty() {
                                ui.label(RichText::new(&n.input).monospace().small());
                                ui.add_space(4.0);
                            }
                            ui.label(RichText::new(&n.result).monospace().small().color(color::dim()));
                        });
                    }
                    Block::Chart(c) => chart(ui, c),
                    Block::Logs(l) => {
                        if let Some(a) = logs(ui, l) {
                            action = Some(a);
                        }
                    }
                    Block::Table(t) => table(ui, t),
                    Block::Notice(t) => {
                        ui.label(RichText::new(t).color(color::yellow()));
                    }
                });
            }
        }
    }
    action
}

/// Title row of a chart, logs or table block, with Copy SQL.
fn block_title(ui: &mut Ui, title: &str, sql: &str, extra: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().color(color::title()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Copy SQL").on_hover_text(sql).clicked() {
                ui.ctx().copy_text(sql.to_string());
            }
            extra(ui);
        });
    });
}

/// Local time of an epoch value, `HH:MM:SS` or with the date.
fn fmt_local(secs: f64, date: bool) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|d| d.with_timezone(&chrono::Local).format(if date { "%Y-%m-%d %H:%M:%S" } else { "%H:%M:%S" }).to_string())
        .unwrap_or_default()
}

/// A chart block: zoom and drag on, double click resets.
fn chart(ui: &mut Ui, c: &ChartBlock) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        block_title(ui, &c.title, &c.sql, |_| {});
        let epoch = c.x_epoch;
        let span = c.series.iter().flat_map(|s| s.points.iter().map(|p| p[0])).fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)));
        let long = span.1 - span.0 > 86_400.0;
        let unit = c.unit.clone();
        let unit2 = c.unit.clone();
        let xl = c.x_label.clone();
        let fx = move |x: f64| if epoch { fmt_local(x, long) } else { format!("{x}") };
        let fx2 = fx;
        let fx3 = fx;
        Plot::new("chart")
            .height(240.0)
            .legend(Legend::default().position(egui_plot::Corner::LeftTop).background_alpha(0.6))
            .x_axis_formatter(move |m: GridMark, _r| fx(m.value))
            .y_axis_formatter(move |m: GridMark, _r| super::widgets::fmt_axis_value(m.value, &unit))
            .label_formatter(move |pos: &HoverPosition<'_>| {
                Some(match pos {
                    HoverPosition::NearDataPoint { plot_name, position, .. } => {
                        format!("{plot_name}\n{}\n{} {unit2}", fx2(position.x), (position.y * 100.0).round() / 100.0)
                    }
                    HoverPosition::Elsewhere { position } => format!("{xl} {}", fx3(position.x)),
                })
            })
            .allow_scroll(false)
            .show(ui, |pui| {
                for (i, s) in c.series.iter().enumerate() {
                    pui.line(Line::new(s.name.as_str(), PlotPoints::from(s.points.clone())).color(color::series(i)).width(1.5));
                }
            });
    });
}

/// A logs block: level colours as in the Logs tab; a click jumps there.
fn logs(ui: &mut Ui, l: &LogsBlock) -> Option<Action> {
    let mut action = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        block_title(ui, &format!("{} ({} entries)", l.title, l.rows.len()), &l.sql, |ui| {
            if ui.small_button("Copy").clicked() {
                let text: Vec<String> = l
                    .rows
                    .iter()
                    .map(|r| format!("{}.{:06}  {:<7} {} [{}]  {}", fmt_local(r.system as f64, true), r.usec % 1_000_000, level(r.priority), r.app, r.pid, r.message))
                    .collect();
                ui.ctx().copy_text(text.join("\n"));
            }
        });
        let h = (l.rows.len() as f32 * 20.0 + 24.0).min(320.0);
        TableBuilder::new(ui)
            .id_salt("logs")
            .striped(true)
            .cell_margin(TABLE_CELL_MARGIN)
            .sense(egui::Sense::click())
            .max_scroll_height(h)
            .min_scrolled_height(h.min(120.0))
            .column(Column::auto())
            .column(Column::auto())
            .column(Column::auto())
            .column(Column::auto())
            .column(Column::remainder().clip(true))
            .header(20.0, |mut hr| {
                for t in ["Time", "Level", "App", "PID", "Message"] {
                    hr.col(|ui| {
                        ui.label(RichText::new(t).strong());
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, l.rows.len(), |mut row| {
                    let r = &l.rows[row.index()];
                    let bg = match r.priority {
                        0 | 1 => Some(ERROR_BG),
                        2 => Some(WARN_BG),
                        _ => None,
                    };
                    let txt = |s: String| {
                        let t = RichText::new(s).monospace();
                        if bg.is_some() { t.color(Color32::from_gray(0xf4)) } else { t }
                    };
                    let cell = |row: &mut egui_extras::TableRow, s: String, cut: bool| {
                        row.col(|ui| {
                            if let Some(c) = bg {
                                ui.painter().rect_filled(ui.max_rect().expand2(egui::vec2(7.0, 2.0)), 0.0, c);
                            }
                            // Only the message is cut; the other columns are
                            // as wide as their text.
                            let l = egui::Label::new(txt(s)).selectable(false);
                            ui.add(if cut { l.truncate() } else { l.extend() });
                        });
                    };
                    let time = if r.usec > 0 {
                        format!("{}.{:06}", fmt_local(r.system as f64, false), r.usec % 1_000_000)
                    } else {
                        fmt_local(r.system as f64, false)
                    };
                    cell(&mut row, time, false);
                    cell(&mut row, level(r.priority).into(), false);
                    cell(&mut row, r.app.clone(), false);
                    cell(&mut row, r.pid.to_string(), false);
                    cell(&mut row, r.message.clone(), true);
                    let resp = row.response();
                    let resp = resp.on_hover_text(format!("{}\n\nClick to show this moment in the other tabs", r.message));
                    if resp.clicked() {
                        action = Some(Action::Jump {
                            session: r.session,
                            times: Times { system: r.system, monotonic: r.monotonic, receive: r.receive },
                        });
                    }
                });
            });
    });
    action
}

/// Upper-case level name of a `tkmLogs.Priority`.
fn level(p: i32) -> &'static str {
    match p {
        0 => "FATAL",
        1 => "ERROR",
        2 => "WARN",
        3 => "NOTICE",
        4 => "INFO",
        5 => "DEBUG",
        _ => "VERBOSE",
    }
}

/// A table block with Copy CSV.
fn table(ui: &mut Ui, t: &TableBlock) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        block_title(ui, &format!("{} ({} rows)", t.title, t.rows.len()), &t.sql, |ui| {
            if ui.small_button("Copy CSV").clicked() {
                let esc = |s: &str| if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
                let mut out = t.columns.iter().map(|c| esc(c)).collect::<Vec<_>>().join(",");
                for r in &t.rows {
                    out.push('\n');
                    out.push_str(&r.iter().map(|c| esc(c)).collect::<Vec<_>>().join(","));
                }
                ui.ctx().copy_text(out);
            }
        });
        let h = (t.rows.len() as f32 * 20.0 + 24.0).min(320.0);
        egui::ScrollArea::horizontal().id_salt("tscroll").show(ui, |ui| {
            let mut b = TableBuilder::new(ui).id_salt("table").striped(true).cell_margin(TABLE_CELL_MARGIN).max_scroll_height(h).min_scrolled_height(h.min(120.0));
            for _ in &t.columns {
                b = b.column(Column::auto().at_most(420.0).clip(true));
            }
            b.header(20.0, |mut hr| {
                for c in &t.columns {
                    hr.col(|ui| {
                        ui.label(RichText::new(c).strong());
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, t.rows.len(), |mut row| {
                    let r = &t.rows[row.index()];
                    for c in r {
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(c).monospace()).truncate());
                        });
                    }
                });
            });
        });
    });
}

/// The assistant settings window: provider, model, sign-in and skills.
pub fn settings_window(ctx: &egui::Context, st: &mut State, set: &mut AssistantSettings) {
    if !st.show_settings {
        return;
    }
    if let Some(rx) = &st.ant_rx {
        while let Ok(l) = rx.try_recv() {
            st.ant_log.push(l);
        }
    }
    let modal = egui::Modal::new(egui::Id::unique("assistant_settings")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.heading("Assistant");
        ui.add_space(8.0);
        egui::Grid::new("assistant_grid").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
            ui.label("Provider");
            egui::ComboBox::from_id_salt("as_provider").width(240.0).selected_text(set.provider.label()).show_ui(ui, |ui| {
                for p in ProviderKind::ALL {
                    ui.selectable_value(&mut set.provider, p, p.label());
                }
            });
            ui.end_row();
            if set.provider == ProviderKind::Copilot {
                copilot_settings(ui, st, set);
                return;
            }
            ui.label("Model");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut set.claude_model).desired_width(200.0));
                ui.menu_button("▾", |ui| {
                    for m in CLAUDE_MODELS {
                        if ui.button(m).clicked() {
                            set.claude_model = m.into();
                            ui.close();
                        }
                    }
                });
            });
            ui.end_row();
            ui.label("Effort");
            egui::ComboBox::from_id_salt("as_effort").width(120.0).selected_text(&set.effort).show_ui(ui, |ui| {
                for e in EFFORTS {
                    ui.selectable_value(&mut set.effort, e.to_string(), e);
                }
            })
            .response
            .on_hover_text("How hard Claude thinks. Higher is more thorough, slower and uses more tokens.");
            ui.end_row();
            ui.label("Tool calls per question");
            ui.add(egui::DragValue::new(&mut set.max_tool_calls).range(1..=100));
            ui.end_row();
            ui.label("Sign in with");
            ui.horizontal(|ui| {
                ui.radio_value(&mut set.claude_auth, ClaudeAuth::ConsoleLogin, "Claude Console (browser)");
                ui.radio_value(&mut set.claude_auth, ClaudeAuth::ApiKey, "API key");
            });
            ui.end_row();
            match set.claude_auth {
                ClaudeAuth::ApiKey => {
                    ui.label("API key");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut st.key_input).password(true).hint_text("sk-ant-…").desired_width(240.0));
                        if ui.button("Save").clicked() {
                            st.key_status = match secrets::set(secrets::ANTHROPIC_KEY, st.key_input.trim()) {
                                Ok(()) if st.key_input.trim().is_empty() => "Key removed from the keychain".into(),
                                Ok(()) => "Saved in the keychain".into(),
                                Err(e) => format!("Keychain error: {e}"),
                            };
                            st.key_input.clear();
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    let have = secrets::get(secrets::ANTHROPIC_KEY).ok().flatten().is_some();
                    let env = std::env::var_os("ANTHROPIC_API_KEY").is_some();
                    let s = if !st.key_status.is_empty() {
                        st.key_status.clone()
                    } else if have {
                        "A key is stored in the keychain. Save an empty field to remove it.".into()
                    } else if env {
                        "Using ANTHROPIC_API_KEY from the environment.".into()
                    } else {
                        "No key yet. Create one at platform.claude.com.".into()
                    };
                    ui.label(RichText::new(s).small().color(color::dim()));
                    ui.end_row();
                }
                ClaudeAuth::ConsoleLogin => {
                    ui.label("ant CLI");
                    ui.add(egui::TextEdit::singleline(&mut set.ant_path).hint_text("found automatically").desired_width(300.0));
                    ui.end_row();
                    ui.label("");
                    let ant = claude::find_ant(&set.ant_path);
                    ui.horizontal(|ui| {
                        match &ant {
                            Some(p) => {
                                let running = st.ant_rx.is_some() && !st.ant_log.last().is_some_and(|l| l == "Done." || l.ends_with("exited with an error."));
                                if ui.add_enabled(!running, egui::Button::new("Sign in…")).on_hover_text("Runs ant auth login: approve in the browser tab that opens").clicked() {
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    st.ant_log.clear();
                                    claude::ant_auth(p, true, tx, ui.ctx().clone());
                                    st.ant_rx = Some(rx);
                                }
                                if ui.add_enabled(!running, egui::Button::new("Sign out")).clicked() {
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    st.ant_log.clear();
                                    claude::ant_auth(p, false, tx, ui.ctx().clone());
                                    st.ant_rx = Some(rx);
                                }
                                if ui.button("Status").clicked() {
                                    st.ant_rx = None;
                                    st.ant_log = claude::ant_status(p).lines().map(str::to_string).collect();
                                }
                            }
                            None => {
                                ui.label(RichText::new("ant not found. Install it (macOS: brew install anthropics/tap/ant) or set its path.").color(color::yellow()));
                            }
                        }
                    });
                    ui.end_row();
                }
            }
        });
        let console = set.provider == ProviderKind::Claude && set.claude_auth == ClaudeAuth::ConsoleLogin;
        if console {
            ui.label(
                RichText::new("The Console sign-in bills the Claude Console organization you pick in the browser; it is separate from a claude.ai plan.")
                    .small()
                    .color(color::dim()),
            );
        }
        if set.provider == ProviderKind::Copilot {
            ui.label(
                RichText::new("Copilot answers through your GitHub Copilot plan and uses its premium requests. It only gets TkmViewer's read-only database tools.")
                    .small()
                    .color(color::dim()),
            );
        }
        {
            if !st.ant_log.is_empty() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                        for l in &st.ant_log {
                            match l.split_whitespace().find(|w| w.starts_with("https://")) {
                                Some(url) => {
                                    ui.hyperlink_to(l, url);
                                }
                                None => {
                                    ui.label(RichText::new(l).monospace().small());
                                }
                            }
                        }
                    });
                });
            }
        }
        ui.add_space(8.0);
        ui.separator();
        skills_editor(ui, st, &mut set.skills);
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Done").clicked() {
                ui.close();
            }
        });
    });
    if modal.should_close() {
        st.show_settings = false;
        st.key_status.clear();
    }
}

/// The Copilot rows of the settings grid: model, effort, sign-in.
fn copilot_settings(ui: &mut Ui, st: &mut State, set: &mut AssistantSettings) {
    use crate::assistant::{COPILOT_EFFORTS, CopilotAuth};
    if cfg!(not(feature = "copilot")) {
        ui.label("");
        ui.label(RichText::new("This TkmViewer was built without GitHub Copilot (feature copilot).").color(color::yellow()));
        ui.end_row();
        return;
    }
    ui.label("Model");
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut set.copilot_model).hint_text("Copilot's default").desired_width(200.0));
        let models = st.copilot_models.lock().map(|m| m.clone()).unwrap_or_default();
        ui.menu_button("▾", |ui| {
            if models.is_empty() {
                ui.label("Press Status to list the models of your plan");
            }
            if ui.button("Copilot's default").clicked() {
                set.copilot_model.clear();
                ui.close();
            }
            for m in models {
                if ui.button(&m).clicked() {
                    set.copilot_model = m;
                    ui.close();
                }
            }
        });
    });
    ui.end_row();
    ui.label("Effort");
    let shown = |e: &str| if e.is_empty() { "model default".to_string() } else { e.to_string() };
    egui::ComboBox::from_id_salt("as_cp_effort").width(120.0).selected_text(shown(&set.copilot_effort)).show_ui(ui, |ui| {
        for e in COPILOT_EFFORTS {
            ui.selectable_value(&mut set.copilot_effort, e.to_string(), shown(e));
        }
    })
    .response
    .on_hover_text("Reasoning effort, for models that support it.");
    ui.end_row();
    ui.label("Tool calls per question");
    ui.add(egui::DragValue::new(&mut set.max_tool_calls).range(1..=100));
    ui.end_row();
    ui.label("copilot CLI");
    ui.add(egui::TextEdit::singleline(&mut set.copilot_path).hint_text("found automatically").desired_width(300.0));
    ui.end_row();
    ui.label("Sign in with");
    ui.horizontal(|ui| {
        ui.radio_value(&mut set.copilot_auth, CopilotAuth::CliLogin, "Copilot CLI sign-in (browser)");
        ui.radio_value(&mut set.copilot_auth, CopilotAuth::Token, "GitHub token");
    });
    ui.end_row();
    if set.copilot_auth == CopilotAuth::Token {
        ui.label("GitHub token");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut st.gh_input).password(true).hint_text("github_pat_…").desired_width(240.0));
            if ui.button("Save").clicked() {
                st.key_status = match secrets::set(secrets::COPILOT_TOKEN, st.gh_input.trim()) {
                    Ok(()) if st.gh_input.trim().is_empty() => "Token removed from the keychain".into(),
                    Ok(()) => "Saved in the keychain".into(),
                    Err(e) => format!("Keychain error: {e}"),
                };
                st.gh_input.clear();
            }
        });
        ui.end_row();
        ui.label("");
        let have = secrets::get(secrets::COPILOT_TOKEN).ok().flatten().is_some();
        let s = if !st.key_status.is_empty() {
            st.key_status.clone()
        } else if have {
            "A token is stored in the keychain. Save an empty field to remove it.".into()
        } else {
            "A fine-grained token with the Copilot Requests permission (classic ghp_ tokens do not work).".into()
        };
        ui.label(RichText::new(s).small().color(color::dim()));
        ui.end_row();
    }
    ui.label("");
    let found = crate::assistant::find_tool(&set.copilot_path, "copilot").is_some();
    ui.horizontal(|ui| {
        if !found {
            ui.label(RichText::new("copilot not found. Install it (npm install -g @github/copilot, or brew install --cask copilot-cli) or set its path.").color(color::yellow()));
        }
        #[cfg(feature = "copilot")]
        if found {
            use crate::assistant::copilot;
            let running = st.ant_rx.is_some() && !st.ant_log.last().is_some_and(|l| l == "Done." || l.ends_with("exited with an error."));
            if set.copilot_auth == CopilotAuth::CliLogin
                && ui
                    .add_enabled(!running, egui::Button::new("Sign in…"))
                    .on_hover_text("Runs copilot login: open the link and enter the code, or approve in the browser tab that opens")
                    .clicked()
            {
                let (tx, rx) = std::sync::mpsc::channel();
                st.ant_log.clear();
                copilot::login(set, tx, ui.ctx().clone());
                st.ant_rx = Some(rx);
            }
            if ui.add_enabled(!running, egui::Button::new("Status")).on_hover_text("Checks the sign-in and lists the models of your plan").clicked() {
                let token = match set.copilot_auth {
                    CopilotAuth::Token => secrets::get(secrets::COPILOT_TOKEN).ok().flatten(),
                    CopilotAuth::CliLogin => None,
                };
                let (tx, rx) = std::sync::mpsc::channel();
                st.ant_log.clear();
                copilot::status(set.clone(), token, tx, st.copilot_models.clone(), ui.ctx().clone());
                st.ant_rx = Some(rx);
            }
        }
    });
    ui.end_row();
}

/// The skills list: name, file or link, on/off, remove; add a file or link.
fn skills_editor(ui: &mut Ui, st: &mut State, list: &mut Vec<SkillRef>) {
    ui.label(RichText::new("Skills").strong());
    ui.label(
        RichText::new("Markdown or text files and links that describe the target device: its board, services, known issues. The built-in TaskMonitor knowledge is always included.")
            .small()
            .color(color::dim()),
    );
    let mut remove = None;
    egui::Grid::new("skills_grid").num_columns(4).spacing([8.0, 6.0]).show(ui, |ui| {
        for (i, s) in list.iter_mut().enumerate() {
            ui.checkbox(&mut s.enabled, "");
            let hint = skills::display_name(&SkillRef { name: String::new(), ..s.clone() });
            ui.add(egui::TextEdit::singleline(&mut s.name).hint_text(hint).desired_width(120.0));
            ui.add(egui::TextEdit::singleline(&mut s.source).hint_text("file path or https:// link").desired_width(300.0));
            if ui.small_button("✕").on_hover_text("Remove").clicked() {
                remove = Some(i);
            }
            ui.end_row();
        }
    });
    if let Some(i) = remove {
        list.remove(i);
    }
    ui.horizontal(|ui| {
        if ui.button("Add file…").clicked()
            && let Some(p) = rfd::FileDialog::new().add_filter("Markdown or text", &["md", "markdown", "txt"]).pick_file()
        {
            list.push(SkillRef { name: String::new(), source: p.display().to_string(), enabled: true });
        }
        if ui.button("Add link").clicked() {
            list.push(SkillRef { name: String::new(), source: "https://".into(), enabled: true });
        }
        if ui.button("Refresh links").on_hover_text("Fetch the links again on the next question").clicked() {
            st.skill_cache.lock().unwrap().clear();
        }
    });
}
