// SPDX-License-Identifier: GPL-3.0-or-later

//! What the assistant knows: the built-in TaskMonitor skill
//! ([`BUILTIN`], always in the system prompt) and the user's skills, Markdown
//! or text files and HTTPS links describing the target device.
//!
//! Only a user skill's name and first paragraph go into the system prompt;
//! the model reads the whole text with the `read_skill` tool when it needs
//! it, so many or long skills do not crowd every request.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The built-in skill: schema, units, TaskMonitor log formats and analysis
/// recipes.
pub const BUILTIN: &str = include_str!("taskmonitor.md");

/// Largest skill text kept, in bytes.
const MAX_SKILL_BYTES: usize = 512 * 1024;

/// A skill the user added in the assistant settings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SkillRef {
    /// Short name the model refers to it by.
    pub name: String,
    /// A file path or an `https://` URL.
    pub source: String,
    /// Offered to the model.
    pub enabled: bool,
}

impl Default for SkillRef {
    fn default() -> Self {
        Self { name: String::new(), source: String::new(), enabled: true }
    }
}

impl SkillRef {
    /// True when the source is a web link.
    pub fn is_url(&self) -> bool {
        self.source.starts_with("https://") || self.source.starts_with("http://")
    }
}

/// Texts of URL skills fetched during this run, by URL. Files are read
/// again for every turn; links are fetched once, until "Refresh".
pub type Cache = Arc<Mutex<HashMap<String, String>>>;

/// A skill with its text.
#[derive(Clone, Debug)]
pub struct Loaded {
    /// Its name.
    pub name: String,
    /// The whole text, or why it could not be read.
    pub text: Result<String, String>,
}

impl Loaded {
    /// The first paragraph (at most 300 characters), for the system prompt.
    pub fn summary(&self) -> String {
        match &self.text {
            Ok(t) => {
                let para = t
                    .split("\n\n")
                    .map(|p| p.trim().trim_start_matches('#').trim())
                    .find(|p| !p.is_empty())
                    .unwrap_or("");
                let mut s: String = para.chars().take(300).collect();
                if para.chars().count() > 300 {
                    s.push('…');
                }
                s.replace('\n', " ")
            }
            Err(e) => format!("(could not be read: {e})"),
        }
    }
}

/// Reads every enabled skill: files from disk, links from `cache` or the
/// web.
pub fn load_all(skills: &[SkillRef], cache: &Cache) -> Vec<Loaded> {
    skills
        .iter()
        .filter(|s| s.enabled && !s.source.trim().is_empty())
        .map(|s| Loaded { name: display_name(s), text: load(s, cache) })
        .collect()
}

/// The name a skill goes by: its own, or the file or link's last part.
pub fn display_name(s: &SkillRef) -> String {
    if !s.name.trim().is_empty() {
        return s.name.trim().to_string();
    }
    s.source.trim_end_matches('/').rsplit(['/', '\\']).next().unwrap_or(&s.source).to_string()
}

/// Reads one skill.
///
/// # Errors
/// A missing file, a failed download, or text that is not UTF-8.
pub fn load(s: &SkillRef, cache: &Cache) -> Result<String, String> {
    let src = s.source.trim();
    if s.is_url() {
        if let Some(t) = cache.lock().unwrap().get(src) {
            return Ok(t.clone());
        }
        let t = fetch(src)?;
        cache.lock().unwrap().insert(src.to_string(), t.clone());
        return Ok(t);
    }
    let path = expand_home(src);
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut t = String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))?;
    t.truncate(floor_char(&t, MAX_SKILL_BYTES));
    Ok(t)
}

/// Downloads a link's text (at most [`MAX_SKILL_BYTES`]).
fn fetch(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent("TkmViewer")
        .build()
        .into();
    let mut resp = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let mut t = resp
        .body_mut()
        .with_config()
        .limit(MAX_SKILL_BYTES as u64 * 4)
        .read_to_string()
        .map_err(|e| format!("{url}: {e}"))?;
    t.truncate(floor_char(&t, MAX_SKILL_BYTES));
    Ok(t)
}

/// The largest char boundary at or below `max`.
fn floor_char(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
}

/// Replaces a leading `~` with the home folder.
fn expand_home(p: &str) -> std::path::PathBuf {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    std::path::PathBuf::from(p)
}

/// The system prompt: the built-in skill, then the user's skills by name.
///
/// The built-in part never changes, so it stays in the prompt cache; the
/// skill list changes only when the user edits it.
pub fn system_prompt(user: &[Loaded]) -> (String, String) {
    let fixed = format!(
        "You are the analysis assistant inside TkmViewer, a desktop viewer for TaskMonitor recordings. \
         You answer questions about recorded Linux device sessions by querying the session database \
         with your tools and showing the evidence.\n\n{BUILTIN}"
    );
    let mut skills = String::new();
    if user.is_empty() {
        skills.push_str("The user has added no skills about the target device.");
    } else {
        skills.push_str(
            "The user added these skills about the target device and its software. \
             Read one with `read_skill` when it may matter for the question:\n",
        );
        for s in user {
            skills.push_str(&format!("- {}: {}\n", s.name, s.summary()));
        }
    }
    (fixed, skills)
}
