// SPDX-License-Identifier: GPL-3.0-or-later

//! AI assistant behind the Assistant tab: a chat with Claude or GitHub
//! Copilot that reads the recorded sessions through read-only tools
//! and answers with text, charts, log excerpts and tables.
//!
//! - [`claude`]: Anthropic Messages API client and the tool loop.
//! - `copilot` (feature `copilot`): GitHub Copilot through the Copilot SDK
//!   and the user's `copilot` CLI.
//! - [`tools`]: the tools the model may call and the [`Block`]s they draw.
//! - [`skills`]: the built-in TaskMonitor skill and the user's skill files
//!   and links.
//! - [`secrets`]: API keys and tokens in the OS keychain.
//!
//! # Threads
//!
//! A Claude turn runs on its own worker thread ([`claude::spawn_turn`]); a
//! Copilot chat keeps one worker thread with the CLI and its session while
//! the conversation lasts. Both talk
//! to the UI through an [`Event`] channel, like the network client and the
//! recorder; the UI thread only drains events and draws.
//!
//! # See also
//! - Messages API: <https://platform.claude.com/docs/en/api/messages>
//! - Tool use: <https://platform.claude.com/docs/en/agents-and-tools/tool-use/overview>

pub mod claude;
#[cfg(feature = "copilot")]
pub mod copilot;
pub mod secrets;
pub mod skills;
pub mod tools;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

/// Which service answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum ProviderKind {
    /// Anthropic Messages API.
    #[default]
    Claude,
    /// GitHub Copilot, through the Copilot SDK (feature `copilot`).
    Copilot,
}

impl ProviderKind {
    /// Every provider, in the order the settings list them.
    pub const ALL: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Copilot];

    /// Name shown in the settings.
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Claude => "Claude",
            ProviderKind::Copilot => "GitHub Copilot",
        }
    }
}

/// How TkmViewer signs in to the Claude API.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum ClaudeAuth {
    /// The Claude Console browser sign-in of the `ant` CLI; a short-lived
    /// token is asked from `ant auth print-credentials --access-token`.
    #[default]
    ConsoleLogin,
    /// An API key kept in the OS keychain ([`secrets::ANTHROPIC_KEY`]), or
    /// `ANTHROPIC_API_KEY` from the environment.
    ApiKey,
}

/// How TkmViewer signs in to GitHub Copilot.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum CopilotAuth {
    /// The account the `copilot` CLI is signed in with (`copilot login`).
    #[default]
    CliLogin,
    /// A GitHub token kept in the OS keychain ([`secrets::COPILOT_TOKEN`]):
    /// a fine-grained personal access token with the "Copilot Requests"
    /// permission, or an OAuth token. Classic `ghp_` tokens do not work.
    Token,
}

/// Copilot reasoning effort levels; empty is the model's default.
pub const COPILOT_EFFORTS: [&str; 5] = ["", "low", "medium", "high", "xhigh"];

/// Models offered in the settings (any model id can be typed).
pub const CLAUDE_MODELS: [&str; 4] = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"];

/// Effort levels of the Messages API (`output_config.effort`).
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Assistant settings, stored with the app's [`crate::ui::Settings`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AssistantSettings {
    /// Which service answers.
    pub provider: ProviderKind,
    /// How to sign in to Claude.
    pub claude_auth: ClaudeAuth,
    /// Claude model id.
    pub claude_model: String,
    /// Claude effort level (one of [`EFFORTS`]).
    pub effort: String,
    /// `ant` executable; empty searches `PATH` and the usual install
    /// folders ([`claude::find_ant`]).
    pub ant_path: String,
    /// Most tool calls the model may make in one turn.
    pub max_tool_calls: u32,
    /// How to sign in to Copilot.
    pub copilot_auth: CopilotAuth,
    /// Copilot model id; empty is Copilot's default model.
    pub copilot_model: String,
    /// Copilot reasoning effort (one of [`COPILOT_EFFORTS`]).
    pub copilot_effort: String,
    /// `copilot` executable; empty searches `PATH` and the usual install
    /// folders.
    pub copilot_path: String,
    /// Skill files and links the user added.
    pub skills: Vec<skills::SkillRef>,
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            provider: ProviderKind::Claude,
            claude_auth: ClaudeAuth::ConsoleLogin,
            claude_model: CLAUDE_MODELS[0].into(),
            effort: "high".into(),
            ant_path: String::new(),
            max_tool_calls: 25,
            copilot_auth: CopilotAuth::CliLogin,
            copilot_model: String::new(),
            copilot_effort: String::new(),
            copilot_path: String::new(),
            skills: Vec::new(),
        }
    }
}

