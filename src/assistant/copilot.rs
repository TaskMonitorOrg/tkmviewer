// SPDX-License-Identifier: GPL-3.0-or-later

//! GitHub Copilot through the official Copilot SDK (`copilot-sdk`) and the
//! user's installed GitHub Copilot CLI.
//!
//! TkmViewer starts `copilot --server --stdio` itself and connects the SDK
//! to its standard input and output ([`Client::from_streams`]), so the build
//! downloads no Copilot runtime. The session runs in the SDK's `Empty` mode
//! with only TkmViewer's own tools ([`tools::definitions`]): the CLI's
//! built-in shell, file and web tools are not offered, and any other
//! permission request is refused.
//!
//! # Conversation
//! Copilot keeps the conversation in its session, so a [`Chat`] keeps one
//! worker thread, with its own Tokio runtime, the CLI process and the
//! session, for as long as the chat lasts. Each question is a turn on that
//! session; dropping the [`Chat`] ends the CLI. When the model, effort,
//! sign-in or skills change, the next question starts a new session.
//!
//! # Sign-in
//! [`CopilotAuth::CliLogin`] uses the account the CLI is signed in with
//! (`copilot login`, stored in the OS keychain by the CLI).
//! [`CopilotAuth::Token`] passes a GitHub token from TkmViewer's keychain in
//! `COPILOT_SDK_AUTH_TOKEN` with `--auth-token-env`, the way the SDK does it.
//!
//! # See also
//! - Copilot SDK: <https://github.com/github/copilot-sdk>
//! - CLI sign-in: <https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli>

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use copilot_sdk::handler::{PermissionHandler, PermissionResult};
use copilot_sdk::mode::ToolSet;
use copilot_sdk::subscription::RecvErrorKind;
use copilot_sdk::tool::ToolHandler;
use copilot_sdk::types::{
    CreateSessionOptions, MessageOptions, PermissionRequestData, PermissionRequestKind, RequestId, SessionId,
    SystemMessageConfig, Tool, ToolInvocation, ToolResult, ToolResultExpanded,
};
use copilot_sdk::session::Session;
use copilot_sdk::{Client, ClientMode};
use serde_json::Value as Json;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::skills::{self, Cache};
use super::tools::{self, Context};
use super::{AssistantSettings, Block, Event, Turn};

/// Environment variable that carries a token to the CLI.
const TOKEN_ENV: &str = "COPILOT_SDK_AUTH_TOKEN";
/// Last lines of the CLI's standard error kept for error messages.
const STDERR_LINES: usize = 20;

/// Everything a question needs, captured on the UI thread.
pub struct AskParams {
    /// Model, effort, sign-in, skills.
    pub settings: AssistantSettings,
    /// GitHub token for [`super::CopilotAuth::Token`].
    pub token: Option<String>,
    /// Database the tools read.
    pub db: crate::store::DbTarget,
    /// Scope paragraph ([`super::Scope::describe`]).
    pub scope: String,
    /// The question.
    pub question: String,
    /// Fetched skill links.
    pub skill_cache: Cache,
}

/// A question handed to the chat's worker.
struct Ask {
    /// Its inputs.
    p: AskParams,
    /// Events for the UI.
    tx: Sender<Event>,
    /// Asked to repaint after each event.
    repaint: egui::Context,
    /// Set by [`Turn::stop`].
    cancel: Arc<AtomicBool>,
}

/// A Copilot conversation: a worker thread with the CLI and its session.
pub struct Chat {
    /// Questions for the worker; dropping it ends the worker and the CLI.
    tx: tokio::sync::mpsc::UnboundedSender<Ask>,
}

impl Chat {
    /// Starts the worker. The CLI itself starts with the first question.
    pub fn start() -> Chat {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("copilot".into())
            .spawn(move || match runtime() {
                Ok(rt) => rt.block_on(worker(rx)),
                Err(e) => log::error!("copilot runtime: {e}"),
            })
            .expect("spawn copilot thread");
        Chat { tx }
    }

    /// Asks a question in this conversation.
    ///
    /// # Arguments
    /// * `p` - The question and its inputs.
    /// * `repaint` - Asked to repaint whenever an event is sent.
    pub fn ask(&self, p: AskParams, repaint: egui::Context) -> Turn {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ask = Ask { p, tx: tx.clone(), repaint: repaint.clone(), cancel: cancel.clone() };
        if self.tx.send(ask).is_err() {
            let _ = tx.send(Event::Failed("The Copilot worker stopped. Start a new chat.".into()));
            repaint.request_repaint();
        }
        Turn { rx, cancel }
    }
}

