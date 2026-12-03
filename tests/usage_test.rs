//! Token usage counted once per API response, and subagent usage kept per
//! model for energy.
//!
//! Claude Code writes one assistant record per content block, and every
//! record of a response repeats the response's full `usage`. Summing per
//! record counted real logs about three times over.

use conscience::ai_tools::claude_code::ClaudeCodeParser;
use conscience::ai_tools::models::{SubagentUsage, TokenUsage};
use std::path::Path;

fn parse(name: &str, id: &str) -> conscience::ai_tools::models::AiSession {
    ClaudeCodeParser::new()
        .parse_session_file(
            id,
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .expect("fixture parses")
}

#[test]
fn a_response_split_across_records_counts_once() {
    let s = parse("multi_block_session.jsonl", "multi");
    // msg_1 once (three records), msg_2 at its final usage, the id-less record alone.
    assert_eq!(
        s.tokens,
        TokenUsage {
            input: 100 + 10 + 1,
            output: 50 + 40 + 2,
            cache_creation: 1000,
            cache_read: 20_000 + 21_000,
        }
    );
    assert_eq!(
        s.turns.assistant, 3,
        "one turn per response, not per record"
    );
    assert_eq!(s.turns.total, 4);
}

#[test]
fn every_record_still_contributes_its_tool_calls() {
    let s = parse("multi_block_session.jsonl", "multi");
    assert_eq!(s.tools_used.get("Bash"), Some(&1));
    assert_eq!(s.tools_used.get("Read"), Some(&1));
    assert_eq!(s.bash_commands, vec!["cargo build".to_string()]);
    assert_eq!(s.events.len(), 2);
}

#[test]
fn subagent_usage_is_kept_per_model_and_counted_once() {
    let s = parse("event_session.jsonl", "event_session");
    assert_eq!(
        s.subagent_usage,
        vec![SubagentUsage {
            model: "claude-sonnet-5-5".into(),
            runs: 1,
            tokens: TokenUsage {
                input: 500,
                output: 1000,
                cache_creation: 0,
                cache_read: 0,
            },
        }],
        "two records of msg_s1 count once"
    );
    assert_eq!(s.subagent_output_tokens(), 1000);
    assert_eq!(
        s.tokens.output, 30,
        "the session's own tokens leave subagents out"
    );
}
