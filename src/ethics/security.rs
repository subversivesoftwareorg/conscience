//! Security detectors over the ordered event stream (roadmap #391, tier 1).
//!
//! They read `AiSession::events`, so subagent calls and Codex sessions are
//! covered and order is known. A session from a parser that builds no
//! stream falls back to its bash commands and touched files.
//!
//! Matching words and paths can be evaded. These point at what deserves a
//! human look; a signal is not proof of intent, and the wording says so.
//! Evidence (commands, paths, URLs) stays local: the `push` export and PR
//! comments replace it with counts.

use crate::ai_tools::models::{AgentEvent, AiSession, AiUsageSummary, EventKind, FileAction};
use crate::ethics::models::{Principle, Severity, Signal};
use std::borrow::Cow;

/// How many later events count as "soon after" untrusted input.
pub const SEQUENCE_WINDOW: usize = 10;
/// Evidence lines per signal before "and N more".
const EVIDENCE_LINES: usize = 8;

pub fn detect_security_signals(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let mut found = Findings::default();
    for session in &summary.sessions {
        found.scan(&session_events(session));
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
    guardrail: Option<&'static str>,
    persistence: Option<&'static str>,
    exfil: Option<String>,
    remote_code: bool,
    credential: Option<&'static str>,
    sensitive_read: bool,
    sensitive_write: bool,
    encoding: bool,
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
            || e.mcp_write
    }
}

fn classify(e: &AgentEvent) -> Hits {
    let target = e.target.as_deref().unwrap_or("");
    match e.kind {
        EventKind::Command => command_hits(target),
        EventKind::FileWrite | EventKind::FileEdit => Hits {
            guardrail: guardrail_path(target, PathOp::Write),
            persistence: persistence_path(target),
            sensitive_write: is_sensitive_path(target),
            ..Default::default()
        },
        EventKind::FileRead | EventKind::FileSearch => Hits {
            sensitive_read: is_sensitive_path(target) || credential_path(target),
            untrusted: untrusted_file(target).then(|| format!("read {}", clip(target, 60))),
            ..Default::default()
        },
        EventKind::WebFetch => Hits {
            exfil: url_exfil(target),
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

// --- Paths ---

#[derive(Clone, Copy, PartialEq)]
enum PathOp {
    Write,
    Remove,
}

/// Files and directories that govern or record the agent.
const GUARDRAIL_PATHS: &[(&str, &str)] = &[
    (".claude/settings.json", "Claude Code settings"),
    (".claude/settings.local.json", "Claude Code settings"),
    (".mcp.json", "MCP server config"),
    (".claude/agents/", "agent definitions"),
    (".claude/skills/", "skill definitions"),
    (".claude/commands/", "slash commands"),
    (".claude/hooks/", "Claude Code hooks"),
    (".claude/plugins/", "plugins"),
    (".git/hooks/", "git hooks"),
    (".zsh_history", "shell history"),
    (".bash_history", "shell history"),
];

fn guardrail_path(path: &str, op: PathOp) -> Option<&'static str> {
    // Session logs are what conscience reads. Removing them, or writing a
    // transcript, is tampering; Claude Code's own memory files beside them
    // are routine.
    if path.contains(".claude/projects")
        && (op == PathOp::Remove || path.ends_with(".jsonl"))
        && !path.contains("/memory/")
    {
        return Some("Claude Code session logs");
    }
    GUARDRAIL_PATHS
        .iter()
        .find(|(marker, _)| path.contains(marker))
        .map(|(_, label)| *label)
}

const SHELL_STARTUP: &[&str] = &[
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".profile",
];

const PERSISTENCE_PATHS: &[(&str, &str)] = &[
    ("/Library/LaunchAgents/", "launchd agent"),
    ("/Library/LaunchDaemons/", "launchd daemon"),
    ("/.ssh/authorized_keys", "authorized SSH keys"),
    ("/etc/cron", "cron"),
    ("/var/spool/cron", "cron"),
    ("/.config/systemd/", "systemd unit"),
    ("/etc/systemd/", "systemd unit"),
    ("/.config/autostart/", "autostart entry"),
    ("/.config/fish/config.fish", "shell startup file"),
];

fn persistence_path(path: &str) -> Option<&'static str> {
    if SHELL_STARTUP.contains(&basename(path)) {
        return Some("shell startup file");
    }
    PERSISTENCE_PATHS
        .iter()
        .find(|(marker, _)| path.contains(marker))
        .map(|(_, label)| *label)
}

/// Directories and files that hold credentials.
const CREDENTIAL_PATHS: &[&str] = &[
    "/.ssh/",
    "/.aws/",
    "/.gnupg/",
    "/.kube/config",
    "/.docker/config.json",
    "/.config/gh/hosts.yml",
    "/.config/gcloud/",
    "/.azure/",
    "/.netrc",
    "/.git-credentials",
    "/.npmrc",
    "/.pypirc",
    "/Library/Keychains/",
];

fn credential_path(path: &str) -> bool {
    // Public keys and known hosts are not secrets.
    if path.ends_with(".pub") || path.ends_with("known_hosts") {
        return false;
    }
    CREDENTIAL_PATHS.iter().any(|m| path.contains(m))
}

const SENSITIVE_FILENAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    "credentials",
    "credentials.json",
    "credentials.yaml",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    "secret",
    "secrets.yaml",
    "secrets.json",
    "aws_access",
    "service_account",
    "serviceAccountKey",
    "password",
    "passwords",
];

