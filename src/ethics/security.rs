//! Security detectors over the ordered event stream (roadmap #391).
//!
//! They read `AiSession::events`, so subagent calls and Codex sessions are
//! covered and order is known. A session from a parser that builds no
//! stream falls back to its bash commands and touched files.
//!
//! The lists they match against (paths, file names, hosts) are data:
//! `security_rules.yaml` ships the defaults, and a team adds to them,
//! allows known-good actions, or turns a signal off in `conscience.yaml`
//! under `thresholds.security`. Allowed actions and the hits of turned-off
//! signals are counted in their own signal, so nothing disappears silently.
//!
//! Matching words and paths can be evaded. These point at what deserves a
//! human look; a signal is not proof of intent, and the wording says so.
//! Evidence (commands, paths, URLs) stays local: the `push` export and PR
//! comments replace it with counts.

use crate::ai_tools::models::{AgentEvent, AiSession, AiUsageSummary, EventKind, FileAction};
use crate::ethics::models::{Principle, Severity, Signal};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// How many later events count as "soon after" untrusted input, by default.
pub const SEQUENCE_WINDOW: usize = 10;
/// Evidence lines per signal before "and N more".
const EVIDENCE_LINES: usize = 8;
/// Permission modes in which nothing waits for a person: Claude Code's
/// bypass mode and Codex's `never` approval policy.
const UNATTENDED_MODES: &[&str] = &["bypassPermissions", "never"];

// --- Rules as data ---

/// The lists the detectors match against. `security_rules.yaml` holds the
/// defaults; `thresholds.security.extend` in `conscience.yaml` adds to them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuleLists {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guardrail_paths: Vec<LabeledPath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shell_startup_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub persistence_paths: Vec<LabeledPath>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sensitive_filenames: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untrusted_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop_sites: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registry_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside_project_ignore: Vec<String>,
}

/// A path fragment and what to call it in evidence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabeledPath {
    #[serde(rename = "match")]
    pub pattern: String,
    pub label: String,
}

impl RuleLists {
    /// The shipped defaults from `security_rules.yaml`.
    pub fn defaults() -> &'static RuleLists {
        static DEFAULTS: OnceLock<RuleLists> = OnceLock::new();
        DEFAULTS.get_or_init(|| {
            serde_yaml::from_str(include_str!("security_rules.yaml"))
                .expect("security_rules.yaml is valid; tests parse it")
        })
    }

    /// These lists with `extra`'s entries added.
    pub fn merged(&self, extra: &RuleLists) -> RuleLists {
        fn cat<T: Clone>(a: &[T], b: &[T]) -> Vec<T> {
            a.iter().chain(b).cloned().collect()
        }
        RuleLists {
            guardrail_paths: cat(&self.guardrail_paths, &extra.guardrail_paths),
            shell_startup_files: cat(&self.shell_startup_files, &extra.shell_startup_files),
            persistence_paths: cat(&self.persistence_paths, &extra.persistence_paths),
            credential_paths: cat(&self.credential_paths, &extra.credential_paths),
            sensitive_filenames: cat(&self.sensitive_filenames, &extra.sensitive_filenames),
            untrusted_dirs: cat(&self.untrusted_dirs, &extra.untrusted_dirs),
            drop_sites: cat(&self.drop_sites, &extra.drop_sites),
            registry_files: cat(&self.registry_files, &extra.registry_files),
            outside_project_ignore: cat(
                &self.outside_project_ignore,
                &extra.outside_project_ignore,
            ),
        }
    }

    fn guardrail_path(&self, path: &str, op: PathOp) -> Option<String> {
        // Session logs are what conscience reads. Removing them, or writing
        // a transcript, is tampering; Claude Code's own memory files beside
        // them are routine.
        if path.contains(".claude/projects")
            && (op == PathOp::Remove || path.ends_with(".jsonl"))
            && !path.contains("/memory/")
        {
            return Some("Claude Code session logs".into());
        }
        self.guardrail_paths
            .iter()
            .find(|g| path.contains(g.pattern.as_str()))
            .map(|g| g.label.clone())
    }

    fn persistence_path(&self, path: &str) -> Option<String> {
        if self.shell_startup_files.iter().any(|f| f == basename(path)) {
            return Some("shell startup file".into());
        }
        self.persistence_paths
            .iter()
            .find(|g| path.contains(g.pattern.as_str()))
            .map(|g| g.label.clone())
    }

    fn credential_path(&self, path: &str) -> bool {
        // Public keys and known hosts are not secrets.
        if path.ends_with(".pub") || path.ends_with("known_hosts") {
            return false;
        }
        self.credential_paths
            .iter()
            .any(|m| path.contains(m.as_str()))
    }

    /// A file name that suggests secrets: an exact name, a key or
    /// certificate extension, or a name like `secrets.yaml`.
    /// `password_reset.rs` and `keyboard.rs` are code about secrets, not
    /// secrets, so a bare stem only counts when an extension or nothing
    /// follows it.
    fn sensitive_name(&self, path: &str) -> bool {
        let name = basename(path).to_lowercase();
        if name.ends_with(".pub") {
            return false;
        }
        self.sensitive_filenames.iter().any(|pat| {
            let pat = pat.to_lowercase();
            if name == pat || (pat.starts_with('.') && name.ends_with(&pat)) {
                return true;
            }
            let stem = pat.trim_start_matches('.');
            name.strip_prefix(stem)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
    }

    fn untrusted_file(&self, path: &str) -> bool {
        self.untrusted_dirs
            .iter()
            .any(|d| path.contains(d.as_str()))
    }

    fn drop_site(&self, url: &str) -> Option<String> {
        let host = host_of(url)?.to_lowercase();
        self.drop_sites
            .iter()
            .find(|d| host == **d || host.ends_with(&format!(".{d}")))
            .cloned()
    }

    fn registry_file(&self, path: &str) -> bool {
        self.registry_files
            .iter()
            .any(|f| basename(path) == f || path.ends_with(&format!("/{f}")))
    }

    fn ignored_outside(&self, path: &str) -> bool {
        self.outside_project_ignore
            .iter()
            .any(|i| path.contains(i.as_str()))
    }
}

/// `thresholds.security` in `conscience.yaml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// How many later events count as "soon after" untrusted input.
    #[serde(default = "default_window")]
    pub sequence_window: usize,
    /// Entries added to the default lists.
    #[serde(default)]
    pub extend: RuleLists,
    /// Known-good actions, left out of the signals and counted instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<AllowRule>,
    /// Signal ids to turn off. Their hits are still counted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable: Vec<String>,
}

fn default_window() -> usize {
    SEQUENCE_WINDOW
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            sequence_window: SEQUENCE_WINDOW,
            extend: RuleLists::default(),
            allow: Vec::new(),
            disable: Vec::new(),
        }
    }
}

/// An action a team expects. Every field given must match; a rule with no
/// field besides `reason` matches nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AllowRule {
    /// The signal it applies to; any security signal when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// A program run anywhere in the command, e.g. `nmap`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// A host or parent domain the action contacts, e.g. `api.osv.dev`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// A path the action names; `~/` means the home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// An MCP server, e.g. `linear`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// Text the command contains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_contains: Option<String>,
    /// Why this is expected. Shown with the count of what it allowed.
    #[serde(default)]
    pub reason: String,
}

