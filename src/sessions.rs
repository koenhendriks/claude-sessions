use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

const CACHE_VERSION: u32 = 6;
const PROMPT_CHARS: usize = 400;
const ALL_PROMPTS_BYTES: usize = 64 * 1024;
const CHAT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub cwd: Option<String>,
    pub custom_title: Option<String>,
    pub agent_name: Option<String>,
    pub ai_title: Option<String>,
    pub first_prompt: Option<String>,
    pub first_command: Option<String>,
    pub last_prompt: Option<String>,
    /// Every prompt typed in the session, newline separated, capped at ALL_PROMPTS_BYTES.
    pub prompts: String,
    /// Claude's text replies (no tool calls or output), newline separated, capped at CHAT_BYTES. Used by deep search.
    pub chat: String,
    pub prs: Vec<String>,
    /// Model and effort of the last main-thread assistant reply.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub continued_in: Option<String>,
    pub mtime: u64,
    pub size: u64,
}

impl Session {
    pub fn title(&self, job_name: Option<&str>) -> String {
        self.custom_title
            .as_deref()
            .or(job_name)
            .or(self.agent_name.as_deref())
            .or(self.ai_title.as_deref())
            .or(self.first_prompt.as_deref())
            .or(self.first_command.as_deref())
            .map(first_line)
            .unwrap_or_else(|| "(untitled)".into())
    }
}

/// "claude-opus-5-5" becomes "opus 5.5"; "claude-sonnet-4-20250514" becomes "sonnet 4".
pub fn short_model(id: &str) -> String {
    let rest = id.strip_prefix("claude-").unwrap_or(id);
    let mut name = Vec::new();
    let mut version = Vec::new();
    for part in rest.split('-') {
        let is_num = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
        if is_num && part.len() <= 2 {
            version.push(part);
        } else if !is_num {
            name.push(part);
        }
    }
    match (name.is_empty(), version.is_empty()) {
        (true, _) => id.to_string(),
        (false, true) => name.join(" "),
        (false, false) => format!("{} {}", name.join(" "), version.join(".")),
    }
}

#[derive(Clone, Debug)]
pub struct Job {
    pub short: String,
    pub state: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Live {
    Interactive { pid: u64 },
    Background { status: String },
}

#[derive(Serialize, Deserialize, Default)]
struct Cache {
    version: u32,
    entries: HashMap<PathBuf, Session>,
}

pub fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".claude"))
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"))
        .join("claude-sessions")
        .join("index.json")
}

/// Sessions newest first. Unchanged transcripts (same mtime and size) come from the cache.
pub fn load_sessions() -> Vec<Session> {
    let cache_file = cache_path();
    let cache: Cache = fs::read(&cache_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(|c: &Cache| c.version == CACHE_VERSION)
        .unwrap_or_default();

    let mut files = Vec::new();
    if let Ok(projects) = fs::read_dir(claude_dir().join("projects")) {
        for project in projects.flatten() {
            let Ok(entries) = fs::read_dir(project.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                // Skips leftovers like "<uuid>.orphaned-<ts>-<hash>.jsonl".
                let is_session = path
                    .file_stem()
                    .is_some_and(|s| s.len() == 36 && !s.to_string_lossy().contains('.'));
                if path.extension().is_some_and(|e| e == "jsonl")
                    && is_session
                    && let Ok(meta) = entry.metadata()
                    && meta.is_file()
                {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs());
                    files.push((path, mtime, meta.len()));
                }
            }
        }
    }

    let scanned: Vec<(PathBuf, Session)> = files
        .into_par_iter()
        .filter_map(|(path, mtime, size)| {
            if let Some(hit) = cache.entries.get(&path)
                && hit.mtime == mtime
                && hit.size == size
            {
                return Some((path, hit.clone()));
            }
            let mut s = scan_file(&path)?;
            s.mtime = mtime;
            s.size = size;
            Some((path, s))
        })
        .collect();

    let new_cache = Cache {
        version: CACHE_VERSION,
        entries: scanned.iter().cloned().collect(),
    };
    if let Some(dir) = cache_file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(&new_cache) {
        let tmp = cache_file.with_extension("json.tmp");
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(tmp, &cache_file);
        }
    }

    let mut sessions: Vec<Session> = scanned
        .into_iter()
        .map(|(_, s)| s)
        // Title-only stubs without a cwd exist but cannot be resumed.
        .filter(|s| s.cwd.is_some())
        .filter(|s| {
            s.first_prompt.is_some()
                || s.first_command.is_some()
                || s.custom_title.is_some()
                || s.ai_title.is_some()
        })
        .collect();
    sessions.sort_by_key(|s| std::cmp::Reverse(s.mtime));
    sessions
}

