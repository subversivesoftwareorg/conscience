use conscience::ai_tools::models::*;
use conscience::analysis::authorship;
use conscience::ethics::models::*;
use conscience::github::models::*;
use jiff::{SignedDuration, Timestamp};
use std::collections::HashMap;

fn make_commit_at(author: &str, time: Timestamp) -> CommitSummary {
    CommitSummary {
        sha: format!("{:040x}", time.as_second()),
        author: author.to_string(),
        message: "test commit".to_string(),
        date: time,
        additions: None,
        deletions: None,
    }
}

fn make_session_at(
    id: &str,
    start: Timestamp,
    end: Timestamp,
    writes: u64,
) -> AiSession {
    let mut tools_used = HashMap::new();
    if writes > 0 { tools_used.insert("Write".to_string(), writes); }

    AiSession {
        tool: AiTool::ClaudeCode,
        session_id: id.to_string(),
        project_path: None,
        started_at: Some(start),
        ended_at: Some(end),
        model: Some("claude-opus-4-6".to_string()),
        work_categories: vec![WorkCategory::Code],
        turns: TurnCounts { human: 10, assistant: 15, machine: 0, total: 25 },
        tokens: TokenUsage { input: 100, output: 50_000, cache_creation: 0, cache_read: 0 },
        tools_used,
        files_touched: Vec::new(),
        bash_commands: Vec::new(),
        agent_actions: Vec::new(),
        git_branch: Some("main".to_string()),
        interactions: Vec::new(),
        agent_dispatches: Vec::new(),
        skill_invocations: Vec::new(),
        launch: Default::default(),
        events: vec![],
        subagent_usage: vec![],
    }
}

fn make_summary(sessions: Vec<AiSession>) -> AiUsageSummary {
    AiUsageSummary::from_sessions(AiTool::ClaudeCode, sessions)
}

#[test]
fn test_commit_during_session_is_correlated() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(2);
    let session_end = now - SignedDuration::from_hours(1);
    let commit_time = now - SignedDuration::from_mins(90); // during session

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits: vec![make_commit_at("alice", commit_time)],
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 5),
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 1);
    assert_eq!(result.contributors[0].ai_correlation_pct, 100.0);
}

#[test]
fn test_commit_after_session_within_window() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(3);
    let session_end = now - SignedDuration::from_hours(2);
    let commit_time = now - SignedDuration::from_mins(105); // 15 min after session end

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits: vec![make_commit_at("alice", commit_time)],
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 5),
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 1);
}

#[test]
fn test_commit_outside_window_not_correlated() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(5);
    let session_end = now - SignedDuration::from_hours(4);
    let commit_time = now - SignedDuration::from_hours(1); // 3 hours after session

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits: vec![make_commit_at("alice", commit_time)],
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 5),
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 0);
}

#[test]
fn test_session_without_writes_not_correlated() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(2);
    let session_end = now - SignedDuration::from_hours(1);
    let commit_time = now - SignedDuration::from_mins(90);

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits: vec![make_commit_at("alice", commit_time)],
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 0), // no writes
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 0);
}

#[test]
fn test_high_correlation_generates_warning() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(3);
    let session_end = now;

    let commits: Vec<CommitSummary> = (0..10)
        .map(|i| make_commit_at("alice", now - SignedDuration::from_mins(i * 10)))
        .collect();

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits,
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 20),
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert!(result.overall_ai_correlation_pct > 80.0);
    assert!(result.signals.iter().any(|s| s.severity == Severity::Warning));
}

#[test]
fn test_multiple_contributors() {
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(2);
    let session_end = now - SignedDuration::from_hours(1);

    let commits = vec![
        make_commit_at("alice", now - SignedDuration::from_mins(90)), // during session
        make_commit_at("alice", now - SignedDuration::from_mins(85)), // during session
        make_commit_at("bob", now - SignedDuration::from_hours(5)),      // way outside
        make_commit_at("bob", now - SignedDuration::from_hours(6)),      // way outside
    ];

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits,
        pull_requests: Vec::new(),
    };

    let ai = make_summary(vec![
        make_session_at("session1", session_start, session_end, 10),
    ]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 2);

    let alice = result.contributors.iter().find(|c| c.author == "alice").unwrap();
    assert_eq!(alice.ai_correlation_pct, 100.0);

    let bob = result.contributors.iter().find(|c| c.author == "bob").unwrap();
    assert_eq!(bob.ai_correlation_pct, 0.0);
}

#[test]
fn test_print_survives_multibyte_commit_message() {
    // Commit messages with multi-byte UTF-8 must not panic the display
    // truncation (same bug class as the signals '═' crash).
    let now = Timestamp::now();
    let session_start = now - SignedDuration::from_hours(2);
    let session_end = now - SignedDuration::from_hours(1);
    let commit_time = now - SignedDuration::from_mins(90);

    let mut commit = make_commit_at("alice", commit_time);
    let mut msg = String::from("feat: add banner ");
    while msg.len() < 46 {
        msg.push('x');
    }
    msg.push_str("═══════");
    assert!(!msg.is_char_boundary(47), "test setup: byte 47 must be mid-char");
    commit.message = msg;

    let repo = RepoSummary {
        owner: "test".to_string(),
        repo: "repo".to_string(),
        period_start: now - SignedDuration::from_hours(24 * 7),
        period_end: now,
        commits: vec![commit],
        pull_requests: Vec::new(),
    };
    let ai = make_summary(vec![make_session_at("session1", session_start, session_end, 5)]);

    let result = authorship::analyze_authorship(&repo, &ai);
    assert_eq!(result.total_ai_correlated, 1);
    authorship::print_authorship_analysis(&result);
}