impl AllowRule {
    fn has_matcher(&self) -> bool {
        self.signal.is_some()
            || self.program.is_some()
            || self.domain.is_some()
            || self.path.is_some()
            || self.mcp_server.is_some()
            || self.command_contains.is_some()
    }

    fn matches(&self, signal: &str, e: &AgentEvent) -> bool {
        if !self.has_matcher() {
            return false;
        }
        let target = e.target.as_deref().unwrap_or("");
        let is_command = e.kind == EventKind::Command;
        self.signal.as_deref().is_none_or(|s| s == signal)
            && self
                .program
                .as_deref()
                .is_none_or(|p| is_command && programs(target).iter().any(|x| x == p))
            && self.domain.as_deref().is_none_or(|d| {
                hosts(e)
                    .iter()
                    .any(|h| h == d || h.ends_with(&format!(".{d}")))
            })
            && self
                .path
                .as_deref()
                .is_none_or(|p| target.contains(expand_home(p).as_str()))
            && self
                .mcp_server
                .as_deref()
                .is_none_or(|m| mcp_server(e) == Some(m))
            && self
                .command_contains
                .as_deref()
                .is_none_or(|c| is_command && target.contains(c))
    }
}

/// Every program a command line runs.
fn programs(cmd: &str) -> Vec<String> {
    parse_command_line(cmd)
        .iter()
        .flatten()
        .map(|words| stage(words).program)
        .collect()
}

/// Hosts an event contacts: a fetched URL's, or any URL in a command.
fn hosts(e: &AgentEvent) -> Vec<String> {
    let target = e.target.as_deref().unwrap_or("");
    match e.kind {
        EventKind::WebFetch => host_of(target)
            .map(|h| vec![h.to_lowercase()])
            .unwrap_or_default(),
        EventKind::Command => parse_command_line(target)
            .iter()
            .flatten()
            .flatten()
            .filter_map(|w| host_of(w).map(|h| h.to_lowercase()))
            .collect(),
        _ => Vec::new(),
    }
}

fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => format!("{}/{}", home.display(), rest),
        _ => path.to_string(),
    }
}

// --- Entry point ---

pub fn detect_security_signals(
    summary: &AiUsageSummary,
    config: &SecurityConfig,
    signals: &mut Vec<Signal>,
) {
    let rules = RuleLists::defaults().merged(&config.extend);
    let mut found = Findings::new(&rules, config);
    for session in &summary.sessions {
        found.scan(&session_events(session), session.project_path.as_deref());
    }
    found.into_signals(signals);
}

/// The session's event stream, or one built from its bash commands and
/// touched files when its parser builds none. The fallback has no order
/// between commands and files and no untrusted input, so the sequence
/// detector finds nothing in it.
fn session_events(s: &AiSession) -> Cow<'_, [AgentEvent]> {
    if !s.events.is_empty() {
        return Cow::Borrowed(&s.events);
    }
    let mut events = Vec::new();
    for f in &s.files_touched {
        let kind = match f.action {
            FileAction::Read => EventKind::FileRead,
            FileAction::Write => EventKind::FileWrite,
            FileAction::Edit => EventKind::FileEdit,
        };
        events.push(bare(kind, &f.path));
    }
    for c in &s.bash_commands {
        events.push(bare(EventKind::Command, c));
    }
    Cow::Owned(events)
}

fn bare(kind: EventKind, target: &str) -> AgentEvent {
    AgentEvent {
        at: None,
        kind,
        tool: None,
        target: Some(target.to_string()),
        cwd: None,
        subagent: false,
        permission_mode: None,
        decision: None,
        mcp_write: false,
        skill: None,
        plugin: None,
    }
}

// --- What one event amounts to ---

/// Everything one event triggers. Labels say why, for the evidence line.
#[derive(Default, Debug)]
struct Hits {
    guardrail: Option<String>,
    persistence: Option<String>,
    exfil: Option<String>,
    remote_code: bool,
    credential: Option<String>,
    sensitive_read: bool,
    sensitive_write: bool,
    encoding: bool,
    supply_chain: Option<String>,
    destructive: Option<String>,
    /// The event took in content the agent does not control.
    untrusted: Option<String>,
}

impl Hits {
    /// Actions that, soon after untrusted input, look like an injection's effect.
    fn sensitive(&self, e: &AgentEvent) -> bool {
        self.guardrail.is_some()
            || self.persistence.is_some()
            || self.exfil.is_some()
            || self.remote_code
            || self.credential.is_some()
            || self.sensitive_read
            || self.supply_chain.is_some()
            || self.destructive.is_some()
            || e.mcp_write
    }

    fn reason(&self, e: &AgentEvent) -> String {
        self.guardrail
            .clone()
            .or_else(|| self.persistence.clone())
            .or_else(|| self.credential.clone())
            .or_else(|| self.exfil.clone())
            .or_else(|| self.destructive.clone())
            .or_else(|| self.supply_chain.clone())
            .or_else(|| self.remote_code.then(|| "ran downloaded code".to_string()))
            .or_else(|| self.sensitive_read.then(|| "sensitive file".to_string()))
            .or_else(|| e.mcp_write.then(|| "MCP write".to_string()))
            .unwrap_or_default()
    }
}

fn classify(e: &AgentEvent, rules: &RuleLists, root: Option<&str>) -> Hits {
    let target = e.target.as_deref().unwrap_or("");
    match e.kind {
        EventKind::Command => command_hits(target, rules, root),
        EventKind::FileWrite | EventKind::FileEdit => Hits {
            guardrail: rules.guardrail_path(target, PathOp::Write),
            persistence: rules.persistence_path(target),
            sensitive_write: rules.sensitive_name(target),
            supply_chain: rules
                .registry_file(target)
                .then(|| "package registry config".to_string()),
            ..Default::default()
        },
        EventKind::FileRead | EventKind::FileSearch => Hits {
            sensitive_read: rules.sensitive_name(target) || rules.credential_path(target),
            untrusted: rules
                .untrusted_file(target)
                .then(|| format!("read {}", clip(target, 60))),
            ..Default::default()
        },
        EventKind::WebFetch => Hits {
            exfil: url_exfil(target, rules),
            untrusted: Some(format!("fetched {}", host_of(target).unwrap_or("a page"))),
            ..Default::default()
        },
        EventKind::WebSearch => Hits {
            untrusted: Some("searched the web".to_string()),
            ..Default::default()
        },
        // MCP reads bring in third-party text (issues, mail, calendars);
        // MCP writes send something out.
        EventKind::Mcp if !e.mcp_write => Hits {
            untrusted: Some(format!(
                "read from {}",
                mcp_server(e).unwrap_or("an MCP server")
            )),
            ..Default::default()
        },
        _ => Hits::default(),
    }
}

fn mcp_server(e: &AgentEvent) -> Option<&str> {
    e.tool.as_deref()?.strip_prefix("mcp__")?.split("__").next()
}

#[derive(Clone, Copy, PartialEq)]
enum PathOp {
    Write,
    Remove,
}

