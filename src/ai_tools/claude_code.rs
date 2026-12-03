use crate::ai_tools::models::*;
#[allow(unused_imports)]
use crate::ai_tools::models::{AgentActionsSummary, WorkCategory};
use crate::ai_tools::parser::AiToolParser;
use crate::error::{ConscienceError, Result};
use crate::interval::Interval;
use crate::project::ProjectScope;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub struct ClaudeCodeParser {
    claude_dir: PathBuf,
}

impl Default for ClaudeCodeParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeParser {
    pub fn new() -> Self {
        let claude_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".claude");
        Self { claude_dir }
    }

    /// Point the parser at a specific `.claude`-style directory instead of
    /// the user's home. Used by tests with fixture trees.
    pub fn with_dir(claude_dir: PathBuf) -> Self {
        Self { claude_dir }
    }

    fn projects_dir(&self) -> PathBuf {
        self.claude_dir.join("projects")
    }

    /// Names of the per-project directories under `~/.claude/projects` that
    /// belong to `scope`, matched exactly by Claude's own path encoding.
    pub fn matching_project_dirs(&self, scope: &ProjectScope) -> Vec<String> {
        let projects_dir = self.projects_dir();
        let entries = match fs::read_dir(&projects_dir) {
            Ok(e) => e,
            Err(_) => return Vec::new(),
        };
        entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| scope.matches_encoded_dir(name))
            .collect()
    }

    /// Recover the real filesystem path for a Claude project directory.
    ///
    /// The directory name is a lossy encoding, so the authoritative source is
    /// the `cwd` field recorded in the sessions themselves. Falls back to
    /// decoding the name when no session carries a cwd.
    pub fn project_root_for_dir(&self, dir_name: &str) -> String {
        let dir = self.projects_dir().join(dir_name);
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.extension().is_some_and(|e| e == "jsonl") {
                    continue;
                }
                if let Some(cwd) = Self::first_cwd(&path) {
                    return cwd;
                }
            }
        }
        decode_project_dir(dir_name)
    }

    fn first_cwd(path: &Path) -> Option<String> {
        let file = fs::File::open(path).ok()?;
        let reader = BufReader::new(file);
        // The cwd appears in the first few records; don't read whole files.
        for line in reader.lines().take(50).flatten() {
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if let Some(cwd) = value.get("cwd").and_then(|v| v.as_str()) {
                    return Some(cwd.to_string());
                }
            }
        }
        None
    }

    fn find_session_files(&self, scope: Option<&ProjectScope>) -> Vec<(String, PathBuf)> {
        let projects_dir = self.projects_dir();
        if !projects_dir.exists() {
            return Vec::new();
        }

        let mut sessions = Vec::new();

        let entries = match fs::read_dir(&projects_dir) {
            Ok(e) => e,
            Err(_) => return sessions,
        };

        for entry in entries.flatten() {
            let project_dir = entry.path();
            if !project_dir.is_dir() {
                continue;
            }

            let dir_name = entry.file_name().to_string_lossy().to_string();

            if let Some(s) = scope {
                if !s.matches_encoded_dir(&dir_name) {
                    continue;
                }
            }

            for file in fs::read_dir(&project_dir).into_iter().flatten().flatten() {
                let path = file.path();
                if path.extension().is_some_and(|e| e == "jsonl") {
                    let stem = path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    sessions.push((stem, path));
                }
            }
        }

        sessions
    }

    pub fn parse_session_file(&self, session_id: &str, path: &Path) -> Result<AiSession> {
        self.parse_session(session_id, path)
    }

    /// `parse_session_file` restricted to a window; `None` when the session
    /// has timestamps but no activity inside it.
    pub fn parse_session_file_within(
        &self,
        session_id: &str,
        path: &Path,
        window: Option<&Interval>,
    ) -> Result<Option<AiSession>> {
        self.parse_session_within(session_id, path, window)
    }

    /// The text of a user record, whether content is a string or blocks.
    fn prompt_text(value: &Value) -> Option<String> {
        let content = value.get("message")?.get("content")?;
        let text = match content {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| {
                    (b.get("type")?.as_str()? == "text").then(|| b.get("text")?.as_str().map(String::from))?
                })
                .collect::<Vec<_>>()
                .join(" "),
            _ => return None,
        };
        let t = text.trim();
        (!t.is_empty()).then(|| t.chars().take(300).collect())
    }

    fn is_human_prompt(value: &Value) -> bool {
        if value.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
            return false;
        }
        if value.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false) {
            return false;
        }
        match value.get("message").and_then(|m| m.get("content")).and_then(|c| c.as_str()) {
            Some(text) => {
                !text.starts_with("Caveat:") && !text.starts_with("<local-command-stdout>")
            }
            None => false,
        }
    }

    fn parse_session(&self, session_id: &str, path: &Path) -> Result<AiSession> {
        // With no window every record counts, so a session is always produced.
        Ok(self
            .parse_session_within(session_id, path, None)?
            .expect("unwindowed parse always yields a session"))
    }

    /// Parse one session, counting only records inside `window` when one is
    /// given. Returns `None` when the session has timestamped records but
    /// none inside the window: it did not happen then. A session with no
    /// timestamps at all is returned as-is so the caller can report it as
    /// undated rather than silently include or drop it.
    fn parse_session_within(
        &self,
        session_id: &str,
        path: &Path,
        window: Option<&Interval>,
    ) -> Result<Option<AiSession>> {
        let file = fs::File::open(path)
            .map_err(|e| ConscienceError::Other(anyhow::anyhow!("Failed to open {:?}: {}", path, e)))?;
        let reader = BufReader::new(file);

        let mut human_turns = 0u64;
        let mut machine_turns = 0u64;
        // Assistant turns and tokens, counted once per API response.
        let mut responses = ResponseUsage::default();
        let mut tools_used: HashMap<String, u64> = HashMap::new();
        let mut files_touched: Vec<FileTouched> = Vec::new();
        let mut files_seen: HashSet<String> = HashSet::new();
        let mut bash_commands: Vec<String> = Vec::new();
        let mut model: Option<String> = None;
        let mut project_path: Option<String> = None;
        let mut git_branch: Option<String> = None;
        let mut started_at: Option<DateTime<Utc>> = None;
        let mut ended_at: Option<DateTime<Utc>> = None;
        let mut interactions: Vec<Interaction> = Vec::new();
        let mut last_event_ts: Option<DateTime<Utc>> = None;
        let mut agent_dispatches: Vec<AgentDispatch> = Vec::new();
        let mut skill_invocations: Vec<SkillInvocation> = Vec::new();
        let mut launch = Launch::default();
        let mut dated_records = 0u64;
        let mut in_window_records = 0u64;
        let mut collector = EventCollector::new(false);

        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => continue,
            };
            if line.is_empty() {
                continue;
            }

            let value: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let msg_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");

            let dt_opt = value
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(|ts| ts.parse::<DateTime<Utc>>().ok());
            // Records outside the window are read for metadata only.
            let in_window = match (window, dt_opt) {
                (None, _) => true,
                (Some(w), Some(dt)) => w.contains(dt),
                (Some(_), None) => false,
            };
            if dt_opt.is_some() {
                dated_records += 1;
                if in_window {
                    in_window_records += 1;
                }
            }

            if let Some(dt) = dt_opt {
                if in_window {
                    if started_at.is_none() || dt < started_at.unwrap() {
                        started_at = Some(dt);
                    }
                    if ended_at.is_none() || dt > ended_at.unwrap() {
                        ended_at = Some(dt);
                    }

                    if msg_type == "user" && Self::is_human_prompt(&value) {
                        if let Some(open) = interactions.last_mut() {
                            if open.ai_until.is_none() {
                                open.ai_until = last_event_ts;
                            }
                        }
                        interactions.push(Interaction {
                            human_at: dt,
                            ai_until: None,
                            uuid: value
                                .get("uuid")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                        });
                    }

                    last_event_ts = Some(dt);
                }
            }

            // Launch metadata appears on most records; keep the first seen.
            if launch.entrypoint.is_none() {
                launch.entrypoint = value.get("entrypoint").and_then(|v| v.as_str()).map(String::from);
            }
            if launch.prompt_source.is_none() {
                launch.prompt_source = value
                    .get("promptSource")
                    .and_then(|v| v.as_str())
                    .map(String::from);
            }
            if let Some(err) = value.get("error").and_then(|v| v.as_str()) {
                launch.api_error = Some(err.to_string());
            }

            // Before the match: the assistant arm below skips sidechain
            // records, whose calls the event stream keeps.
            collector.observe(&value, dt_opt, in_window);

            match msg_type {
                "user" => {
                    if Self::is_human_prompt(&value) && launch.first_prompt.is_none() {
                        launch.first_prompt = Self::prompt_text(&value);
                    }
                    if value.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
                        // Sidechain user events are neither human nor machine
                    } else if !in_window {
                        // Outside the window: metadata only.
                    } else if Self::is_human_prompt(&value) {
                        human_turns += 1;
                    } else {
                        machine_turns += 1;
                    }
                    if project_path.is_none() {
                        project_path = value
                            .get("cwd")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                    }
                    if git_branch.is_none() {
                        git_branch = value
                            .get("gitBranch")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                    }
                }
                "assistant" => {
                    if value.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false) {
                        continue;
                    }

                    let msg = value.get("message").unwrap_or(&Value::Null);

                    // Claude Code writes `"<synthetic>"` for messages it
                    // generates locally (API errors, usage limits, refusals).
                    // No model ran, so it must not label the session.
                    if model.is_none() {
                        model = msg
                            .get("model")
                            .and_then(|v| v.as_str())
                            .filter(|m| *m != "<synthetic>")
                            .map(|s| s.to_string());
                    }

                    if !in_window {
                        continue;
                    }

                    responses.record(msg);

                    if let Some(content) = msg.get("content").and_then(|v| v.as_array()) {
                        for block in content {
                            if block.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
                                let tool_name = block
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("unknown")
                                    .to_string();

                                *tools_used.entry(tool_name.clone()).or_insert(0) += 1;

                                if tool_name == "Bash" {
                                    if let Some(cmd) = block
                                        .get("input")
                                        .and_then(|i| i.get("command"))
                                        .and_then(|c| c.as_str())
                                    {
                                        bash_commands.push(cmd.to_string());
                                    }
                                }

                                extract_file_touch(&tool_name, block, &mut files_touched, &mut files_seen);

                                if tool_name == "Agent" {
                                    let input = block.get("input").unwrap_or(&Value::Null);
                                    agent_dispatches.push(AgentDispatch {
                                        description: input.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                        agent_type: input.get("subagent_type").and_then(|v| v.as_str()).map(String::from),
                                    });
                                }

                                if tool_name == "Skill" {
                                    let input = block.get("input").unwrap_or(&Value::Null);
                                    skill_invocations.push(SkillInvocation {
                                        skill: input.get("skill").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if let Some(open) = interactions.last_mut() {
            if open.ai_until.is_none() {
                open.ai_until = last_event_ts;
            }
        }

        if window.is_some() && dated_records > 0 && in_window_records == 0 {
            return Ok(None);
        }

        let mut events = collector.events;
        let subagents = read_subagents(path, window);
        if !subagents.events.is_empty() {
            events.extend(subagents.events);
            // Subagents run inside the session, so interleave by time. The
            // sort is stable: calls with equal times keep their file order.
            events.sort_by_key(|e| e.at);
        }
        let assistant_turns = responses.count();

        Ok(Some(AiSession {
            tool: AiTool::ClaudeCode,
            session_id: session_id.to_string(),
            project_path,
            started_at,
            ended_at,
            model,
            work_categories: vec![WorkCategory::Code],
            turns: TurnCounts {
                human: human_turns,
                assistant: assistant_turns,
                machine: machine_turns,
                total: human_turns + assistant_turns,
            },
            tokens: responses.total(),
            tools_used,
            files_touched,
            bash_commands,
            agent_actions: Vec::new(),
            git_branch,
            interactions,
            agent_dispatches,
            skill_invocations,
            launch,
            events,
            subagent_usage: subagents.usage,
        }))
    }
}

impl AiToolParser for ClaudeCodeParser {
    fn tool_name(&self) -> &str {
        "Claude Code"
    }

    fn detect(&self) -> bool {
        self.projects_dir().exists()
    }

    fn data_path(&self) -> String {
        self.projects_dir().to_string_lossy().to_string()
    }

    fn parse(&self, scope: Option<&ProjectScope>) -> Result<AiUsageSummary> {
        self.parse_within(scope, None)
    }

    fn parse_within(
        &self,
        scope: Option<&ProjectScope>,
        window: Option<&Interval>,
    ) -> Result<AiUsageSummary> {
        let session_files = self.find_session_files(scope);
        let mut sessions = Vec::new();

        for (session_id, path) in &session_files {
            match self.parse_session_within(session_id, path, window) {
                Ok(Some(session)) => sessions.push(session),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("Warning: failed to parse session {}: {}", session_id, e);
                }
            }
        }

        Ok(AiUsageSummary::from_sessions(AiTool::ClaudeCode, sessions))
    }
}

/// Builds the ordered event stream for one transcript file.
///
/// A tool call and its permission decision are separate records: the call
/// is on an assistant record, the decision on the user record that returns
/// its result. They are joined through `tool_use_id`. Permission-mode
/// records carry no timestamp, so the mode is running state that applies
/// to every call after it.
///
/// Only `assistant` records yield tool calls. `api-request-blob` records
/// replay earlier calls with no `cwd`, and counting them would invent calls.
struct EventCollector {
    subagent: bool,
    mode: Option<String>,
    events: Vec<AgentEvent>,
    by_id: HashMap<String, usize>,
}

impl EventCollector {
    fn new(subagent: bool) -> Self {
        Self {
            subagent,
            mode: None,
            events: Vec::new(),
            by_id: HashMap::new(),
        }
    }

    /// Feed one record. Decisions and mode changes are applied whatever
    /// the window, so a call inside it keeps a decision logged just after.
    fn observe(&mut self, value: &Value, at: Option<DateTime<Utc>>, in_window: bool) {
        if let Some(mode) = str_field(value, "permissionMode") {
            self.mode = Some(mode);
        }
        match value.get("type").and_then(|v| v.as_str()) {
            Some("assistant") if in_window => self.tool_calls(value, at),
            Some("user") => self.decisions(value),
            Some("system") if in_window => self.refusal(value, at),
            _ => {}
        }
    }

    fn is_subagent(&self, value: &Value) -> bool {
        self.subagent
            || value
                .get("isSidechain")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
    }

    fn tool_calls(&mut self, value: &Value, at: Option<DateTime<Utc>>) {
        let subagent = self.is_subagent(value);
        let cwd = str_field(value, "cwd");
        let skill = str_field(value, "attributionSkill");
        let plugin = str_field(value, "attributionPlugin");
        let blocks = value.pointer("/message/content").and_then(|c| c.as_array());
        for block in blocks.into_iter().flatten() {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_use") {
                continue;
            }
            let tool = block
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let (kind, target) = classify_tool(tool, block.get("input").unwrap_or(&Value::Null));
            if let Some(id) = block.get("id").and_then(|v| v.as_str()) {
                self.by_id.insert(id.to_string(), self.events.len());
            }
            self.events.push(AgentEvent {
                at,
                kind,
                tool: Some(tool.to_string()),
                target,
                cwd: cwd.clone(),
                subagent,
                permission_mode: self.mode.clone(),
                decision: None,
                mcp_write: false,
                skill: skill.clone(),
                plugin: plugin.clone(),
            });
        }
    }

    fn decisions(&mut self, value: &Value) {
        let decision = value.get("permissionDecision").map(|d| PermissionDecision {
            allowed: matches!(
                d.get("decision").and_then(|v| v.as_str()),
                Some("accept" | "allow")
            ),
            source: d
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
        });
        let mcp_write = value
            .get("mcpCallNotReadOnly")
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false));
        if decision.is_none() && !mcp_write {
            return;
        }
        let blocks = value.pointer("/message/content").and_then(|c| c.as_array());
        for block in blocks.into_iter().flatten() {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                continue;
            }
            let Some(&i) = block
                .get("tool_use_id")
                .and_then(|v| v.as_str())
                .and_then(|id| self.by_id.get(id))
            else {
                continue;
            };
            if decision.is_some() {
                self.events[i].decision = decision.clone();
            }
            if mcp_write {
                self.events[i].mcp_write = true;
            }
        }
    }

    /// Keeps the category only; the explanation is the model's prose.
    fn refusal(&mut self, value: &Value, at: Option<DateTime<Utc>>) {
        let Some(category) = str_field(value, "apiRefusalCategory") else {
            return;
        };
        self.events.push(AgentEvent {
            at,
            kind: EventKind::Refusal,
            tool: None,
            target: Some(category),
            cwd: str_field(value, "cwd"),
            subagent: self.is_subagent(value),
            permission_mode: self.mode.clone(),
            decision: None,
            mcp_write: false,
            skill: None,
            plugin: None,
        });
    }
}

