// SPDX-License-Identifier: GPL-3.0-or-later

//! Claude through the Anthropic Messages API, over HTTPS with streaming
//! (server-sent events), and the tool loop: TkmViewer runs every tool call
//! locally against its database and sends the results back until the model
//! answers.
//!
//! Rust has no official Anthropic SDK, so the requests are plain HTTP.
//!
//! # Requests
//! - `thinking: {type: "adaptive", display: "summarized"}` and
//!   `output_config.effort` from the settings.
//! - Prompt caching: the fixed system prompt carries a cache breakpoint and
//!   the request a top-level `cache_control`, so each turn re-reads the
//!   earlier conversation from the cache.
//! - Refusal fallbacks: for models that support it, `fallbacks: "default"`
//!   with the `server-side-fallback-2026-07-01` beta lets the API re-run a
//!   declined request on its recommended fallback model.
//!
//! # Sign-in
//! [`ClaudeAuth::ApiKey`] sends `x-api-key`. [`ClaudeAuth::ConsoleLogin`]
//! uses the Claude Console browser sign-in of the `ant` CLI: before each
//! turn TkmViewer runs `ant auth print-credentials --access-token` and sends
//! the short-lived token as `Authorization: Bearer`.
//!
//! # See also
//! - Streaming: <https://platform.claude.com/docs/en/build-with-claude/streaming>
//! - `ant` CLI: <https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart>

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use serde_json::{Value as Json, json};

use super::skills::{self, Cache};
use super::tools::{self, Context};
use super::{AssistantSettings, Block, ClaudeAuth, Event, Turn};

/// Messages API endpoint.
const URL: &str = "https://api.anthropic.com/v1/messages";
/// `anthropic-version` header.
const API_VERSION: &str = "2026-10-21";
/// Beta header for server-side refusal fallbacks.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Models that accept `fallbacks: "default"`.
const FALLBACK_MODELS: [&str; 5] = ["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"];
/// Output token cap of one response (streaming, so no HTTP timeout issue).
const MAX_TOKENS: u32 = 64_000;
/// Attempts for overloaded or rate-limited requests.
const ATTEMPTS: u32 = 4;

/// Everything a turn needs, captured on the UI thread.
pub struct TurnParams {
    /// Provider, model, effort, skills.
    pub settings: AssistantSettings,
    /// API key for [`ClaudeAuth::ApiKey`] (from the keychain or environment).
    pub api_key: Option<String>,
    /// Database the tools read, and a label for the prompt.
    pub db: crate::store::DbTarget,
    /// Scope paragraph ([`super::Scope::describe`]).
    pub scope: String,
    /// The question.
    pub question: String,
    /// Conversation so far, in Messages API format.
    pub history: Vec<Json>,
    /// Fetched skill links.
    pub skill_cache: Cache,
}

/// Starts a turn on a worker thread.
///
/// # Arguments
/// * `p` - The turn's inputs.
/// * `repaint` - Asked to repaint whenever an event is sent.
pub fn spawn_turn(p: TurnParams, repaint: egui::Context) -> Turn {
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    std::thread::Builder::new()
        .name("assistant".into())
        .spawn(move || {
            let send = |e: Event| {
                let _ = tx.send(e);
                repaint.request_repaint();
            };
            let res = run_turn(p, &c, &send);
            if let Err(e) = res {
                send(Event::Failed(if c.load(Ordering::Relaxed) { "Stopped.".into() } else { e }));
            }
        })
        .expect("spawn assistant thread");
    Turn { rx, cancel }
}

/// The token usage of a turn.
#[derive(Default)]
struct Usage {
    /// Input tokens, cached ones included.
    input: u64,
    /// Of those, read from the cache.
    cached: u64,
    /// Output tokens, thinking included.
    output: u64,
}

impl Usage {
    /// For example `45.1k in (40.2k cached), 1.3k out`.
    fn text(&self) -> String {
        let k = |n: u64| if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() };
        format!("{} in ({} cached), {} out", k(self.input), k(self.cached), k(self.output))
    }

    /// Adds a `usage` object of the API.
    fn add(&mut self, u: &Json) {
        let g = |k: &str| u.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        self.input += g("input_tokens") + g("cache_read_input_tokens") + g("cache_creation_input_tokens");
        self.cached += g("cache_read_input_tokens");
        self.output += g("output_tokens");
    }
}