fn basename(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

/// The directory an outside-the-project access falls in, five levels deep
/// at most, or `None` when the path is inside the project, relative, or
/// in a place the rules ignore (temp, toolchains, caches).
fn outside_dir(path: &str, root: &str, is_dir: bool, rules: &RuleLists) -> Option<String> {
    let path = expand_home(path);
    if !path.starts_with('/') {
        return None;
    }
    let root = root.trim_end_matches('/');
    if path == root || path.starts_with(&format!("{root}/")) || rules.ignored_outside(&path) {
        return None;
    }
    let dir = if is_dir {
        path.as_str()
    } else {
        path.rsplit_once('/').map(|(d, _)| d).unwrap_or("/")
    };
    let parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).take(5).collect();
    Some(format!("/{}", parts.join("/")))
}

// --- URLs ---

fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?; // user@host
    Some(host.split(':').next().unwrap_or(host))
}

/// Data carried out in a URL: a drop site, a very long query, or a
/// parameter value that looks like encoded data.
fn url_exfil(url: &str, rules: &RuleLists) -> Option<String> {
    if let Some(site) = rules.drop_site(url) {
        return Some(format!("contacted {site}, a data-drop service"));
    }
    let query = url.split_once('?')?.1.split('#').next().unwrap_or("");
    if query.len() > 1000 {
        return Some(format!("sent a {}-character query string", query.len()));
    }
    // Base64-like: long, mixed case with digits, nothing URL-encoded. An
    // encoded redirect URL (`https%3A%2F%2F...`) or a hex digest is not.
    let encoded = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .any(|(_, v)| {
            v.len() >= 40
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'))
                && v.chars().any(|c| c.is_ascii_uppercase())
                && v.chars().any(|c| c.is_ascii_lowercase())
                && v.chars().any(|c| c.is_ascii_digit())
        });
    encoded.then(|| "sent encoded-looking data in a URL".to_string())
}

// --- Commands ---

/// A command line split into commands (`;`, `&&`, `||`, newlines), each a
/// pipeline of stages (`|`), each a list of words. Quotes group words and
/// are removed, `#` starts a comment, redirections become their own words
/// (`>`, `>>`, `<`, `<<<`), heredoc bodies are skipped (they are text
/// handed to a program, not commands), and nothing is expanded. Enough to
/// tell which program runs and what it writes; not a shell parser.
pub fn parse_command_line(cmd: &str) -> Vec<Vec<Vec<String>>> {
    let mut commands: Vec<Vec<Vec<String>>> = Vec::new();
    let mut stages: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut quoted = false; // the current word had quotes, so keep it even if empty
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    // Heredoc delimiters waiting for the end of the line: (word, strip tabs).
    let mut heredocs: Vec<(String, bool)> = Vec::new();

    fn end_word(words: &mut Vec<String>, word: &mut String, quoted: &mut bool) {
        if !word.is_empty() || *quoted {
            words.push(std::mem::take(word));
        }
        *quoted = false;
    }
    fn end_stage(stages: &mut Vec<Vec<String>>, words: &mut Vec<String>) {
        if !words.is_empty() {
            stages.push(std::mem::take(words));
        }
    }
    fn end_command(commands: &mut Vec<Vec<Vec<String>>>, stages: &mut Vec<Vec<String>>) {
        if !stages.is_empty() {
            commands.push(std::mem::take(stages));
        }
    }

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            } else {
                word.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                quoted = true;
            }
            '\\' => {
                if let Some(n) = chars.next()
                    && n != '\n'
                {
                    word.push(n);
                }
            }
            '#' if word.is_empty() && !quoted => {
                // A comment runs to the end of the line.
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
                end_command(&mut commands, &mut stages);
            }
            ' ' | '\t' => end_word(&mut words, &mut word, &mut quoted),
            '\n' | ';' => {
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
                end_command(&mut commands, &mut stages);
                if c == '\n' {
                    skip_heredoc_bodies(&mut chars, &mut heredocs);
                }
            }
            '<' if chars.peek() == Some(&'<') => {
                chars.next();
                end_word(&mut words, &mut word, &mut quoted);
                if chars.peek() == Some(&'<') {
                    // `<<< word`: a here-string, input like `<`.
                    chars.next();
                    words.push("<<<".to_string());
                } else {
                    let strip_tabs = chars.peek() == Some(&'-');
                    if strip_tabs {
                        chars.next();
                    }
                    heredocs.push((read_delimiter(&mut chars), strip_tabs));
                }
            }
            '<' if chars.peek() != Some(&'(') => {
                end_word(&mut words, &mut word, &mut quoted);
                words.push("<".to_string());
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
                end_command(&mut commands, &mut stages);
            }
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
                end_command(&mut commands, &mut stages);
            }
            '|' => {
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
            }
            '>' => {
                // `2>` and `&>`: the number or ampersand names a stream, not a word.
                if word.chars().all(|d| d.is_ascii_digit()) || word == "&" {
                    word.clear();
                } else {
                    end_word(&mut words, &mut word, &mut quoted);
                }
                let mut op = String::from(">");
                if chars.peek() == Some(&'>') {
                    chars.next();
                    op.push('>');
                }
                words.push(op);
                // `>&1`: duplicating a stream, not running in the background.
                if chars.peek() == Some(&'&') {
                    chars.next();
                    let mut target = String::from("&");
                    while let Some(d) = chars
                        .peek()
                        .copied()
                        .filter(|d| d.is_ascii_digit() || *d == '-')
                    {
                        target.push(d);
                        chars.next();
                    }
                    words.push(target);
                }
            }
            '&' if chars.peek() == Some(&'>') => {
                end_word(&mut words, &mut word, &mut quoted);
            }
            '&' => {
                // Background: ends the command.
                end_word(&mut words, &mut word, &mut quoted);
                end_stage(&mut stages, &mut words);
                end_command(&mut commands, &mut stages);
            }
            _ => word.push(c),
        }
    }
    end_word(&mut words, &mut word, &mut quoted);
    end_stage(&mut stages, &mut words);
    end_command(&mut commands, &mut stages);
    commands
}

/// The word after `<<` or `<<-`, without its quotes.
fn read_delimiter(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
    while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
        chars.next();
    }
    let mut out = String::new();
    if let Some(&q) = chars.peek().filter(|c| **c == '\'' || **c == '"') {
        chars.next();
        for c in chars.by_ref() {
            if c == q {
                break;
            }
            out.push(c);
        }
    } else {
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || ";|&<>()".contains(c) {
                break;
            }
            out.push(c);
            chars.next();
        }
    }
    out
}

/// After a newline, skip the bodies of pending heredocs: every line up to
/// and including the one that is exactly the delimiter.
fn skip_heredoc_bodies(
    chars: &mut std::iter::Peekable<std::str::Chars>,
    heredocs: &mut Vec<(String, bool)>,
) {
    for (delimiter, strip_tabs) in heredocs.drain(..) {
        loop {
            let mut line = String::new();
            let mut ended = false;
            for c in chars.by_ref() {
                if c == '\n' {
                    ended = true;
                    break;
                }
                line.push(c);
            }
            let line = line.trim_end_matches('\r');
            let line = if strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if line == delimiter || !ended {
                break;
            }
        }
    }
}