/// The event kind for a tool, and what it acted on. MCP inputs are left
/// out: they are message bodies, issue text and the like.
fn classify_tool(tool: &str, input: &Value) -> (EventKind, Option<String>) {
    let field = |k: &str| input.get(k).and_then(|v| v.as_str()).map(String::from);
    match tool {
        "Bash" => (EventKind::Command, field("command")),
        "Read" => (EventKind::FileRead, field("file_path")),
        "Write" => (EventKind::FileWrite, field("file_path")),
        "Edit" | "MultiEdit" => (EventKind::FileEdit, field("file_path")),
        "NotebookEdit" => (EventKind::FileEdit, field("notebook_path")),
        "Glob" | "Grep" => (EventKind::FileSearch, field("path")),
        "WebFetch" => (EventKind::WebFetch, field("url")),
        "WebSearch" => (EventKind::WebSearch, field("query")),
        "Agent" | "Task" => (EventKind::Agent, field("subagent_type")),
        "Skill" => (EventKind::Skill, field("skill")),
        t if t.starts_with("mcp__") => (EventKind::Mcp, None),
        _ => (EventKind::Other, None),
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(|v| v.as_str()).map(String::from)
}

/// Tokens and assistant turns, counted once per API response.
///
/// Claude Code writes one assistant record per content block (thinking,
/// text, each tool call), and every record of a response repeats that
/// response's full `usage`. Summing per record counted tokens about three
/// times over. Responses are keyed by `message.id`; the last record of a
/// response wins, so usage that grows while streaming counts at its final
/// value. Records without an id count on their own.
#[derive(Default)]
struct ResponseUsage {
    by_id: HashMap<String, (Option<String>, TokenUsage)>,
    without_id: Vec<(Option<String>, TokenUsage)>,
}

impl ResponseUsage {
    /// Record one assistant `message`.
    fn record(&mut self, msg: &Value) {
        let usage = msg.get("usage").unwrap_or(&Value::Null);
        let count = |k: &str| usage.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let tokens = TokenUsage {
            input: count("input_tokens"),
            output: count("output_tokens"),
            cache_creation: count("cache_creation_input_tokens"),
            cache_read: count("cache_read_input_tokens"),
        };
        // `<synthetic>` marks messages Claude Code made itself; no model ran.
        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|m| *m != "<synthetic>")
            .map(String::from);
        match msg.get("id").and_then(|v| v.as_str()) {
            Some(id) => {
                self.by_id.insert(id.to_string(), (model, tokens));
            }
            None => self.without_id.push((model, tokens)),
        }
    }

    fn responses(&self) -> impl Iterator<Item = &(Option<String>, TokenUsage)> {
        self.by_id.values().chain(self.without_id.iter())
    }

    /// Assistant turns: one per response.
    fn count(&self) -> u64 {
        (self.by_id.len() + self.without_id.len()) as u64
    }

    fn total(&self) -> TokenUsage {
        let mut total = TokenUsage::default();
        for (_, tokens) in self.responses() {
            total.add(tokens);
        }
        total
    }

    /// Usage per model; responses with no model are left out.
    fn by_model(&self) -> BTreeMap<String, TokenUsage> {
        let mut out: BTreeMap<String, TokenUsage> = BTreeMap::new();
        for (model, tokens) in self.responses() {
            if let Some(m) = model {
                out.entry(m.clone()).or_default().add(tokens);
            }
        }
        out
    }
}