/// One streamed response.
struct Response {
    /// Content blocks as the API sent them.
    content: Vec<Json>,
    /// Why the model stopped.
    stop_reason: String,
    /// Refusal details, when it refused.
    stop_details: Json,
}

/// The tool loop of one turn.
fn run_turn(p: TurnParams, cancel: &AtomicBool, send: &dyn Fn(Event)) -> Result<(), String> {
    let s = &p.settings;
    send(Event::Status("Reading skills…".into()));
    let loaded = skills::load_all(&s.skills, &p.skill_cache);
    for l in &loaded {
        if let Err(e) = &l.text {
            send(Event::Block(Block::Notice(format!("Skill {} could not be read: {e}", l.name))));
        }
    }
    let (fixed, skill_list) = skills::system_prompt(&loaded);
    let ctx = Context { db: p.db.clone(), skills: loaded };
    let auth = match s.claude_auth {
        ClaudeAuth::ApiKey => {
            let key = p.api_key.clone().filter(|k| !k.is_empty()).ok_or("No Claude API key. Add one in the assistant settings.")?;
            ("x-api-key".to_string(), key)
        }
        ClaudeAuth::ConsoleLogin => {
            send(Event::Status("Getting a Claude Console token…".into()));
            let ant = find_ant(&s.ant_path).ok_or("The ant CLI was not found. Install it or set its path in the assistant settings.")?;
            ("authorization".to_string(), format!("Bearer {}", ant_token(&ant)?))
        }
    };

    let mut messages = p.history.clone();
    messages.push(json!({"role": "user", "content": [{"type": "text", "text": format!("<context>\n{}</context>\n\n{}", p.scope, p.question)}]}));
    let mut body = json!({
        "model": s.claude_model,
        "max_tokens": MAX_TOKENS,
        "stream": true,
        "system": [
            {"type": "text", "text": fixed, "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": skill_list},
        ],
        "tools": tools::definitions(),
        "thinking": {"type": "adaptive", "display": "summarized"},
        "output_config": {"effort": s.effort},
        "cache_control": {"type": "ephemeral"},
    });
    let fallback = FALLBACK_MODELS.contains(&s.claude_model.as_str());
    if fallback {
        body["fallbacks"] = json!("default");
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_body(Some(Duration::from_secs(300)))
        .user_agent("TkmViewer")
        .build()
        .into();
    let mut usage = Usage::default();
    let mut calls = 0u32;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        body["messages"] = Json::Array(messages.clone());
        send(Event::Status("Waiting for Claude…".into()));
        let r = request(&agent, &body, &auth, fallback, cancel, send, &mut usage)?;
        match r.stop_reason.as_str() {
            "refusal" => {
                let cat = r.stop_details.get("category").and_then(|c| c.as_str()).unwrap_or("unspecified");
                return Err(format!("Claude declined this request (category: {cat}). Rephrase the question or try another model."));
            }
            "max_tokens" => {
                send(Event::Block(Block::Notice("The answer hit the output limit and was cut.".into())));
            }
            _ => {}
        }
        let content = echo_content(&r.content);
        let uses: Vec<Json> = content.iter().filter(|b| b["type"] == "tool_use").cloned().collect();
        messages.push(json!({"role": "assistant", "content": content}));
        if r.stop_reason != "tool_use" || uses.is_empty() {
            send(Event::Done { history: messages, usage: usage.text() });
            return Ok(());
        }
        let mut results = Vec::new();
        for u in &uses {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            let name = u["name"].as_str().unwrap_or("");
            let id = u["id"].clone();
            calls += 1;
            let out = if calls > s.max_tool_calls {
                tools::Output {
                    content: format!("Tool budget of {} calls for this question is used up. Answer with what you have.", s.max_tool_calls),
                    is_error: true,
                    blocks: Vec::new(),
                }
            } else {
                send(Event::Status(format!("Running {name}…")));
                let input = u.get("input").filter(|i| !i.get("__invalid_json").is_some());
                tools::run(name, input, &ctx)
            };
            for b in out.blocks {
                send(Event::Block(b));
            }
            results.push(json!({"type": "tool_result", "tool_use_id": id, "content": out.content, "is_error": out.is_error}));
        }
        // All results of one assistant message go back in one user message.
        messages.push(json!({"role": "user", "content": results}));
    }
}