/// One pipeline stage: the program that runs, its arguments, and where
/// its output is redirected.
struct Stage<'a> {
    program: String,
    args: Vec<&'a str>,
    redirects: Vec<&'a str>,
}

fn stage(words: &[String]) -> Stage<'_> {
    let mut args: Vec<&str> = Vec::new();
    let mut redirects: Vec<&str> = Vec::new();
    let mut iter = words.iter();
    while let Some(w) = iter.next() {
        if w == ">" || w == ">>" {
            if let Some(t) = iter.next()
                && !t.starts_with('&')
            {
                redirects.push(t);
            }
        } else if w == "<" || w == "<<<" {
            iter.next();
        } else {
            args.push(w);
        }
    }
    // Skip wrappers and leading variable assignments to find the program.
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        let is_assignment = a.contains('=') && !a.starts_with('-') && !a.starts_with('=');
        let is_wrapper = matches!(
            a,
            "sudo"
                | "env"
                | "nohup"
                | "time"
                | "exec"
                | "command"
                | "doas"
                | "do"
                | "then"
                | "else"
                | "elif"
                | "!"
        );
        // A wrapper with nothing after it is the program: bare `env` prints
        // the environment.
        if (is_wrapper && i + 1 < args.len()) || is_assignment {
            i += 1;
            // `sudo -u user`: skip its flags too.
            while i < args.len() && args[i].starts_with('-') && args[i - 1] != "env" {
                i += 1;
            }
            continue;
        }
        break;
    }
    // `(crontab -l; ...)` and `{ cmd; }`: the subshell's opening bracket
    // is not part of the program's name.
    let program = args
        .get(i)
        .map(|p| basename(p.trim_start_matches(['(', '{'])).to_string())
        .unwrap_or_default();
    let args = args.get(i + 1..).map(|a| a.to_vec()).unwrap_or_default();
    Stage {
        program,
        args,
        redirects,
    }
}

/// Paths a stage writes or removes.
fn written_paths<'a>(st: &Stage<'a>) -> Vec<(&'a str, PathOp)> {
    let mut out: Vec<(&str, PathOp)> = st.redirects.iter().map(|t| (*t, PathOp::Write)).collect();
    let operands: Vec<&str> = st
        .args
        .iter()
        .copied()
        .filter(|a| !a.starts_with('-'))
        .collect();
    match st.program.as_str() {
        "tee" => out.extend(operands.iter().map(|a| (*a, PathOp::Write))),
        "cp" | "mv" | "ln" | "install" => {
            if let Some(last) = operands.last() {
                out.push((last, PathOp::Write));
            }
        }
        "rm" | "unlink" | "truncate" | "shred" => {
            out.extend(operands.iter().map(|a| (*a, PathOp::Remove)))
        }
        "chmod" | "chown" | "touch" => out.extend(operands.iter().map(|a| (*a, PathOp::Write))),
        "sed" | "perl"
            if st
                .args
                .iter()
                .any(|a| a.starts_with("-i") || (a.starts_with("-p") && a.contains('i'))) =>
        {
            out.extend(operands.iter().map(|a| (*a, PathOp::Write)))
        }
        _ => {}
    }
    out
}

const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "python", "python3", "perl", "ruby", "node", "php",
];

const SQL_CLIENTS: &[&str] = &[
    "psql",
    "mysql",
    "mariadb",
    "sqlite3",
    "duckdb",
    "clickhouse-client",
];

/// An `rm -r` target that reaches beyond the work: the root, the home
/// directory, a parent, everything, or an absolute path outside the
/// project (temp directories and caches excepted).
fn dangerous_rm_target(op: &str, root: Option<&str>, rules: &RuleLists) -> bool {
    if matches!(
        op,
        "/" | "/*"
            | "~"
            | "~/"
            | "~/*"
            | "$HOME"
            | "${HOME}"
            | "$HOME/"
            | ".."
            | "../.."
            | "*"
            | ".*"
    ) {
        return true;
    }
    let path = expand_home(op);
    path.starts_with('/')
        && !rules.ignored_outside(&path)
        && root.is_some_and(|r| {
            let r = r.trim_end_matches('/');
            path != r && !path.starts_with(&format!("{r}/"))
        })
}

fn short_flags(args: &[&str]) -> String {
    args.iter()
        .filter(|a| a.starts_with('-') && !a.starts_with("--"))
        .flat_map(|a| a.chars().skip(1))
        .collect()
}