/// What a session's subagents did and used.
#[derive(Default)]
struct Subagents {
    events: Vec<AgentEvent>,
    usage: Vec<SubagentUsage>,
}

/// Read this session's subagent transcripts. Claude Code writes each one
/// to `<session>/subagents/*.jsonl` beside the session file. Their calls
/// join the event stream; their tokens are kept per model for energy.
/// Turns and `tokens` still cover the main transcript alone.
fn read_subagents(session_path: &Path, window: Option<&Interval>) -> Subagents {
    let dir = session_path.with_extension("").join("subagents");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    files.sort();

    let mut out = Subagents::default();
    let mut by_model: BTreeMap<String, SubagentUsage> = BTreeMap::new();
    for file in files {
        let Ok(handle) = fs::File::open(&file) else {
            continue;
        };
        let mut collector = EventCollector::new(true);
        let mut responses = ResponseUsage::default();
        for line in BufReader::new(handle).lines().map_while(|l| l.ok()) {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let at = value
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(|ts| ts.parse::<DateTime<Utc>>().ok());
            let in_window = match (window, at) {
                (None, _) => true,
                (Some(w), Some(dt)) => w.contains(dt),
                (Some(_), None) => false,
            };
            collector.observe(&value, at, in_window);
            if in_window && value.get("type").and_then(|v| v.as_str()) == Some("assistant") {
                responses.record(value.get("message").unwrap_or(&Value::Null));
            }
        }
        out.events.extend(collector.events);
        for (model, tokens) in responses.by_model() {
            if tokens.total() == 0 {
                continue;
            }
            let entry = by_model
                .entry(model.clone())
                .or_insert_with(|| SubagentUsage {
                    model,
                    ..Default::default()
                });
            entry.runs += 1;
            entry.tokens.add(&tokens);
        }
    }
    out.usage = by_model.into_values().collect();
    out
}

fn extract_file_touch(
    tool_name: &str,
    block: &Value,
    files: &mut Vec<FileTouched>,
    seen: &mut HashSet<String>,
) {
    let input = block.get("input").unwrap_or(&Value::Null);

    let (path_key, action) = match tool_name {
        "Read" => ("file_path", FileAction::Read),
        "Write" => ("file_path", FileAction::Write),
        "Edit" => ("file_path", FileAction::Edit),
        _ => return,
    };

    if let Some(path) = input.get(path_key).and_then(|v| v.as_str()) {
        if seen.insert(path.to_string()) {
            files.push(FileTouched {
                path: path.to_string(),
                action,
            });
        }
    }
}

/// Best-effort inverse of Claude's directory encoding.
///
/// Lossy: every `-` becomes `/`, so a path that contained a dash, dot, or
/// underscore decodes wrongly. Only use as a fallback when no session in the
/// directory recorded its real `cwd`; see `project_root_for_dir`.
pub fn decode_project_dir(dir_name: &str) -> String {
    dir_name.replace('-', "/")
}