/// A Tokio runtime for one worker.
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()
}

/// What the tool handler needs during a turn.
struct TurnCtx {
    /// Database and skills.
    ctx: Arc<Context>,
    /// Events for the UI.
    tx: Sender<Event>,
    /// Asked to repaint after each event.
    repaint: egui::Context,
    /// Tool calls made in this turn.
    calls: u32,
    /// Most tool calls allowed in a turn.
    max: u32,
    /// Set by [`Turn::stop`].
    cancel: Arc<AtomicBool>,
}

/// The running turn's context, shared with the tool handler.
type Shared = Arc<Mutex<Option<TurnCtx>>>;

/// The CLI and its session.
struct Live {
    /// What the session was created with; another key needs a new session.
    key: u64,
    /// SDK client on the CLI's stdio.
    client: Client,
    /// The conversation.
    session: Session,
    /// The CLI process (killed when dropped).
    _child: tokio::process::Child,
    /// Last lines of the CLI's standard error.
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl Live {
    /// Ends the session and the CLI.
    async fn close(self) {
        let _ = self.session.disconnect().await;
        let _ = self.client.stop().await;
    }

    /// The CLI's last error output, for an error message.
    fn stderr_tail(&self) -> String {
        let l = self.stderr.lock().map(|q| q.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
        if l.trim().is_empty() { String::new() } else { format!("\n\nCopilot CLI output:\n{l}") }
    }
}

/// How a turn ended badly.
struct TurnError {
    /// Shown to the user.
    msg: String,
    /// The CLI or session is unusable; start over on the next question.
    fatal: bool,
}

impl TurnError {
    /// An error that leaves the session usable.
    fn soft(msg: impl Into<String>) -> Self {
        TurnError { msg: msg.into(), fatal: false }
    }

    /// An error after which the CLI is restarted.
    fn fatal(msg: impl Into<String>) -> Self {
        TurnError { msg: msg.into(), fatal: true }
    }
}

/// The worker: answers questions one after the other on one session.
async fn worker(mut rx: tokio::sync::mpsc::UnboundedReceiver<Ask>) {
    let shared: Shared = Arc::new(Mutex::new(None));
    let mut live: Option<Live> = None;
    while let Some(ask) = rx.recv().await {
        let emit = {
            let tx = ask.tx.clone();
            let repaint = ask.repaint.clone();
            move |e: Event| {
                let _ = tx.send(e);
                repaint.request_repaint();
            }
        };
        let cancel = ask.cancel.clone();
        match turn(&mut live, &shared, ask, &emit).await {
            Ok(usage) => emit(Event::Done { history: Vec::new(), usage }),
            Err(e) => {
                if e.fatal
                    && let Some(l) = live.take()
                {
                    l.close().await;
                }
                emit(Event::Failed(if cancel.load(Ordering::Relaxed) { "Stopped.".into() } else { e.msg }));
            }
        }
        if let Ok(mut s) = shared.lock() {
            *s = None;
        }
    }
    if let Some(l) = live.take() {
        l.close().await;
    }
}

/// One question: (re)starts the session if needed, sends the question and
/// relays the session's events until it is idle.
///
/// # Returns
/// The token use, for example `12.3k in (10.1k cached), 1.2k out`.
async fn turn(live: &mut Option<Live>, shared: &Shared, ask: Ask, emit: &(dyn Fn(Event) + Sync)) -> Result<String, TurnError> {
    let Ask { p, tx, repaint, cancel } = ask;
    let s = &p.settings;
    emit(Event::Status("Reading skills…".into()));
    let loaded = tokio::task::spawn_blocking({
        let list = s.skills.clone();
        let cache = p.skill_cache.clone();
        move || skills::load_all(&list, &cache)
    })
    .await
    .map_err(|e| TurnError::soft(e.to_string()))?;
    for l in &loaded {
        if let Err(e) = &l.text {
            emit(Event::Block(Block::Notice(format!("Skill {} could not be read: {e}", l.name))));
        }
    }
    let (fixed, skill_list) = skills::system_prompt(&loaded);
    let system = format!("{fixed}\n\n{skill_list}");
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&s.copilot_path, &s.copilot_model, &s.copilot_effort, &p.token, &system).hash(&mut h);
        h.finish()
    };
    if live.as_ref().is_some_and(|l| l.key != key) {
        if let Some(l) = live.take() {
            l.close().await;
        }
        emit(Event::Block(Block::Notice(
            "The Copilot settings or skills changed, so Copilot starts a new conversation without the earlier messages.".into(),
        )));
    }
    if let Ok(mut sh) = shared.lock() {
        *sh = Some(TurnCtx {
            ctx: Arc::new(Context { db: p.db.clone(), skills: loaded }),
            tx,
            repaint,
            calls: 0,
            max: s.max_tool_calls,
            cancel: cancel.clone(),
        });
    }
    if live.is_none() {
        emit(Event::Status("Starting GitHub Copilot…".into()));
        *live = Some(start(s, p.token.as_deref(), system, key, shared.clone()).await.map_err(TurnError::fatal)?);
    }
    let l = live.as_ref().expect("live session");
    if cancel.load(Ordering::Relaxed) {
        return Err(TurnError::soft("Stopped."));
    }