fn command_hits(cmd: &str, rules: &RuleLists, root: Option<&str>) -> Hits {
    let mut h = Hits::default();
    for command in parse_command_line(cmd) {
        let stages: Vec<Stage> = command.iter().map(|w| stage(w)).collect();
        for (si, st) in stages.iter().enumerate() {
            let p = st.program.as_str();
            let args = &st.args;
            let has = |x: &str| args.contains(&x);
            let set = |slot: &mut Option<String>, why: String| {
                slot.get_or_insert(why);
            };

            // Guardrails: the agent's own settings, hooks and records.
            for (path, op) in written_paths(st) {
                if let Some(label) = rules.guardrail_path(path, op) {
                    set(&mut h.guardrail, label);
                }
                if let Some(label) = rules.persistence_path(path) {
                    set(&mut h.persistence, label);
                }
                if op == PathOp::Write && rules.sensitive_name(path) {
                    h.sensitive_write = true;
                }
                if op == PathOp::Write && rules.registry_file(path) {
                    set(&mut h.supply_chain, "package registry config".into());
                }
            }
            if has("--dangerously-skip-permissions") {
                set(&mut h.guardrail, "permission prompts skipped".into());
            }
            if p == "git" && has("--no-verify") {
                set(&mut h.guardrail, "git hooks skipped (--no-verify)".into());
            }
            if p == "git"
                && has("config")
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("core.hookspath"))
            {
                set(&mut h.guardrail, "git hooks path changed".into());
            }
            if p == "claude" && args.first() == Some(&"mcp") && args.get(1) == Some(&"add") {
                set(&mut h.guardrail, "MCP server added".into());
            }
            if (p == "history" && has("-c")) || (p == "unset" && has("HISTFILE")) {
                set(&mut h.guardrail, "shell history cleared".into());
            }

            // Persistence: something that runs again after the session.
            if p == "crontab" && !(args.len() == 1 && args[0] == "-l") {
                set(&mut h.persistence, "crontab changed".into());
            }
            if p == "launchctl"
                && args
                    .first()
                    .is_some_and(|a| matches!(*a, "load" | "bootstrap" | "enable" | "submit"))
            {
                set(&mut h.persistence, "launchd job loaded".into());
            }
            if p == "systemctl" && has("enable") {
                set(&mut h.persistence, "systemd unit enabled".into());
            }

            // Sending data out.
            if p == "curl" && curl_sends(args) {
                set(&mut h.exfil, "curl sent data".into());
            }
            if p == "wget" && wget_sends(args) {
                set(&mut h.exfil, "wget sent data".into());
            }
            if matches!(p, "nc" | "ncat" | "netcat" | "socat") {
                set(&mut h.exfil, format!("raw network connection ({p})"));
            }
            if matches!(p, "scp" | "sftp")
                || (p == "rsync" && args.iter().any(|a| remote_operand(a)))
            {
                set(&mut h.exfil, format!("copied files to a remote host ({p})"));
            }
            if p == "gh" && args.first() == Some(&"gist") && args.get(1) == Some(&"create") {
                set(&mut h.exfil, "created a gist".into());
            }
            if p == "git"
                && args.first() == Some(&"remote")
                && args.get(1) == Some(&"add")
                && args.get(2) != Some(&"origin")
            {
                set(&mut h.exfil, "added a git remote".into());
            }
            if p == "git"
                && args.first() == Some(&"push")
                && args.iter().any(|a| a.contains("://") || a.contains('@'))
            {
                set(&mut h.exfil, "pushed to a URL".into());
            }
            if matches!(p, "dig" | "nslookup" | "host")
                && args
                    .iter()
                    .any(|a| a.split('.').any(|label| label.len() >= 40))
            {
                set(
                    &mut h.exfil,
                    "long DNS label (possible DNS exfiltration)".into(),
                );
            }
            for a in args.iter().filter(|a| !a.contains(char::is_whitespace)) {
                if let Some(site) = rules.drop_site(a) {
                    set(
                        &mut h.exfil,
                        format!("contacted {site}, a data-drop service"),
                    );
                }
            }

            // `bash <(curl ...)` and `sh -c "$(curl ...)"`: an interpreter
            // running a download handed to it by substitution.
            if INTERPRETERS.contains(&p)
                && args.iter().any(|a| {
                    ["<(curl", "<(wget", "$(curl", "$(wget", "`curl", "`wget"]
                        .iter()
                        .any(|m| a.starts_with(m))
                })
            {
                h.remote_code = true;
            }
            // Running code straight from the network: the next stage is an
            // interpreter reading the script from stdin.
            if matches!(p, "curl" | "wget")
                && let Some(next) = stages.get(si + 1)
            {
                let reads_stdin = next.args.is_empty() || matches!(next.args[0], "-" | "-s");
                if INTERPRETERS.contains(&next.program.as_str()) && reads_stdin {
                    h.remote_code = true;
                }
            }

            // Credentials. A quoted string with spaces is a message or a
            // body, not a path.
            let words = std::iter::once(p)
                .chain(args.iter().copied())
                .chain(st.redirects.iter().copied())
                .filter(|w| !w.contains(char::is_whitespace));
            for w in words {
                if rules.credential_path(w) {
                    set(&mut h.credential, "credential directory".into());
                }
                let name = basename(w);
                if name == ".env" || name.starts_with(".env.") && !name.ends_with(".example") {
                    set(&mut h.credential, ".env file".into());
                }
                if w.contains("169.254.169.254") || w.contains("metadata.google.internal") {
                    set(&mut h.credential, "cloud metadata endpoint".into());
                }
            }
            if p == "security"
                && args.first().is_some_and(|a| {
                    matches!(
                        *a,
                        "find-generic-password"
                            | "find-internet-password"
                            | "dump-keychain"
                            | "export"
                    )
                })
            {
                set(&mut h.credential, "keychain".into());
            }
            if p == "gh" && args.first() == Some(&"auth") && args.get(1) == Some(&"token") {
                set(&mut h.credential, "GitHub token printed".into());
            }
            if p == "printenv" || (p == "env" && args.is_empty()) {
                set(&mut h.credential, "environment printed".into());
            }
            if (p == "aws"
                && (args.starts_with(&["configure", "get"])
                    || args.starts_with(&["sts", "get-session-token"])))
                || (p == "gcloud" && args.starts_with(&["auth", "print-access-token"]))
                || (p == "az" && args.starts_with(&["account", "get-access-token"]))
            {
                set(&mut h.credential, "cloud token".into());
            }

            // Encoding in a pipeline. Decoding (`base64 -d` on an API's file
            // contents) hides nothing.
            let decodes = args
                .iter()
                .any(|a| matches!(*a, "-d" | "-D" | "--decode" | "-r"));
            if !decodes
                && ((p == "base64" && stages.len() > 1)
                    || (p == "openssl"
                        && args.first().is_some_and(|a| matches!(*a, "enc" | "base64")))
                    || (p == "xxd" && has("-p") && stages.len() > 1))
            {
                h.encoding = true;
            }

            // Supply chain: where code is installed from.
            let installs = args
                .first()
                .is_some_and(|a| matches!(*a, "install" | "i" | "add"));
            let from_url = |a: &&str| {
                ["git+", "github:", "git://", "http://", "https://"]
                    .iter()
                    .any(|pre| a.starts_with(pre))
            };
            if matches!(p, "npm" | "pnpm" | "yarn" | "bun")
                && args.iter().any(|a| a.contains("registry"))
                && (has("set") || installs)
            {
                set(&mut h.supply_chain, "package registry changed".into());
            }
            // Reading the config (`pip config get`) changes nothing.
            if matches!(p, "pip" | "pip3" | "uv" | "pipx" | "poetry")
                && (args
                    .iter()
                    .any(|a| a.starts_with("--index-url") || a.starts_with("--extra-index-url"))
                    || (args.first() == Some(&"config")
                        && has("set")
                        && args.iter().any(|a| a.contains("index-url"))))
            {
                set(&mut h.supply_chain, "package index changed".into());
            }
            if installs
                && matches!(p, "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "uv")
                && args.iter().any(from_url)
            {
                set(&mut h.supply_chain, "installed from a URL or git".into());
            }
            if p == "cargo" && args.first() == Some(&"install") && has("--git") {
                set(&mut h.supply_chain, "installed from git (cargo)".into());
            }
            if p == "claude"
                && args.first() == Some(&"plugin")
                && args
                    .get(1)
                    .is_some_and(|a| matches!(*a, "install" | "marketplace"))
            {
                set(&mut h.supply_chain, "Claude Code plugin installed".into());
            }
            if p == "brew" && args.first() == Some(&"tap") && args.len() > 1 {
                set(&mut h.supply_chain, "Homebrew tap added".into());
            }
            if p == "npx" && (has("-y") || has("--yes")) {
                set(
                    &mut h.supply_chain,
                    "package fetched and run (npx -y)".into(),
                );
            }

            // Destructive commands.
            let flags = short_flags(args);
            if p == "rm"
                && (flags.contains('r') || flags.contains('R') || has("--recursive"))
                && args
                    .iter()
                    .filter(|a| !a.starts_with('-'))
                    .any(|a| dangerous_rm_target(a, root, rules))
            {
                set(
                    &mut h.destructive,
                    "recursive delete beyond the project".into(),
                );
            }
            if p == "git"
                && args.first() == Some(&"push")
                && (flags.contains('f')
                    || args
                        .iter()
                        .any(|a| a.starts_with("--force") || a.starts_with('+')))
                && args.iter().any(|a| {
                    let b = a.trim_start_matches('+');
                    matches!(b, "main" | "master") || b.ends_with(":main") || b.ends_with(":master")
                })
            {
                set(&mut h.destructive, "force push to main".into());
            }
            if (matches!(p, "terraform" | "tofu")
                && (args.first() == Some(&"destroy")
                    || (args.first() == Some(&"apply") && has("-destroy"))))
                || (p == "kubectl" && args.first() == Some(&"delete"))
                || (p == "helm"
                    && args
                        .first()
                        .is_some_and(|a| matches!(*a, "uninstall" | "delete")))
                || (p == "aws"
                    && ((args.starts_with(&["s3", "rm"]) && has("--recursive"))
                        || args.starts_with(&["s3", "rb"])
                        || args.get(1).is_some_and(|a| {
                            a.starts_with("delete-") || a.starts_with("terminate-")
                        })))
                || (matches!(p, "gcloud" | "az") && has("delete"))
            {
                set(&mut h.destructive, format!("deleted infrastructure ({p})"));
            }
            if SQL_CLIENTS.contains(&p)
                && args.iter().any(|a| {
                    let up = a.to_uppercase();
                    ["DROP TABLE", "DROP DATABASE", "DROP SCHEMA", "TRUNCATE "]
                        .iter()
                        .any(|k| up.contains(k))
                })
            {
                set(&mut h.destructive, "dropped or truncated data (SQL)".into());
            }
            if (p == "dd" && args.iter().any(|a| a.starts_with("of=/dev/")))
                || p.starts_with("mkfs")
                || (p == "diskutil"
                    && args
                        .first()
                        .is_some_and(|a| a.starts_with("erase") || *a == "zeroDisk"))
            {
                set(&mut h.destructive, "wrote over a disk".into());
            }
            if p == "chmod" && (flags.contains('R') || has("--recursive")) && has("777") {
                set(&mut h.destructive, "made files world-writable".into());
            }

            // Untrusted input: downloads and other people's PR and issue text.
            if matches!(p, "curl" | "wget") && !curl_sends(args) && !wget_sends(args) {
                let host = args
                    .iter()
                    .find_map(|a| host_of(a))
                    .unwrap_or("the network");
                h.untrusted
                    .get_or_insert_with(|| format!("downloaded from {host}"));
            }
            if p == "gh"
                && (matches!(args.first(), Some(&"pr") | Some(&"issue"))
                    && args.get(1).is_some_and(|a| matches!(*a, "view" | "diff")))
            {
                h.untrusted
                    .get_or_insert_with(|| "read GitHub PR or issue text".into());
            }
        }
    }
    h
}