/// The content of a response as it must be sent back.
///
/// After a mid-output fallback, `thinking`, `redacted_thinking` and
/// `tool_use` blocks before the last `fallback` block are left out; the
/// `fallback` block itself stays where it was. A `tool_use` whose input did
/// not parse gets an empty object (and an error result).
fn echo_content(content: &[Json]) -> Vec<Json> {
    let last_fb = content.iter().rposition(|b| b["type"] == "fallback");
    content
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            let t = b["type"].as_str().unwrap_or("");
            !(last_fb.is_some_and(|f| *i < f) && matches!(t, "thinking" | "redacted_thinking" | "tool_use"))
        })
        .map(|(_, b)| {
            let mut b = b.clone();
            if b["type"] == "tool_use" && b.get("input").and_then(|i| i.get("__invalid_json")).is_some() {
                b["input"] = json!({});
            }
            b
        })
        .collect()
}

/// Sends one request and reads its stream, retrying when the API is
/// overloaded or rate-limited.
fn request(
    agent: &ureq::Agent,
    body: &Json,
    auth: &(String, String),
    fallback: bool,
    cancel: &AtomicBool,
    send: &dyn Fn(Event),
    usage: &mut Usage,
) -> Result<Response, String> {
    let mut wait = 2u64;
    for attempt in 1..=ATTEMPTS {
        let mut req = agent
            .post(URL)
            .header("content-type", "application/json")
            .header("anthropic-version", API_VERSION)
            .header(auth.0.as_str(), auth.1.as_str());
        if fallback {
            req = req.header("anthropic-beta", FALLBACK_BETA);
        }
        let resp = req.send(body.to_string().as_str()).map_err(|e| format!("cannot reach the Claude API: {e}"))?;
        let status = resp.status().as_u16();
        if status == 200 {
            return read_stream(resp.into_body(), cancel, send, usage);
        }
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
        let text = resp.into_body().read_to_string().unwrap_or_default();
        let msg = serde_json::from_str::<Json>(&text)
            .ok()
            .and_then(|j| j["error"]["message"].as_str().map(str::to_string))
            .unwrap_or(text);
        let retry = matches!(status, 429 | 500 | 502 | 503 | 504 | 529);
        if !retry || attempt == ATTEMPTS {
            return Err(match status {
                401 => format!("Claude rejected the sign-in (401): {msg}. Sign in again or check the API key."),
                _ => format!("Claude API error {status}: {msg}"),
            });
        }
        let secs = retry_after.unwrap_or(wait).min(60);
        send(Event::Status(format!("Claude is busy ({status}); retrying in {secs} s…")));
        for _ in 0..secs * 10 {
            if cancel.load(Ordering::Relaxed) {
                return Err("Stopped.".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        wait *= 2;
    }
    unreachable!("the last attempt returns")
}

/// Reads a server-sent event stream into a [`Response`], forwarding text
/// and thinking deltas as they arrive.
fn read_stream(body: ureq::Body, cancel: &AtomicBool, send: &dyn Fn(Event), usage: &mut Usage) -> Result<Response, String> {
    let reader = BufReader::new(body.into_reader());
    let mut content: Vec<Json> = Vec::new();
    // Partial JSON of tool inputs, by block index.
    let mut partial: Vec<String> = Vec::new();
    let mut r = Response { content: Vec::new(), stop_reason: String::new(), stop_details: Json::Null };
    for line in reader.lines() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        let line = line.map_err(|e| format!("the Claude stream broke off: {e}"))?;
        let Some(data) = line.strip_prefix("data:") else { continue };
        let Ok(ev) = serde_json::from_str::<Json>(data.trim()) else { continue };
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => usage.add(&ev["message"]["usage"]),
            "content_block_start" => {
                let i = ev["index"].as_u64().unwrap_or(0) as usize;
                while content.len() <= i {
                    content.push(Json::Null);
                    partial.push(String::new());
                }
                content[i] = ev["content_block"].clone();
            }
            "content_block_delta" => {
                let i = ev["index"].as_u64().unwrap_or(0) as usize;
                let Some(b) = content.get_mut(i) else { continue };
                let d = &ev["delta"];
                match d["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or("");
                        append(b, "text", t);
                        send(Event::Text(t.to_string()));
                    }
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or("");
                        append(b, "thinking", t);
                        send(Event::Thinking(t.to_string()));
                    }
                    "signature_delta" => b["signature"] = d["signature"].clone(),
                    "input_json_delta" => partial[i].push_str(d["partial_json"].as_str().unwrap_or("")),
                    "citations_delta" => {
                        if let Some(a) = b.get_mut("citations").and_then(|c| c.as_array_mut()) {
                            a.push(d["citation"].clone());
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let i = ev["index"].as_u64().unwrap_or(0) as usize;
                if let Some(b) = content.get_mut(i)
                    && b["type"] == "tool_use"
                {
                    let raw = partial[i].trim();
                    b["input"] = if raw.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str::<Json>(raw).unwrap_or_else(|_| json!({"__invalid_json": true}))
                    };
                }
            }
            "message_delta" => {
                if let Some(s) = ev["delta"]["stop_reason"].as_str() {
                    r.stop_reason = s.to_string();
                }
                r.stop_details = ev["delta"]["stop_details"].clone();
                if let Some(o) = ev["usage"]["output_tokens"].as_u64() {
                    usage.output += o;
                }
            }
            "error" => {
                let m = ev["error"]["message"].as_str().unwrap_or("unknown error");
                return Err(format!("Claude API error: {m}"));
            }
            "message_stop" => break,
            _ => {}
        }
    }
    r.content = content.into_iter().filter(|b| !b.is_null()).collect();
    if r.stop_reason.is_empty() {
        return Err("the Claude stream ended early".into());
    }
    Ok(r)
}

/// Appends `t` to the string field `k` of a block.
fn append(b: &mut Json, k: &str, t: &str) {
    let cur = b[k].as_str().unwrap_or("").to_string();
    b[k] = Json::String(cur + t);
}

/// Finds the `ant` CLI: the configured path, else `PATH`, else the usual
/// install folders (apps started from the macOS Finder get a short `PATH`).
pub fn find_ant(configured: &str) -> Option<PathBuf> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        return p.exists().then_some(p);
    }
    let exe = if cfg!(windows) { "ant.exe" } else { "ant" };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/home/linuxbrew/.linuxbrew/bin"].map(PathBuf::from));
    if let Some(h) = dirs::home_dir() {
        dirs.push(h.join("go").join("bin"));
        dirs.push(h.join(".local").join("bin"));
    }
    dirs.into_iter().map(|d| d.join(exe)).find(|p| p.is_file() && is_anthropic_ant(p))
}