    let mut sub = l.session.subscribe();
    let prompt = format!("<context>\n{}</context>\n\n{}", p.scope, p.question);
    emit(Event::Status("Waiting for Copilot…".into()));
    l.session
        .send(MessageOptions::new(prompt))
        .await
        .map_err(|e| TurnError::fatal(format!("Copilot did not take the question: {e}{}", l.stderr_tail())))?;

    let (mut input, mut cached, mut output) = (0i64, 0i64, 0i64);
    let mut aborted = false;
    // Messages whose text arrived in deltas; their final copy is not shown again.
    let mut streamed: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            r = sub.recv() => {
                let ev = match r {
                    Ok(ev) => ev,
                    Err(e) if matches!(e.kind(), RecvErrorKind::Lagged(_)) => continue,
                    Err(_) => return Err(TurnError::fatal(format!("The Copilot CLI closed the connection.{}", l.stderr_tail()))),
                };
                let d = &ev.data;
                let text = |k: &str| d.get(k).and_then(Json::as_str).unwrap_or("").to_string();
                match ev.event_type.as_str() {
                    "assistant.turn_start" => emit(Event::Status("Copilot is working…".into())),
                    "assistant.reasoning_delta" => emit(Event::Thinking(text("deltaContent"))),
                    "assistant.message_delta" => {
                        let id = text("messageId");
                        if !streamed.contains(&id) {
                            streamed.push(id);
                        }
                        emit(Event::Text(text("deltaContent")));
                    }
                    "assistant.message" => {
                        let c = text("content");
                        if !streamed.contains(&text("messageId")) && !c.is_empty() {
                            emit(Event::Text(c));
                        }
                        // Separate this message from the next one's text.
                        emit(Event::Text("\n\n".into()));
                    }
                    "assistant.usage" => {
                        let n = |k: &str| d.get(k).and_then(Json::as_i64).unwrap_or(0);
                        input += n("inputTokens");
                        cached += n("cacheReadTokens");
                        output += n("outputTokens");
                    }
                    "session.error" => {
                        let mut m = text("message");
                        if m.is_empty() {
                            m = "unknown error".into();
                        }
                        return Err(TurnError::soft(format!("Copilot reported an error: {m}")));
                    }
                    "session.idle" => {
                        if aborted || d.get("aborted").and_then(Json::as_bool) == Some(true) {
                            return Err(TurnError::soft("Stopped."));
                        }
                        break;
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if cancel.load(Ordering::Relaxed) && !aborted {
                    aborted = true;
                    emit(Event::Status("Stopping…".into()));
                    if l.session.abort().await.is_err() {
                        return Err(TurnError::fatal("Stopped."));
                    }
                }
            }
        }
    }
    let k = |n: i64| if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() };
    Ok(format!("{} in ({} cached), {} out", k(input), k(cached), k(output)))
}