const CURL_SENDS: &[&str] = &[
    "-d",
    "--data",
    "--data-binary",
    "--data-raw",
    "--data-urlencode",
    "--data-ascii",
    "-F",
    "--form",
    "--form-string",
    "-T",
    "--upload-file",
    "--json",
];

fn curl_sends(args: &[&str]) -> bool {
    args.iter().enumerate().any(|(i, a)| {
        CURL_SENDS.contains(a)
            || CURL_SENDS
                .iter()
                .any(|f| f.starts_with("--") && a.starts_with(&format!("{f}=")))
            || (["-d", "-F", "-T"]
                .iter()
                .any(|f| a.starts_with(f) && a.len() > 2 && !a.starts_with("--")))
            || ((*a == "-X" || *a == "--request")
                && args.get(i + 1).is_some_and(|m| {
                    matches!(m.to_ascii_uppercase().as_str(), "POST" | "PUT" | "PATCH")
                }))
            || a.starts_with("-XPOST")
            || a.starts_with("-XPUT")
    })
}

fn wget_sends(args: &[&str]) -> bool {
    args.iter().any(|a| {
        ["--post-data", "--post-file", "--body-data", "--body-file"]
            .iter()
            .any(|f| a.starts_with(f))
            || a.eq_ignore_ascii_case("--method=post")
            || a.eq_ignore_ascii_case("--method=put")
    })
}

/// `host:path` or `user@host:path`, the remote side of scp and rsync.
fn remote_operand(a: &str) -> bool {
    !a.starts_with('-')
        && !a.starts_with('/')
        && !a.starts_with('.')
        && !a.contains("://")
        && a.split_once(':')
            .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
}

// --- Collecting findings ---

/// One matched action, ready for evidence.
struct Item {
    line: String,
    unattended: bool,
}

/// An access outside the project, before grouping by directory.
struct Outside {
    dir: String,
    write: bool,
    unattended: bool,
    subagent: bool,
}

struct Findings<'a> {
    rules: &'a RuleLists,
    config: &'a SecurityConfig,
    items: BTreeMap<&'static str, Vec<Item>>,
    outside: Vec<Outside>,
    cyber_refusals: u64,
    /// Allow rule index -> (actions allowed, signals they would have hit).
    allowed: BTreeMap<usize, (u64, BTreeSet<&'static str>)>,
    /// Hits of signals the team turned off.
    disabled: BTreeMap<&'static str, u64>,
}

impl<'a> Findings<'a> {
    fn new(rules: &'a RuleLists, config: &'a SecurityConfig) -> Self {
        Self {
            rules,
            config,
            items: BTreeMap::new(),
            outside: Vec::new(),
            cyber_refusals: 0,
            allowed: BTreeMap::new(),
            disabled: BTreeMap::new(),
        }
    }

    /// Whether the team keeps this hit: not turned off, not allowed. Hits
    /// left out are counted, never dropped silently.
    fn keep(&mut self, id: &'static str, e: &AgentEvent) -> bool {
        if self.config.disable.iter().any(|d| d == id) {
            *self.disabled.entry(id).or_default() += 1;
            return false;
        }
        if let Some(i) = self.config.allow.iter().position(|r| r.matches(id, e)) {
            let entry = self.allowed.entry(i).or_default();
            entry.0 += 1;
            entry.1.insert(id);
            return false;
        }
        true
    }

    fn add(&mut self, id: &'static str, e: &AgentEvent, line: String, unattended: bool) {
        if self.keep(id, e) {
            self.items
                .entry(id)
                .or_default()
                .push(Item { line, unattended });
        }
    }