/// Who wrote a chat message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// The person using TkmViewer.
    User,
    /// The model.
    Assistant,
}

/// A series of a [`ChartBlock`].
#[derive(Clone, Debug)]
pub struct ChartSeries {
    /// Legend name.
    pub name: String,
    /// Points `[x, y]`, sorted by x.
    pub points: Vec<[f64; 2]>,
}

/// A chart the model asked for (`show_chart`).
#[derive(Clone, Debug)]
pub struct ChartBlock {
    /// Title above the chart.
    pub title: String,
    /// Unit of the y axis, may be empty.
    pub unit: String,
    /// X values are Unix epoch seconds (drawn as clock times).
    pub x_epoch: bool,
    /// Name of the x column.
    pub x_label: String,
    /// The lines.
    pub series: Vec<ChartSeries>,
    /// The query that produced it.
    pub sql: String,
}

/// One log entry of a [`LogsBlock`].
#[derive(Clone, Debug)]
pub struct LogLine {
    /// Session of the entry, when the query returned `SessionId`.
    pub session: Option<i64>,
    /// Device wall clock, epoch seconds.
    pub system: u64,
    /// Device monotonic seconds (0 when not returned).
    pub monotonic: u64,
    /// Host receive time, epoch seconds (0 when not returned).
    pub receive: u64,
    /// Microseconds of `system`, 0 when unknown.
    pub usec: u64,
    /// `tkmLogs.Priority` (0 fatal ... 6 verbose).
    pub priority: i32,
    /// Application name.
    pub app: String,
    /// Process id.
    pub pid: i64,
    /// The message.
    pub message: String,
}

/// Log entries the model asked to show (`show_logs`).
#[derive(Clone, Debug)]
pub struct LogsBlock {
    /// Title above the table.
    pub title: String,
    /// The entries.
    pub rows: Vec<LogLine>,
    /// The query that produced them.
    pub sql: String,
}

/// A result table the model asked to show (`show_table`).
#[derive(Clone, Debug)]
pub struct TableBlock {
    /// Title above the table.
    pub title: String,
    /// Column names.
    pub columns: Vec<String>,
    /// Cells as text.
    pub rows: Vec<Vec<String>>,
    /// The query that produced it.
    pub sql: String,
}

/// A tool call, shown folded in the chat.
#[derive(Clone, Debug)]
pub struct ToolNote {
    /// Tool name.
    pub name: String,
    /// The SQL or other input, for the folded detail.
    pub input: String,
    /// What the tool returned to the model (shortened).
    pub result: String,
    /// The tool failed.
    pub error: bool,
}

/// A piece of a chat message.
#[derive(Clone, Debug)]
pub enum Block {
    /// Markdown text.
    Text(String),
    /// Summarized reasoning, shown folded.
    Thinking(String),
    /// A tool call.
    Tool(ToolNote),
    /// A chart.
    Chart(ChartBlock),
    /// Log entries.
    Logs(LogsBlock),
    /// A result table.
    Table(TableBlock),
    /// An error or a note from TkmViewer itself.
    Notice(String),
}

/// One message in the chat.
#[derive(Clone, Debug)]
pub struct ChatMessage {
    /// Who wrote it.
    pub role: Role,
    /// Its pieces, in order.
    pub blocks: Vec<Block>,
}

/// What a running turn reports to the UI.
pub enum Event {
    /// More answer text.
    Text(String),
    /// More summarized reasoning.
    Thinking(String),
    /// A finished block (tool call, chart, logs, table, notice).
    Block(Block),
    /// What the turn is doing now, for the status line.
    Status(String),
    /// The turn ended; `history` is the provider conversation to continue
    /// from, `usage` a short token summary.
    Done {
        /// Conversation in the provider's own message format.
        history: Vec<serde_json::Value>,
        /// For example `12.3k in, 1.2k out`.
        usage: String,
    },
    /// The turn failed; the conversation stays as it was before the turn.
    Failed(String),
}