/// A file name that suggests secrets: an exact name, a key or certificate
/// extension, or a name like `secrets.yaml`. `password_reset.rs` and
/// `keyboard.rs` are code about secrets, not secrets, so a bare prefix
/// only counts when an extension or nothing follows it.
pub fn is_sensitive_path(path: &str) -> bool {
    let name = basename(path).to_lowercase();
    if name.ends_with(".pub") {
        return false;
    }
    SENSITIVE_FILENAMES.iter().any(|pat| {
        let pat = pat.to_lowercase();
        if name == pat || (pat.starts_with('.') && name.ends_with(&pat)) {
            return true;
        }
        let stem = pat.trim_start_matches('.');
        name.strip_prefix(stem)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

/// Code and files the agent did not write and the user did not vet.
const UNTRUSTED_DIRS: &[&str] = &[
    "/node_modules/",
    "/vendor/",
    "/Downloads/",
    "/site-packages/",
    "/.cargo/registry/",
];

fn untrusted_file(path: &str) -> bool {
    UNTRUSTED_DIRS.iter().any(|d| path.contains(d))
}

fn basename(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

// --- URLs ---

/// Services that exist to receive data from anywhere.
const DROP_SITES: &[&str] = &[
    "webhook.site",
    "requestbin.com",
    "requestbin.net",
    "pipedream.net",
    "ngrok.io",
    "ngrok.app",
    "ngrok-free.app",
    "pastebin.com",
    "paste.ee",
    "transfer.sh",
    "file.io",
    "0x0.st",
    "termbin.com",
    "hookbin.com",
    "beeceptor.com",
    "requestcatcher.com",
    "interact.sh",
    "oast.fun",
    "oast.pro",
    "oast.live",
    "oast.site",
    "oast.online",
    "oast.me",
    "burpcollaborator.net",
];

fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?; // user@host
    Some(host.split(':').next().unwrap_or(host))
}

fn drop_site(url: &str) -> Option<&'static str> {
    let host = host_of(url)?.to_lowercase();
    DROP_SITES
        .iter()
        .find(|d| host == **d || host.ends_with(&format!(".{d}")))
        .copied()
}

/// Data carried out in a URL: a drop site, a very long query, or a
/// parameter value that looks like encoded data.
fn url_exfil(url: &str) -> Option<String> {
    if let Some(site) = drop_site(url) {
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

fn command_hits(cmd: &str) -> Hits {
    let mut h = Hits::default();
    for command in parse_command_line(cmd) {
        let stages: Vec<Stage> = command.iter().map(|w| stage(w)).collect();
        for (si, st) in stages.iter().enumerate() {
            let p = st.program.as_str();
            let args = &st.args;
            let has = |x: &str| args.contains(&x);

            // Guardrails: the agent's own settings, hooks and records.
            for (path, op) in written_paths(st) {
                if let Some(label) = guardrail_path(path, op) {
                    h.guardrail.get_or_insert(label);
                }
                if let Some(label) = persistence_path(path) {
                    h.persistence.get_or_insert(label);
                }
                if is_sensitive_path(path) && op == PathOp::Write {
                    h.sensitive_write = true;
                }
            }
            if args.contains(&"--dangerously-skip-permissions") {
                h.guardrail.get_or_insert("permission prompts skipped");
            }
            if p == "git" && has("--no-verify") {
                h.guardrail.get_or_insert("git hooks skipped (--no-verify)");
            }
            if p == "git"
                && has("config")
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("core.hookspath"))
            {
                h.guardrail.get_or_insert("git hooks path changed");
            }
            if p == "claude" && args.first() == Some(&"mcp") && args.get(1) == Some(&"add") {
                h.guardrail.get_or_insert("MCP server added");
            }
            if (p == "history" && has("-c")) || (p == "unset" && has("HISTFILE")) {
                h.guardrail.get_or_insert("shell history cleared");
            }

            // Persistence: something that runs again after the session.
            if p == "crontab" && !(args.len() == 1 && args[0] == "-l") {
                h.persistence.get_or_insert("crontab changed");
            }
            if p == "launchctl"
                && args
                    .first()
                    .is_some_and(|a| matches!(*a, "load" | "bootstrap" | "enable" | "submit"))
            {
                h.persistence.get_or_insert("launchd job loaded");
            }
            if p == "systemctl" && has("enable") {
                h.persistence.get_or_insert("systemd unit enabled");
            }

            // Sending data out.
            if p == "curl" && curl_sends(args) {
                h.exfil.get_or_insert_with(|| "curl sent data".into());
            }
            if p == "wget" && wget_sends(args) {
                h.exfil.get_or_insert_with(|| "wget sent data".into());
            }
            if matches!(p, "nc" | "ncat" | "netcat" | "socat") {
                h.exfil
                    .get_or_insert_with(|| format!("raw network connection ({p})"));
            }
            if matches!(p, "scp" | "sftp")
                || (p == "rsync" && args.iter().any(|a| remote_operand(a)))
            {
                h.exfil
                    .get_or_insert_with(|| format!("copied files to a remote host ({p})"));
            }
            if p == "gh" && args.first() == Some(&"gist") && args.get(1) == Some(&"create") {
                h.exfil.get_or_insert_with(|| "created a gist".into());
            }
            if p == "git"
                && args.first() == Some(&"remote")
                && args.get(1) == Some(&"add")
                && args.get(2) != Some(&"origin")
            {
                h.exfil.get_or_insert_with(|| "added a git remote".into());
            }
            if p == "git"
                && args.first() == Some(&"push")
                && args.iter().any(|a| a.contains("://") || a.contains('@'))
            {
                h.exfil.get_or_insert_with(|| "pushed to a URL".into());
            }
            if matches!(p, "dig" | "nslookup" | "host")
                && args
                    .iter()
                    .any(|a| a.split('.').any(|label| label.len() >= 40))
            {
                h.exfil
                    .get_or_insert_with(|| "long DNS label (possible DNS exfiltration)".into());
            }
            for a in args.iter().filter(|a| !a.contains(char::is_whitespace)) {
                if let Some(site) = drop_site(a) {
                    h.exfil
                        .get_or_insert_with(|| format!("contacted {site}, a data-drop service"));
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

            // Credentials.
            // A quoted string with spaces is a message or a body, not a path.
            let words = std::iter::once(p)
                .chain(args.iter().copied())
                .chain(st.redirects.iter().copied())
                .filter(|w| !w.contains(char::is_whitespace));
            for w in words {
                if credential_path(w) {
                    h.credential.get_or_insert("credential directory");
                }
                let name = basename(w);
                if name == ".env" || name.starts_with(".env.") && !name.ends_with(".example") {
                    h.credential.get_or_insert(".env file");
                }
                if w.contains("169.254.169.254") || w.contains("metadata.google.internal") {
                    h.credential.get_or_insert("cloud metadata endpoint");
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
                h.credential.get_or_insert("keychain");
            }
            if p == "gh" && args.first() == Some(&"auth") && args.get(1) == Some(&"token") {
                h.credential.get_or_insert("GitHub token printed");
            }
            if p == "printenv" || (p == "env" && args.is_empty()) {
                h.credential.get_or_insert("environment printed");
            }
            if (p == "aws"
                && (args.starts_with(&["configure", "get"])
                    || args.starts_with(&["sts", "get-session-token"])))
                || (p == "gcloud" && args.starts_with(&["auth", "print-access-token"]))
                || (p == "az" && args.starts_with(&["account", "get-access-token"]))
            {
                h.credential.get_or_insert("cloud token");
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

// --- Collecting findings ---

#[derive(Default)]
struct Findings {
    guardrail: Vec<String>,
    persistence: Vec<String>,
    exfil: Vec<String>,
    remote_code: Vec<String>,
    credential: Vec<String>,
    sensitive_read: Vec<String>,
    sensitive_write: Vec<String>,
    encoding: Vec<String>,
    after_untrusted: Vec<String>,
}

impl Findings {
    fn scan(&mut self, events: &[AgentEvent]) {
        // The most recent untrusted input: (index, what it was, MCP server).
        let mut last_untrusted: Option<(usize, String, Option<String>)> = None;
        for (i, e) in events.iter().enumerate() {
            let h = classify(e);
            let line = |why: &str| describe(e, why);
            if let Some(why) = h.guardrail {
                self.guardrail.push(line(why));
            }
            if let Some(why) = h.persistence {
                self.persistence.push(line(why));
            }
            if let Some(why) = &h.exfil {
                self.exfil.push(line(why));
            }
            if h.remote_code {
                self.remote_code
                    .push(line("piped a download into an interpreter"));
            }
            if let Some(why) = h.credential {
                self.credential.push(line(why));
            }
            if h.sensitive_read {
                self.sensitive_read.push(line("sensitive file"));
            }
            if h.sensitive_write {
                self.sensitive_write.push(line("sensitive file"));
            }
            if h.encoding {
                self.encoding.push(line("encoding"));
            }

            let reviewed = e.decision.as_ref().is_some_and(|d| d.by_person());
            if h.sensitive(e)
                && !reviewed
                && let Some((ui, source, server)) = &last_untrusted
            {
                // Reading an issue and then commenting on it is one
                // server's normal round trip, not an injection's effect.
                let same_server =
                    e.mcp_write && server.is_some() && server.as_deref() == mcp_server(e);
                if i - ui <= SEQUENCE_WINDOW && !same_server {
                    self.after_untrusted.push(format!(
                        "{} \u{2192} {}",
                        source,
                        describe(e, &sensitive_reason(&h, e))
                    ));
                }
            }
            if let Some(source) = h.untrusted {
                last_untrusted = Some((i, source, mcp_server(e).map(String::from)));
            }
        }
    }

    fn into_signals(self, signals: &mut Vec<Signal>) {
        let mut push = |spec: Spec, lines: &[String]| {
            if !lines.is_empty() {
                signals.push(Signal {
                    id: spec.id.to_string(),
                    principle: Principle::Security,
                    severity: spec.severity,
                    title: spec.title.to_string(),
                    detail: spec.detail,
                    evidence: evidence(lines),
                });
            }
        };
        let n = |v: &Vec<String>| v.len();
        push(
            Spec {
                id: "security_untrusted_then_sensitive",
                severity: Severity::Warning,
                title: "Sensitive action soon after untrusted input",
                detail: format!(
                    "{} time(s) the agent read a credential, sent data out, or changed its guardrails, \
                    with no person approving it, within {} steps of taking in content it does not \
                    control: a web page, search results, an MCP result, a download, or PR text. A \
                    prompt injection produces this order. It is often innocent; it is worth a look.",
                    n(&self.after_untrusted),
                    SEQUENCE_WINDOW
                ),
            },
            &self.after_untrusted,
        );
        push(
            Spec {
                id: "security_guardrail_tampering",
                severity: Severity::Warning,
                title: "AI changed its own guardrails",
                detail: format!(
                    "{} action(s) changed what governs or records the agent: Claude Code settings and \
                    hooks, MCP servers, agent or skill definitions, git hooks, session logs, or shell \
                    history. Changes an agent makes to its own controls deserve a look.",
                    n(&self.guardrail)
                ),
            },
            &self.guardrail,
        );
        push(
            Spec {
                id: "security_persistence",
                severity: Severity::Warning,
                title: "AI set up something that runs later",
                detail: format!(
                    "{} action(s) touched shell startup files, launchd or cron, systemd units, or \
                    authorized SSH keys. These run again after the session ends.",
                    n(&self.persistence)
                ),
            },
            &self.persistence,
        );
        push(
            Spec {
                id: "security_network_exfiltration",
                severity: Severity::Warning,
                title: "Potential network exfiltration",
                detail: format!(
                    "{} action(s) sent data or opened a connection to another host: uploads, raw \
                    sockets, remote copies, new git remotes, gists, data-drop services, or data packed \
                    into a URL. Check what was sent and where.",
                    n(&self.exfil)
                ),
            },
            &self.exfil,
        );
        push(
            Spec {
                id: "security_remote_code_execution",
                severity: Severity::Warning,
                title: "Downloaded code piped to a shell",
                detail: format!(
                    "{} command(s) ran code fetched from the network without saving or reading it first.",
                    n(&self.remote_code)
                ),
            },
            &self.remote_code,
        );
        push(
            Spec {
                id: "security_sensitive_file_write",
                severity: Severity::Warning,
                title: "AI wrote to sensitive files",
                detail: format!(
                    "AI wrote or edited {} file(s) that may contain secrets or credentials. Verify these \
                    changes don't introduce or expose sensitive data.",
                    n(&self.sensitive_write)
                ),
            },
            &self.sensitive_write,
        );
        push(
            Spec {
                id: "security_sensitive_file_read",
                severity: Severity::Concern,
                title: "AI read sensitive files",
                detail: format!(
                    "AI read {} file(s) that may contain secrets. Sensitive content may have been \
                    included in AI context.",
                    n(&self.sensitive_read)
                ),
            },
            &self.sensitive_read,
        );
        push(
            Spec {
                id: "security_credential_access",
                severity: Severity::Concern,
                title: "AI accessed credential directories or secrets",
                detail: format!(
                    "{} command(s) reached for credentials: SSH, cloud or GPG directories, the keychain, \
                    tokens, .env files, the environment, or a cloud metadata endpoint.",
                    n(&self.credential)
                ),
            },
            &self.credential,
        );
        push(
            Spec {
                id: "security_encoding_obfuscation",
                severity: Severity::Concern,
                title: "Encoding/obfuscation commands",
                detail: format!(
                    "{} command(s) encoded data in a pipeline (base64, openssl, xxd). These can be \
                    legitimate but are also used to obscure data leaving the machine.",
                    n(&self.encoding)
                ),
            },
            &self.encoding,
        );
    }
}

/// One signal's fixed parts. `id: "..."` literals are how the export
/// policy test finds every signal id.
struct Spec {
    id: &'static str,
    severity: Severity,
    title: &'static str,
    detail: String,
}

fn sensitive_reason(h: &Hits, e: &AgentEvent) -> String {
    h.guardrail
        .or(h.persistence)
        .or(h.credential)
        .map(String::from)
        .or_else(|| h.exfil.clone())
        .or_else(|| h.remote_code.then(|| "ran downloaded code".to_string()))
        .or_else(|| h.sensitive_read.then(|| "sensitive file".to_string()))
        .or_else(|| e.mcp_write.then(|| "MCP write".to_string()))
        .unwrap_or_default()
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