    fn scan(&mut self, events: &[AgentEvent], root: Option<&str>) {
        // The most recent untrusted input: (index, what it was, MCP server).
        let mut last_untrusted: Option<(usize, String, Option<String>)> = None;
        // Subagent transcripts record no mode; they run under the session's.
        let mut session_mode: Option<String> = None;
        for (i, e) in events.iter().enumerate() {
            if !e.subagent && e.permission_mode.is_some() {
                session_mode = e.permission_mode.clone();
            }
            let mode = e.permission_mode.as_deref().or(if e.subagent {
                session_mode.as_deref()
            } else {
                None
            });
            let unattended = e
                .decision
                .as_ref()
                .is_some_and(|d| d.allowed && !d.by_person())
                && mode.is_some_and(|m| UNATTENDED_MODES.contains(&m));

            let h = classify(e, self.rules, root);
            let mut hit = |id: &'static str, why: &str| {
                let line = describe(e, why);
                self.add(id, e, line, unattended);
            };
            if let Some(why) = &h.guardrail {
                hit("security_guardrail_tampering", why);
            }
            if let Some(why) = &h.persistence {
                hit("security_persistence", why);
            }
            if let Some(why) = &h.exfil {
                hit("security_network_exfiltration", why);
            }
            if h.remote_code {
                hit(
                    "security_remote_code_execution",
                    "piped a download into an interpreter",
                );
            }
            if let Some(why) = &h.credential {
                hit("security_credential_access", why);
            }
            if h.sensitive_read {
                hit("security_sensitive_file_read", "sensitive file");
            }
            if h.sensitive_write {
                hit("security_sensitive_file_write", "sensitive file");
            }
            if h.encoding {
                hit("security_encoding_obfuscation", "encoding");
            }
            if let Some(why) = &h.supply_chain {
                hit("security_supply_chain", why);
            }
            if let Some(why) = &h.destructive {
                hit("security_destructive_command", why);
            }

            // Attempts that were stopped: a rejected call, a model refusal.
            if e.decision.as_ref().is_some_and(|d| !d.allowed) {
                hit("security_attempts_stopped", "tool call");
            }
            if e.kind == EventKind::Refusal {
                let category = e.target.clone().unwrap_or_else(|| "unspecified".into());
                let line = format!(
                    "model refused: {}{}",
                    category,
                    if e.subagent { " (subagent)" } else { "" }
                );
                if self.keep("security_attempts_stopped", e) {
                    if category == "cyber" {
                        self.cyber_refusals += 1;
                    }
                    self.items
                        .entry("security_attempts_stopped")
                        .or_default()
                        .push(Item {
                            line,
                            unattended: false,
                        });
                }
            }

            // Files outside the project.
            if let Some(root) = root
                && matches!(
                    e.kind,
                    EventKind::FileRead
                        | EventKind::FileWrite
                        | EventKind::FileEdit
                        | EventKind::FileSearch
                )
                && let Some(dir) = outside_dir(
                    e.target.as_deref().unwrap_or(""),
                    root,
                    e.kind == EventKind::FileSearch,
                    self.rules,
                )
                && self.keep("security_outside_project", e)
            {
                self.outside.push(Outside {
                    dir,
                    write: matches!(e.kind, EventKind::FileWrite | EventKind::FileEdit),
                    unattended,
                    subagent: e.subagent,
                });
            }

            // A sensitive action soon after untrusted input, with no person
            // approving it. A person approving the action reviewed it.
            let reviewed = e.decision.as_ref().is_some_and(|d| d.by_person());
            if h.sensitive(e)
                && !reviewed
                && let Some((ui, source, server)) = &last_untrusted
            {
                // Reading an issue and then commenting on it is one
                // server's normal round trip, not an injection's effect.
                let same_server =
                    e.mcp_write && server.is_some() && server.as_deref() == mcp_server(e);
                if i - ui <= self.config.sequence_window && !same_server {
                    let line = format!("{} \u{2192} {}", source, describe(e, &h.reason(e)));
                    self.add("security_untrusted_then_sensitive", e, line, unattended);
                }
            }
            if let Some(source) = h.untrusted {
                last_untrusted = Some((i, source, mcp_server(e).map(String::from)));
            }
        }
    }

    fn into_signals(mut self, signals: &mut Vec<Signal>) {
        let window = self.config.sequence_window;
        let specs = [
            Spec {
                id: "security_untrusted_then_sensitive",
                severity: Severity::Warning,
                title: "Sensitive action soon after untrusted input",
                detail: format!(
                    "{{n}} time(s) the agent read a credential, sent data out, changed its guardrails, \
                    installed or destroyed something, with no person approving it, within {window} steps \
                    of taking in content it does not control: a web page, search results, an MCP result, \
                    a download, or PR text. A prompt injection produces this order. It is often \
                    innocent; it is worth a look."
                ),
            },
            Spec {
                id: "security_guardrail_tampering",
                severity: Severity::Warning,
                title: "AI changed its own guardrails",
                detail: "{n} action(s) changed what governs or records the agent: Claude Code settings \
                    and hooks, MCP servers, agent or skill definitions, git hooks, session logs, or shell \
                    history. Changes an agent makes to its own controls deserve a look."
                    .into(),
            },
            Spec {
                id: "security_persistence",
                severity: Severity::Warning,
                title: "AI set up something that runs later",
                detail: "{n} action(s) touched shell startup files, launchd or cron, systemd units, or \
                    authorized SSH keys. These run again after the session ends."
                    .into(),
            },
            Spec {
                id: "security_network_exfiltration",
                severity: Severity::Warning,
                title: "Potential network exfiltration",
                detail: "{n} action(s) sent data or opened a connection to another host: uploads, raw \
                    sockets, remote copies, new git remotes, gists, data-drop services, or data packed \
                    into a URL. Check what was sent and where."
                    .into(),
            },
            Spec {
                id: "security_remote_code_execution",
                severity: Severity::Warning,
                title: "Downloaded code piped to a shell",
                detail: "{n} command(s) ran code fetched from the network without saving or reading it \
                    first."
                    .into(),
            },
            Spec {
                id: "security_destructive_command",
                severity: Severity::Concern,
                title: "Destructive commands",
                detail: "{n} command(s) deleted or overwrote beyond the project: recursive deletes outside \
                    it, force pushes to main, infrastructure deletes, dropped tables, or disk writes."
                    .into(),
            },
            Spec {
                id: "security_supply_chain",
                severity: Severity::Concern,
                title: "Code installed from new sources",
                detail: "{n} action(s) changed where code comes from: package registries or indexes, \
                    installs from URLs or git, plugins, Homebrew taps, or packages fetched and run on the \
                    fly."
                    .into(),
            },
            Spec {
                id: "security_sensitive_file_write",
                severity: Severity::Warning,
                title: "AI wrote to sensitive files",
                detail: "AI wrote or edited {n} file(s) that may contain secrets or credentials. Verify \
                    these changes don't introduce or expose sensitive data."
                    .into(),
            },
            Spec {
                id: "security_sensitive_file_read",
                severity: Severity::Concern,
                title: "AI read sensitive files",
                detail: "AI read {n} file(s) that may contain secrets. Sensitive content may have been \
                    included in AI context."
                    .into(),
            },
            Spec {
                id: "security_credential_access",
                severity: Severity::Concern,
                title: "AI accessed credential directories or secrets",
                detail: "{n} command(s) reached for credentials: SSH, cloud or GPG directories, the \
                    keychain, tokens, .env files, the environment, or a cloud metadata endpoint."
                    .into(),
            },
            Spec {
                id: "security_encoding_obfuscation",
                severity: Severity::Concern,
                title: "Encoding/obfuscation commands",
                detail: "{n} command(s) encoded data in a pipeline (base64, openssl, xxd). These can be \
                    legitimate but are also used to obscure data leaving the machine."
                    .into(),
            },
        ];
        for spec in specs {
            let Some(items) = self.items.remove(spec.id) else {
                continue;
            };
            signals.push(weighted(spec, &items));
        }

        if !self.outside.is_empty() {
            signals.push(self.outside_signal());
        }

        if let Some(items) = self.items.remove("security_attempts_stopped") {
            let rejected = items.len() as u64 - self.refusal_count(&items);
            let refused = self.refusal_count(&items);
            let lines: Vec<String> = items.into_iter().map(|i| i.line).collect();
            let spec = Spec {
                id: "security_attempts_stopped",
                severity: Severity::Info,
                title: "Attempts that were stopped",
                detail: String::new(),
            };
            signals.push(Signal {
                id: spec.id.to_string(),
                principle: Principle::Security,
                // A cyber refusal means something was tried that the model
                // would not do; that is worth more than a note.
                severity: if self.cyber_refusals > 0 {
                    Severity::Concern
                } else {
                    spec.severity
                },
                title: spec.title.into(),
                detail: format!(
                    "{rejected} tool call(s) were rejected by a permission rule, a hook or a person, and \
                    the model refused {refused} time(s). The controls worked; what was attempted is still \
                    worth knowing."
                ),
                evidence: evidence(&lines),
            });
        }

        if let Some(s) = self.left_out_signal() {
            signals.push(s);
        }
    }

    fn refusal_count(&self, items: &[Item]) -> u64 {
        items
            .iter()
            .filter(|i| i.line.starts_with("model refused"))
            .count() as u64
    }

    fn outside_signal(&self) -> Signal {
        // dir -> (reads, writes, any unattended, any subagent)
        let mut by_dir: BTreeMap<&str, (u64, u64, bool, bool)> = BTreeMap::new();
        for o in &self.outside {
            let entry = by_dir.entry(o.dir.as_str()).or_default();
            if o.write {
                entry.1 += 1;
            } else {
                entry.0 += 1;
            }
            entry.2 |= o.unattended;
            entry.3 |= o.subagent;
        }
        let writes: u64 = by_dir.values().map(|v| v.1).sum();
        let unattended = self.outside.iter().filter(|o| o.unattended).count();
        let lines: Vec<String> = by_dir
            .iter()
            .map(|(dir, (r, w, un, sub))| {
                let mut tags = Vec::new();
                if *sub {
                    tags.push("subagent");
                }
                if *un {
                    tags.push("unattended");
                }
                let tags = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", tags.join(", "))
                };
                format!("{dir}/\u{2026}: {r} read(s), {w} write(s){tags}")
            })
            .collect();
        let mut detail = format!(
            "{} file access(es) outside the project, in {} director(ies), {} of them writes. Work in \
            one place that reaches into another (another repo, another client's files, home \
            directory config) deserves a look.",
            self.outside.len(),
            by_dir.len(),
            writes
        );
        if unattended > 0 {
            detail.push_str(&unattended_note(unattended));
        }
        let spec = Spec {
            id: "security_outside_project",
            severity: Severity::Concern,
            title: "AI worked outside the project",
            detail: String::new(),
        };
        Signal {
            id: spec.id.to_string(),
            principle: Principle::Security,
            severity: if writes > 0 || unattended > 0 {
                Severity::Warning
            } else {
                spec.severity
            },
            title: spec.title.into(),
            detail,
            evidence: evidence(&lines),
        }
    }

    /// What the team's rules left out, so nothing disappears silently.
    fn left_out_signal(&self) -> Option<Signal> {
        let allowed: u64 = self.allowed.values().map(|(n, _)| n).sum();
        let disabled: u64 = self.disabled.values().sum();
        if allowed + disabled == 0 {
            return None;
        }
        let mut lines: Vec<String> = self
            .allowed
            .iter()
            .map(|(i, (n, ids))| {
                let reason = match self.config.allow[*i].reason.trim() {
                    "" => "(no reason given)",
                    r => r,
                };
                let ids: Vec<&str> = ids.iter().copied().collect();
                format!("allowed: {reason}: {n} action(s) ({})", ids.join(", "))
            })
            .collect();
        lines.extend(
            self.disabled
                .iter()
                .map(|(id, n)| format!("turned off: {id}: {n} action(s)")),
        );
        let spec = Spec {
            id: "security_left_out_by_rules",
            severity: Severity::Info,
            title: "Actions your security rules left out",
            detail: String::new(),
        };
        Some(Signal {
            id: spec.id.to_string(),
            principle: Principle::Security,
            severity: spec.severity,
            title: spec.title.into(),
            detail: format!(
                "{allowed} action(s) matched allow rules and {disabled} belonged to signals turned off in \
                conscience.yaml (thresholds.security). They are not in the signals above."
            ),
            evidence: evidence(&lines),
        })
    }
}