fn scan_file(path: &Path) -> Option<Session> {
    let id = path.file_stem()?.to_string_lossy().into_owned();
    let mut s = Session {
        id,
        ..Default::default()
    };
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = Vec::new();

    // Transcripts can be tens of MB; only metadata lines, human prompts and reply text are parsed.
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let tag = line
            .strip_prefix(b"{\"type\":\"")
            .and_then(|rest| rest.iter().position(|&c| c == b'"').map(|end| &rest[..end]));
        let field = match tag {
            Some(b"custom-title") => Some("customTitle"),
            Some(b"agent-name") => Some("agentName"),
            Some(b"ai-title") => Some("aiTitle"),
            Some(b"last-prompt") => Some("lastPrompt"),
            Some(b"pr-link") => Some("prUrl"),
            Some(b"continued-in") => Some("continuedInSessionId"),
            _ => None,
        };
        if let (Some(tag), Some(field)) = (tag, field) {
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            let Some(val) = v.get(field).and_then(Value::as_str) else {
                continue;
            };
            let val = val.to_string();
            match tag {
                b"custom-title" => s.custom_title = Some(val),
                b"agent-name" => s.agent_name = Some(val),
                b"ai-title" => s.ai_title = Some(val),
                b"last-prompt" => s.last_prompt = Some(truncate(&val, PROMPT_CHARS)),
                b"pr-link" => {
                    if !s.prs.contains(&val) {
                        s.prs.push(val);
                    }
                }
                _ => s.continued_in = Some(val),
            }
            continue;
        }

        if contains(&line, b"\"type\":\"assistant\"")
            && !contains(&line, b"\"isSidechain\":true")
            && let Some(m) = raw_str(&line, b"\"model\":\"").filter(|m| !m.starts_with('<'))
        {
            s.model = Some(m);
            s.effort = raw_str(&line, b"\"effort\":\"");
        }

        let need_cwd = s.cwd.is_none() && contains(&line, b"\"cwd\":\"");
        // Tool results are logged as user turns and make up most of the bytes; they carry tool_use_id.
        let need_prompt = s.prompts.len() < ALL_PROMPTS_BYTES
            && contains(&line, b"\"type\":\"user\"")
            && !contains(&line, b"\"tool_use_id\"");
        let need_chat = s.chat.len() < CHAT_BYTES
            && contains(&line, b"\"type\":\"assistant\"")
            && contains(&line, b"\"type\":\"text\"");
        if !need_cwd && !need_prompt && !need_chat {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if need_cwd {
            s.cwd = v.get("cwd").and_then(Value::as_str).map(String::from);
        }
        if need_prompt
            && v.get("type").and_then(Value::as_str) == Some("user")
            && let Some(text) = user_text(&v)
        {
            let prompt = if is_wrapper(&text) {
                let command = slash_command(&text);
                if s.first_command.is_none() {
                    s.first_command = command.clone();
                }
                command
            } else {
                s.first_prompt
                    .get_or_insert_with(|| truncate(&text, PROMPT_CHARS));
                Some(text)
            };
            if let Some(prompt) = prompt {
                if !s.prompts.is_empty() {
                    s.prompts.push('\n');
                }
                s.prompts.push_str(&one_line(&prompt));
            }
        }
        if need_chat
            && v.get("type").and_then(Value::as_str) == Some("assistant")
            && v.get("isSidechain").and_then(Value::as_bool) != Some(true)
            && let Some(Value::Array(blocks)) = v.get("message").and_then(|m| m.get("content"))
        {
            for text in blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
            {
                if !s.chat.is_empty() {
                    s.chat.push('\n');
                }
                s.chat.push_str(&one_line(text));
            }
        }
    }
    Some(s)
}