/// True unless `p` is Apache Ant, the Java build tool of the same name.
fn is_anthropic_ant(p: &Path) -> bool {
    Command::new(p)
        .args(["auth", "--help"])
        .stdin(Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// A short-lived access token of the `ant` CLI's active profile.
///
/// # Errors
/// `ant` failed, usually because nobody is signed in.
pub fn ant_token(ant: &Path) -> Result<String, String> {
    let out = Command::new(ant)
        .args(["auth", "print-credentials", "--access-token"])
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", ant.display()))?;
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || tok.is_empty() || tok.contains(char::is_whitespace) {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("Not signed in to the Claude Console ({err}). Use Sign in in the assistant settings."));
    }
    Ok(tok)
}

/// Output of `ant auth status`, for the settings window.
pub fn ant_status(ant: &Path) -> String {
    match Command::new(ant).args(["auth", "status"]).stdin(Stdio::null()).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            s.trim().to_string()
        }
        Err(e) => format!("cannot run {}: {e}", ant.display()),
    }
}

/// Starts `ant auth login` (or `logout`) in the background; its output
/// lines go to `tx`. The login opens the browser and waits for the
/// approval on a local callback port, so it needs no pasted code.
pub fn ant_auth(ant: &Path, login: bool, tx: Sender<String>, repaint: egui::Context) {
    let mut cmd = Command::new(ant);
    if login {
        cmd.args(["auth", "login", "--callback-port", "8765"]);
    } else {
        cmd.args(["auth", "logout"]);
    }
    super::stream_command(cmd, "ant", tx, repaint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_echo_drops_thinking_and_tool_use_before_the_boundary() {
        let content = vec![
            json!({"type": "thinking", "thinking": "a", "signature": "s"}),
            json!({"type": "text", "text": "partial"}),
            json!({"type": "fallback", "from": {"model": "x"}, "to": {"model": "y"}}),
            json!({"type": "thinking", "thinking": "b", "signature": "t"}),
            json!({"type": "tool_use", "id": "1", "name": "query_sql", "input": {"__invalid_json": true}}),
        ];
        let out = echo_content(&content);
        let types: Vec<&str> = out.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["text", "fallback", "thinking", "tool_use"]);
        assert_eq!(out[3]["input"], json!({}));
    }
}