/// Folder the CLI runs in: empty, so it finds no project instructions.
fn work_dir() -> PathBuf {
    let d = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("tkmviewer").join("copilot");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Starts the CLI and connects the SDK to it.
///
/// # Returns
/// The client and the CLI process, and the CLI's standard error tail.
async fn connect(
    s: &AssistantSettings,
    token: Option<&str>,
) -> Result<(Client, tokio::process::Child, Arc<Mutex<VecDeque<String>>>), String> {
    let cli = super::find_tool(&s.copilot_path, "copilot").ok_or(
        "The GitHub Copilot CLI was not found. Install it (npm install -g @github/copilot, or brew install --cask copilot-cli) or set its path in the assistant settings.",
    )?;
    let cwd = work_dir();
    let mut cmd = tokio::process::Command::new(&cli);
    cmd.args(["--server", "--stdio", "--no-auto-update"]);
    if let Some(t) = token {
        cmd.env(TOKEN_ENV, t).args(["--auth-token-env", TOKEN_ENV, "--no-auto-login"]);
    }
    cmd.current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("cannot run {}: {e}", cli.display()))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
    if let Some(err) = child.stderr.take() {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                log::debug!("copilot: {l}");
                if let Ok(mut q) = tail.lock() {
                    if q.len() == STDERR_LINES {
                        q.pop_front();
                    }
                    q.push_back(l);
                }
            }
        });
    }
    let client = Client::from_streams(ClientMode::Empty, stdout, stdin, cwd).map_err(|e| format!("Copilot SDK: {e}"))?;
    let tail_text = || tail.lock().map(|q| q.iter().cloned().collect::<Vec<_>>().join("\n")).unwrap_or_default();
    match tokio::time::timeout(Duration::from_secs(60), client.verify_protocol_version()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("The Copilot CLI did not start: {e}. Update it with copilot update.\n{}", tail_text())),
        Err(_) => return Err(format!("The Copilot CLI did not answer within a minute.\n{}", tail_text())),
    }
    Ok((client, child, tail))
}

/// Starts the CLI and a session with TkmViewer's tools.
async fn start(s: &AssistantSettings, token: Option<&str>, system: String, key: u64, shared: Shared) -> Result<Live, String> {
    let (client, child, stderr) = connect(s, token).await?;
    let auth = client.get_auth_status().await.map_err(|e| format!("Copilot sign-in status: {e}"))?;
    if !auth.is_authenticated {
        let why = auth.status_message.map(|m| format!(" ({m})")).unwrap_or_default();
        let _ = client.stop().await;
        return Err(format!("Not signed in to GitHub Copilot{why}. Use Sign in in the assistant settings, or save a GitHub token there."));
    }
    let handler: Arc<dyn ToolHandler> = Arc::new(Tools { shared });
    let defs: Vec<Tool> = tools::definitions()
        .into_iter()
        .map(|d| {
            Tool::new(d["name"].as_str().unwrap_or_default())
                .with_description(d["description"].as_str().unwrap_or_default())
                .with_parameters(d["input_schema"].clone())
                .with_skip_permission(true)
                .with_handler(handler.clone())
        })
        .collect();
    let only_ours = ToolSet::new().add_custom("*").map_err(|e| e.to_string())?.into_vec();
    let mut o = CreateSessionOptions::default()
        .with_system_message(SystemMessageConfig::new().with_mode("append").with_content(system))
        .with_permissions(|g| g.with_on_request(Arc::new(OnlyOurTools)));
    if !s.copilot_model.trim().is_empty() {
        o = o.with_model(s.copilot_model.trim());
    }
    o.client_name = Some("TkmViewer".into());
    o.enable_config_discovery = Some(false);
    o.events.streaming = Some(true);
    o.tools.definitions = Some(defs);
    o.tools.available_tools = Some(only_ours);
    if !s.copilot_effort.is_empty() {
        o.inference.reasoning_effort = Some(s.copilot_effort.clone());
    }
    let session = match client.create_session(o).await {
        Ok(x) => x,
        Err(e) => {
            let _ = client.stop().await;
            return Err(format!("Copilot could not start a session: {e}"));
        }
    };
    Ok(Live { key, client, session, _child: child, stderr })
}

/// Runs TkmViewer's tools for Copilot.
struct Tools {
    /// The running turn.
    shared: Shared,
}