/// A turn running on a worker thread.
pub struct Turn {
    /// Events from the worker.
    pub rx: Receiver<Event>,
    /// Set to ask the worker to stop at the next chance.
    pub cancel: Arc<AtomicBool>,
}

impl Turn {
    /// Asks the worker to stop; it reports [`Event::Failed`] when it has.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Scope of a question: sessions and time interval the model should look at.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// Sessions, as `(id, description)`.
    pub sessions: Vec<(i64, String)>,
    /// Interval in device epoch seconds, if any.
    pub interval: Option<(u64, u64)>,
    /// A time picked on a chart, epoch seconds.
    pub picked: Option<u64>,
}

impl Scope {
    /// The scope as a short context paragraph prepended to the question.
    pub fn describe(&self, db: &str) -> String {
        let mut s = format!("Database: {db}.\n");
        if self.sessions.is_empty() {
            s.push_str("Sessions in scope: all sessions in the database.\n");
        } else {
            s.push_str("Sessions in scope:\n");
            for (id, d) in &self.sessions {
                s.push_str(&format!("- SessionId {id}: {d}\n"));
            }
        }
        if let Some((a, b)) = self.interval {
            s.push_str(&format!(
                "Time interval: SystemTime BETWEEN {a} AND {b} ({} to {} UTC).\n",
                fmt_utc(a),
                fmt_utc(b)
            ));
        }
        if let Some(t) = self.picked {
            s.push_str(&format!("Time picked on a chart: SystemTime {t} ({} UTC).\n", fmt_utc(t)));
        }
        s
    }
}

/// `YYYY-MM-DD HH:MM:SS` in UTC.
pub fn fmt_utc(t: u64) -> String {
    chrono::DateTime::from_timestamp(t as i64, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| t.to_string())
}

/// Finds a command-line tool: `configured` when set, else `PATH`, else the
/// usual install folders (Homebrew, npm and Go globals, `~/.local/bin`),
/// which a GUI app started from the Dock or a desktop menu may not have on
/// its `PATH`.
pub fn find_tool(configured: &str, name: &str) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let configured = configured.trim();
    if !configured.is_empty() {
        let p = match configured.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(configured)),
            None => PathBuf::from(configured),
        };
        return p.is_file().then_some(p);
    }
    // npm installs a .cmd launcher on Windows.
    let exes: Vec<String> = if cfg!(windows) { vec![format!("{name}.exe"), format!("{name}.cmd")] } else { vec![name.to_string()] };
    let mut dirs_: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs_.extend(["/opt/homebrew/bin", "/usr/local/bin", "/home/linuxbrew/.linuxbrew/bin"].map(PathBuf::from));
    if let Some(h) = dirs::home_dir() {
        dirs_.extend([h.join("go/bin"), h.join(".local/bin"), h.join(".npm-global/bin"), h.join(".volta/bin")]);
    }
    if cfg!(windows) && let Some(a) = std::env::var_os("APPDATA") {
        dirs_.push(PathBuf::from(a).join("npm"));
    }
    dirs_.into_iter().flat_map(|d| exes.iter().map(move |e| d.join(e))).find(|p| p.is_file())
}

/// Runs a command in the background and sends each output line (stdout
/// and stderr) to `tx`, then `Done.` or `<what> exited with an error.`.
pub fn stream_command(
    mut cmd: std::process::Command,
    what: &'static str,
    tx: std::sync::mpsc::Sender<String>,
    repaint: egui::Context,
) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    std::thread::spawn(move || {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(format!("cannot run {what}: {e}"));
                let _ = tx.send(format!("{what} exited with an error."));
                repaint.request_repaint();
                return;
            }
        };
        let err = child.stderr.take();
        let tx2 = tx.clone();
        let r2 = repaint.clone();
        let h = std::thread::spawn(move || {
            if let Some(e) = err {
                for l in BufReader::new(e).lines().map_while(Result::ok) {
                    let _ = tx2.send(l);
                    r2.request_repaint();
                }
            }
        });
        if let Some(o) = child.stdout.take() {
            for l in BufReader::new(o).lines().map_while(Result::ok) {
                let _ = tx.send(l);
                repaint.request_repaint();
            }
        }
        let _ = h.join();
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        let _ = tx.send(if ok { "Done.".into() } else { format!("{what} exited with an error.") });
        repaint.request_repaint();
    });
}