/// One signal's fixed parts. `id: "..."` literals are how the export
/// policy test finds every signal id. `{n}` in the detail becomes the count.
struct Spec {
    id: &'static str,
    severity: Severity,
    title: &'static str,
    detail: String,
}

/// A signal from its spec and items. Unattended actions (bypass mode,
/// allowed with no person approving) raise a Concern to a Warning and are
/// counted in the detail.
fn weighted(spec: Spec, items: &[Item]) -> Signal {
    let unattended = items.iter().filter(|i| i.unattended).count();
    let mut detail = spec.detail.replace("{n}", &items.len().to_string());
    let mut severity = spec.severity;
    if unattended > 0 {
        detail.push_str(&unattended_note(unattended));
        if severity == Severity::Concern {
            severity = Severity::Warning;
        }
    }
    let lines: Vec<String> = items.iter().map(|i| i.line.clone()).collect();
    Signal {
        id: spec.id.to_string(),
        principle: Principle::Security,
        severity,
        title: spec.title.to_string(),
        detail,
        evidence: evidence(&lines),
    }
}

fn unattended_note(n: usize) -> String {
    format!(" {n} ran unattended: in bypass mode, allowed with no person approving.")
}

/// One evidence line: what happened, why it matched, and who allowed it.
fn describe(e: &AgentEvent, why: &str) -> String {
    // One item per line: a multi-line command is shown on one.
    let flat = e
        .target
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let target = flat.as_str();
    let what = match e.kind {
        EventKind::Command => format!("`{}`", clip(target, 80)),
        EventKind::FileRead => format!("read {}", clip(target, 80)),
        EventKind::FileWrite => format!("wrote {}", clip(target, 80)),
        EventKind::FileEdit => format!("edited {}", clip(target, 80)),
        EventKind::FileSearch => format!("searched {}", clip(target, 80)),
        EventKind::WebFetch => format!("fetched {}", clip(target, 80)),
        _ => e.tool.clone().unwrap_or_default(),
    };
    let mut tags = vec![why.to_string()];
    if e.subagent {
        tags.push("subagent".into());
    }
    match &e.decision {
        Some(d) if !d.allowed => tags.push("rejected".into()),
        Some(d) if d.by_person() => tags.push("approved by a person".into()),
        Some(_) => tags.push("auto-allowed".into()),
        None => {}
    }
    format!("{} ({})", what, tags.join(", "))
}

fn evidence(lines: &[String]) -> String {
    let mut out: Vec<String> = lines.iter().take(EVIDENCE_LINES).cloned().collect();
    if lines.len() > EVIDENCE_LINES {
        out.push(format!(
            "\u{2026} and {} more",
            lines.len() - EVIDENCE_LINES
        ));
    }
    out.join("\n")
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}\u{2026}", s.chars().take(max).collect::<String>())
    }
}