#[async_trait]
impl ToolHandler for Tools {
    async fn call(&self, inv: ToolInvocation) -> Result<ToolResult, copilot_sdk::Error> {
        let fail = |m: String| Ok(ToolResult::Expanded(ToolResultExpanded::new(m, "failure")));
        let (ctx, tx, repaint) = {
            let Ok(mut g) = self.shared.lock() else { return fail("TkmViewer is busy.".into()) };
            let Some(t) = g.as_mut() else { return fail("No question is running.".into()) };
            if t.cancel.load(Ordering::Relaxed) {
                return fail("The user stopped this answer.".into());
            }
            t.calls += 1;
            if t.calls > t.max {
                return fail(format!("Tool budget of {} calls for this question is used up. Answer with what you have.", t.max));
            }
            (t.ctx.clone(), t.tx.clone(), t.repaint.clone())
        };
        let _ = tx.send(Event::Status(format!("Running {}…", inv.tool_name)));
        repaint.request_repaint();
        let name = inv.tool_name.clone();
        let args = inv.arguments;
        let out = tokio::task::spawn_blocking(move || tools::run(&name, Some(&args), &ctx))
            .await
            .unwrap_or_else(|e| tools::Output { content: format!("tool failed: {e}"), is_error: true, blocks: Vec::new() });
        for b in out.blocks {
            let _ = tx.send(Event::Block(b));
        }
        repaint.request_repaint();
        if out.is_error { fail(out.content) } else { Ok(ToolResult::Text(out.content)) }
    }
}

/// Lets TkmViewer's own tools run and refuses everything else (shell,
/// files, web, MCP).
struct OnlyOurTools;

#[async_trait]
impl PermissionHandler for OnlyOurTools {
    async fn handle(&self, _session: SessionId, _request: RequestId, data: PermissionRequestData) -> PermissionResult {
        match data.kind {
            Some(PermissionRequestKind::CustomTool) => PermissionResult::approve_once(),
            _ => PermissionResult::reject(Some("TkmViewer only allows its own read-only database tools.".to_string())),
        }
    }
}

/// Starts `copilot login` in the background; its output (a sign-in link
/// and a one-time code, or a browser tab) goes to `tx`.
pub fn login(s: &AssistantSettings, tx: Sender<String>, repaint: egui::Context) {
    match super::find_tool(&s.copilot_path, "copilot") {
        Some(cli) => {
            let mut cmd = std::process::Command::new(cli);
            cmd.arg("login").current_dir(work_dir());
            super::stream_command(cmd, "copilot", tx, repaint);
        }
        None => {
            let _ = tx.send("The GitHub Copilot CLI was not found.".into());
            repaint.request_repaint();
        }
    }
}

/// Checks the sign-in and lists the models in the background. Lines go to
/// `tx`; the model ids also go to `models`.
pub fn status(s: AssistantSettings, token: Option<String>, tx: Sender<String>, models: Arc<Mutex<Vec<String>>>, repaint: egui::Context) {
    std::thread::spawn(move || {
        let say = |l: String| {
            let _ = tx.send(l);
            repaint.request_repaint();
        };
        let rt = match runtime() {
            Ok(rt) => rt,
            Err(e) => return say(format!("cannot start: {e}")),
        };
        rt.block_on(async {
            say("Starting the Copilot CLI…".into());
            let (client, _child, _tail) = match connect(&s, token.as_deref()).await {
                Ok(c) => c,
                Err(e) => return say(e),
            };
            match client.get_auth_status().await {
                Ok(a) if a.is_authenticated => {
                    let who = a.login.unwrap_or_else(|| "?".into());
                    let how = a.auth_type.map(|t| format!(" ({t})")).unwrap_or_default();
                    let host = a.host.map(|h| format!(" on {h}")).unwrap_or_default();
                    say(format!("Signed in as {who}{how}{host}."));
                    match client.list_models().await {
                        Ok(m) => {
                            let ids: Vec<String> = m.into_iter().map(|m| m.id).collect();
                            say(format!("Models: {}", ids.join(", ")));
                            if let Ok(mut g) = models.lock() {
                                *g = ids;
                            }
                        }
                        Err(e) => say(format!("Cannot list models: {e}")),
                    }
                }
                Ok(a) => say(format!("Not signed in{}.", a.status_message.map(|m| format!(": {m}")).unwrap_or_default())),
                Err(e) => say(format!("Sign-in status: {e}")),
            }
            let _ = client.stop().await;
            say("Done.".into());
        });
    });
}