fn user_text(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(Value::as_bool) == Some(true)
        || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = v.get("message")?.get("content")?;
    let text = match content {
        Value::String(t) => t.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .next()?
            .to_string(),
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// "<command-name>/review</command-name>...<command-args>214</command-args>" becomes "/review 214".
fn slash_command(text: &str) -> Option<String> {
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_string())
    };
    let name = tag("command-name").filter(|n| !n.is_empty())?;
    match tag("command-args").filter(|a| !a.is_empty()) {
        Some(args) => Some(truncate(&format!("{name} {args}"), PROMPT_CHARS)),
        None => Some(name),
    }
}

// Slash commands, local command output and system reminders are logged as user turns wrapped in tags.
fn is_wrapper(t: &str) -> bool {
    let t = t.trim_start();
    t.starts_with('<') || t.starts_with("Caveat:")
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Value of a simple `"key":"value"` pair, found without parsing the line as JSON.
fn raw_str(hay: &[u8], key: &[u8]) -> Option<String> {
    let start = hay.windows(key.len()).position(|w| w == key)? + key.len();
    let len = hay[start..].iter().position(|&c| c == b'"')?;
    let val = &hay[start..start + len];
    (!val.is_empty() && !val.contains(&b'\\')).then(|| String::from_utf8_lossy(val).into_owned())
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Background jobs by session id, from `~/.claude/jobs/*/state.json`.
pub fn load_jobs() -> HashMap<String, Job> {
    let mut jobs = HashMap::new();
    let Ok(dirs) = fs::read_dir(claude_dir().join("jobs")) else {
        return jobs;
    };
    for dir in dirs.flatten() {
        let Ok(bytes) = fs::read(dir.path().join("state.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let get = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        let job = Job {
            short: get("daemonShort")
                .unwrap_or_else(|| dir.file_name().to_string_lossy().into_owned()),
            state: get("state").unwrap_or_default(),
            name: get("name"),
        };
        for key in ["sessionId", "resumeSessionId"] {
            if let Some(id) = get(key) {
                jobs.insert(id, job.clone());
            }
        }
    }
    jobs
}

/// Sessions that are currently running anywhere, by session id. Slow (spawns the CLI), so call it off the UI thread.
pub fn load_live() -> HashMap<String, Live> {
    let mut live = HashMap::new();
    let Ok(out) = Command::new("claude").args(["agents", "--json"]).output() else {
        return live;
    };
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&out.stdout) else {
        return live;
    };
    for item in items {
        let Some(id) = item.get("sessionId").and_then(Value::as_str) else {
            continue;
        };
        let entry = match item.get("kind").and_then(Value::as_str) {
            Some("background") => Live::Background {
                status: item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("running")
                    .into(),
            },
            _ => Live::Interactive {
                pid: item.get("pid").and_then(Value::as_u64).unwrap_or(0),
            },
        };
        live.insert(id.to_string(), entry);
    }
    live
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(lines: &[&str]) -> Session {
        let dir = std::env::temp_dir().join(format!(
            "claude-sessions-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("00000000-0000-4000-8000-000000000001.jsonl");
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        let s = scan_file(&path).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        s
    }

    #[test]
    fn reads_metadata_prompts_and_replies() {
        let s = scan(&[
            r#"{"type":"user","message":{"role":"user","content":"<local-command-caveat>Caveat: ignore</local-command-caveat>"},"isMeta":true,"cwd":"/srv/app"}"#,
            r#"{"parentUuid":null,"type":"user","message":{"role":"user","content":"Cart totals are off by one cent"},"cwd":"/srv/app"}"#,
            r#"{"parentUuid":"a","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"huge output"}]},"cwd":"/srv/app/sub"}"#,
            r#"{"parentUuid":"b","type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"The rounding\nhappens too early."}]},"cwd":"/srv/app"}"#,
            r#"{"parentUuid":"c","type":"user","message":{"role":"user","content":"Can we add a regression test?"},"cwd":"/srv/app"}"#,
            r#"{"type":"ai-title","aiTitle":"Old title","sessionId":"x"}"#,
            r#"{"type":"ai-title","aiTitle":"Checkout totals off by a cent","sessionId":"x"}"#,
            r#"{"type":"last-prompt","lastPrompt":"Can we add a regression test?","sessionId":"x"}"#,
            r#"{"type":"pr-link","sessionId":"x","prUrl":"https://git.example.com/pr/1"}"#,
            r#"{"type":"pr-link","sessionId":"x","prUrl":"https://git.example.com/pr/1"}"#,
            r#"{"type":"continued-in","sessionId":"x","continuedInSessionId":"next"}"#,
        ]);
        assert_eq!(s.id, "00000000-0000-4000-8000-000000000001");
        assert_eq!(
            s.cwd.as_deref(),
            Some("/srv/app"),
            "first cwd wins, later folder changes do not"
        );
        assert_eq!(
            s.first_prompt.as_deref(),
            Some("Cart totals are off by one cent")
        );
        assert_eq!(
            s.prompts,
            "Cart totals are off by one cent\nCan we add a regression test?"
        );
        assert_eq!(
            s.chat, "The rounding happens too early.",
            "only text blocks, flattened to one line"
        );
        assert_eq!(
            s.ai_title.as_deref(),
            Some("Checkout totals off by a cent"),
            "latest title wins"
        );
        assert_eq!(s.prs, ["https://git.example.com/pr/1"]);
        assert_eq!(s.continued_in.as_deref(), Some("next"));
        assert_eq!(s.title(None), "Checkout totals off by a cent");
    }

    #[test]
    fn slash_command_sessions_get_a_title() {
        let s = scan(&[
            r#"{"parentUuid":null,"type":"user","message":{"role":"user","content":"<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>214</command-args>"},"cwd":"/srv/app"}"#,
        ]);
        assert_eq!(s.first_prompt, None);
        assert_eq!(s.first_command.as_deref(), Some("/review 214"));
        assert_eq!(s.title(None), "/review 214");
    }

    #[test]
    fn title_precedence() {
        let mut s = Session {
            first_prompt: Some("first prompt\nsecond line".into()),
            ..Default::default()
        };
        assert_eq!(s.title(None), "first prompt");
        s.ai_title = Some("ai".into());
        assert_eq!(s.title(None), "ai");
        s.agent_name = Some("agent".into());
        assert_eq!(s.title(None), "agent");
        assert_eq!(s.title(Some("job")), "job");
        s.custom_title = Some("custom".into());
        assert_eq!(s.title(Some("job")), "custom", "a /rename always wins");
    }

    #[test]
    fn reads_model_and_effort_of_the_last_main_reply() {
        let s = scan(&[
            r#"{"type":"user","message":{"role":"user","content":"hi"},"cwd":"/a"}"#,
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[]},"effort":"high","cwd":"/a"}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-5-5","content":[]},"cwd":"/a"}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]},"cwd":"/a"}"#,
            r#"{"type":"assistant","message":{"model":"claude-fable-5-2","content":[]},"effort":"xhigh","cwd":"/a"}"#,
        ]);
        assert_eq!(s.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(s.effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn short_model_names() {
        assert_eq!(short_model("claude-opus-5-5"), "opus 5.5");
        assert_eq!(short_model("claude-fable-5"), "fable 5");
        assert_eq!(short_model("claude-sonnet-4-20250514"), "sonnet 4");
        assert_eq!(short_model("claude-3-5-haiku-20241022"), "haiku 3.5");
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("héllo wörld", 5), "héllo…");
        assert_eq!(truncate("short", 10), "short");
    }
}
