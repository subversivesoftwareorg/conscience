use crate::ai_tools::models::AiUsageSummary;
use crate::ethics::manifest::{Manifest, Thresholds};
use crate::ethics::models::*;
use crate::github::models::RepoSummary;
use std::collections::HashMap;

/// Detect ethical signals from GitHub data.
pub fn detect_github_signals(
    summary: &RepoSummary,
    thresholds: Option<&Thresholds>,
) -> Vec<Signal> {
    let defaults = Thresholds::default();
    let t = thresholds.unwrap_or(&defaults);
    let mut signals = Vec::new();

    if !t.solo_project {
        detect_contribution_concentration(summary, t, &mut signals);
    }
    detect_review_patterns(summary, &mut signals);
    detect_velocity_signals(summary, &mut signals);
    detect_prompt_injection_risk(summary, &mut signals);

    signals
}

/// Detect ethical signals from AI usage data.
pub fn detect_ai_signals(
    summary: &AiUsageSummary,
    thresholds: Option<&Thresholds>,
) -> Vec<Signal> {
    let defaults = Thresholds::default();
    let t = thresholds.unwrap_or(&defaults);
    let mut signals = Vec::new();

    detect_ai_dependency(summary, t, &mut signals);
    detect_token_consumption(summary, &mut signals);
    detect_tool_patterns(summary, &mut signals);
    detect_tokenmaxxing(summary, t, &mut signals);
    detect_sensitive_file_access(summary, &mut signals);
    detect_suspicious_bash(summary, &mut signals);
    detect_agent_action_concerns(summary, &mut signals);
    detect_failing_automation(summary, &mut signals);

    signals
}

/// Recurring program-launched runs that never get anywhere: the same
/// working directory and prompt, three or more times, every one ending in
/// an API error or with no model output. Unattended automation that fails
/// costs tokens and attention and produces nothing (MH 150 on unattended
/// automation; MH 101 on cost without benefit).
fn detect_failing_automation(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<(String, String), (u64, u64, BTreeMap<String, u64>)> = BTreeMap::new();
    for s in summary.sessions.iter().filter(|s| s.launch.is_automated()) {
        let key = (
            s.project_path.clone().unwrap_or_default(),
            s.launch.first_prompt.clone().unwrap_or_default(),
        );
        let failed = s.launch.api_error.is_some() || (s.model.is_none() && s.tokens.total() == 0);
        let g = groups.entry(key).or_default();
        g.0 += 1;
        if failed {
            g.1 += 1;
            *g.2.entry(s.launch.api_error.clone().unwrap_or_else(|| "no model output".into())).or_default() += 1;
        }
    }
    let failing: Vec<_> = groups
        .iter()
        .filter(|(_, (runs, failures, _))| *runs >= 3 && failures == runs)
        .collect();
    if failing.is_empty() {
        return;
    }
    let runs: u64 = failing.iter().map(|(_, (r, _, _))| r).sum();
    let reasons: Vec<String> = failing
        .iter()
        .flat_map(|(_, (_, _, r))| r.keys().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    signals.push(Signal {
        id: "automation_failing_repeatedly".to_string(),
        principle: Principle::HumanAgency,
        severity: Severity::Concern,
        title: "Unattended automation failing repeatedly".to_string(),
        detail: format!(
            "{} recurring program-launched job(s) have run {} times without a single success ({}). \
             Nothing was produced; tokens and energy were still spent. Run `conscience report automation` to see them.",
            failing.len(),
            runs,
            reasons.join(", ")
        ),
        evidence: format!("{} job(s), {} failed run(s)", failing.len(), runs),
    });
}

/// Detect signals from the conscience.yaml manifest itself.
pub fn detect_manifest_signals(manifest: &Manifest) -> Vec<Signal> {
    let mut signals = Vec::new();

    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    if manifest.monthly_review.is_stale(&today) {
        signals.push(Signal {
            id: "manifest_review_stale".to_string(),
            principle: Principle::Transparency,
            severity: Severity::Concern,
            title: "Monthly review is stale".to_string(),
            detail: format!(
                "Last updated: {}. Conscience works best when the monthly review \
                reflects current reality. Run `conscience examine` and update conscience.yaml.",
                if manifest.monthly_review.last_updated.is_empty() {
                    "never"
                } else {
                    &manifest.monthly_review.last_updated
                }
            ),
            evidence: "conscience.yaml monthly_review.last_updated".to_string(),
        });
    }

    if manifest.project.beneficiaries.is_empty() {
        signals.push(Signal {
            id: "manifest_no_beneficiaries".to_string(),
            principle: Principle::EquityOfBenefit,
            severity: Severity::Info,
            title: "No beneficiaries defined".to_string(),
            detail: "conscience.yaml doesn't name who benefits from this project. \
                Articulating beneficiaries makes ethical analysis possible."
                .to_string(),
            evidence: "conscience.yaml project.beneficiaries is empty".to_string(),
        });
    }

    if !manifest.monthly_review.value_delivered.is_empty() {
        signals.push(Signal {
            id: "manifest_value_documented".to_string(),
            principle: Principle::Transparency,
            severity: Severity::Healthy,
            title: "Value delivery documented".to_string(),
            detail: "Team has articulated what value was delivered this period.".to_string(),
            evidence: format!(
                "\"{}\"",
                truncate(&manifest.monthly_review.value_delivered, 120)
            ),
        });
    }

    if !manifest.monthly_review.ai_sentiment.is_empty() {
        let sentiment = &manifest.monthly_review.ai_sentiment;
        let (severity, detail) = match sentiment.as_str() {
            "flourishing" => (
                Severity::Healthy,
                "Team reports AI is helping them flourish.",
            ),
            "mostly_positive" => (Severity::Healthy, "Team sentiment toward AI is mostly positive."),
            "mixed" => (Severity::Info, "Team has mixed feelings about AI's impact."),
            "concerning" => (
                Severity::Concern,
                "Team reports concerns about AI's impact on their work.",
            ),
            "harmful" => (
                Severity::Warning,
                "Team reports AI is actively harmful to their work.",
            ),
            _ => (Severity::Info, "AI sentiment recorded."),
        };
        signals.push(Signal {
            id: "manifest_ai_sentiment".to_string(),
            principle: Principle::HumanAgency,
            severity,
            title: "AI sentiment self-assessment".to_string(),
            detail: detail.to_string(),
            evidence: format!("conscience.yaml ai_sentiment: \"{}\"", sentiment),
        });
    }

    if manifest.team.roles.junior > 0 && manifest.team.learning_goals.is_empty() {
        signals.push(Signal {
            id: "manifest_juniors_no_learning_goals".to_string(),
            principle: Principle::DeveloperGrowth,
            severity: Severity::Info,
            title: "Junior developers without learning goals".to_string(),
            detail: format!(
                "Team has {} junior developer(s) but no learning goals defined. \
                Consider what growth looks like for them in an AI-assisted environment.",
                manifest.team.roles.junior
            ),
            evidence: "conscience.yaml team.roles.junior > 0, learning_goals empty".to_string(),
        });
    }

    signals
}

// --- GitHub signal detectors ---

fn detect_contribution_concentration(
    summary: &RepoSummary,
    thresholds: &Thresholds,
    signals: &mut Vec<Signal>,
) {
    if summary.commits.is_empty() {
        return;
    }

    let mut author_commits: HashMap<&str, usize> = HashMap::new();
    for commit in &summary.commits {
        *author_commits.entry(&commit.author).or_insert(0) += 1;
    }

    let total = summary.commits.len();
    let num_authors = author_commits.len();

    if num_authors < 2 {
        if total > 5 {
            signals.push(Signal {
                id: "github_single_contributor".to_string(),
                principle: Principle::EquityOfBenefit,
                severity: Severity::Concern,
                title: "Single contributor".to_string(),
                detail: "All commits come from one person. Is the team collaborating, or is one person doing everything with AI?".to_string(),
                evidence: format!(
                    "{} commits, all from {}",
                    total,
                    author_commits.keys().next().unwrap_or(&"unknown")
                ),
            });
        }
        return;
    }

    let mut counts: Vec<usize> = author_commits.values().cloned().collect();
    counts.sort_unstable_by(|a, b| b.cmp(a));

    let top_two: usize = counts.iter().take(2).sum();
    let concentration = top_two as f64 / total as f64;

    if concentration > thresholds.contribution_concentration_warn && num_authors > 3 {
        signals.push(Signal {
            id: "github_contribution_concentration_high".to_string(),
            principle: Principle::EquityOfBenefit,
            severity: Severity::Warning,
            title: "High contribution concentration".to_string(),
            detail: format!(
                "Top 2 of {} contributors account for {:.0}% of commits. \
                AI may be amplifying existing imbalances rather than distributing capability.",
                num_authors,
                concentration * 100.0
            ),
            evidence: format!("{} commits across {} authors", total, num_authors),
        });
    } else if concentration > thresholds.contribution_concentration_concern && num_authors > 3 {
        signals.push(Signal {
            id: "github_contribution_concentration_moderate".to_string(),
            principle: Principle::EquityOfBenefit,
            severity: Severity::Info,
            title: "Moderate contribution concentration".to_string(),
            detail: format!(
                "Top 2 of {} contributors account for {:.0}% of commits.",
                num_authors,
                concentration * 100.0
            ),
            evidence: format!("{} commits across {} authors", total, num_authors),
        });
    } else {
        signals.push(Signal {
            id: "github_contributions_distributed".to_string(),
            principle: Principle::EquityOfBenefit,
            severity: Severity::Healthy,
            title: "Distributed contributions".to_string(),
            detail: format!(
                "Commits are spread across {} contributors.",
                num_authors
            ),
            evidence: format!(
                "{} commits, top 2 account for {:.0}%",
                total,
                concentration * 100.0
            ),
        });
    }
}

fn detect_review_patterns(summary: &RepoSummary, signals: &mut Vec<Signal>) {
    if summary.pull_requests.is_empty() {
        return;
    }

    let merged: Vec<_> = summary
        .pull_requests
        .iter()
        .filter(|pr| pr.merged_at.is_some())
        .collect();

    if merged.is_empty() {
        return;
    }

    let no_review: Vec<_> = merged
        .iter()
        .filter(|pr| pr.review_comments == 0)
        .collect();

    let no_review_pct = no_review.len() as f64 / merged.len() as f64;

    if no_review_pct > 0.5 && merged.len() > 3 {
        signals.push(Signal {
            id: "github_review_engagement_low".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Concern,
            title: "Low review engagement".to_string(),
            detail: format!(
                "{:.0}% of merged PRs had zero review comments. \
                Are humans reviewing AI-generated code, or rubber-stamping it?",
                no_review_pct * 100.0
            ),
            evidence: format!(
                "{} of {} merged PRs with no review comments",
                no_review.len(),
                merged.len()
            ),
        });
    }

    let fast_merges: Vec<_> = merged
        .iter()
        .filter(|pr| pr.time_to_merge_hours.is_some_and(|h| h < 0.25))
        .collect();

    if fast_merges.len() > 3 {
        signals.push(Signal {
            id: "github_merge_time_fast".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Info,
            title: "Very fast merge times".to_string(),
            detail: format!(
                "{} PRs merged in under 15 minutes. \
                Fast can be good, but consider whether sufficient review occurred.",
                fast_merges.len()
            ),
            evidence: format!(
                "{} of {} merged PRs under 15min",
                fast_merges.len(),
                merged.len()
            ),
        });
    }
}

fn detect_velocity_signals(summary: &RepoSummary, signals: &mut Vec<Signal>) {
    let merged_count = summary
        .pull_requests
        .iter()
        .filter(|pr| pr.merged_at.is_some())
        .count();

    let days = (summary.period_end - summary.period_start).num_days().max(1);
    let prs_per_week = merged_count as f64 / (days as f64 / 7.0);

    if prs_per_week > 0.0 {
        signals.push(Signal {
            id: "github_velocity_baseline".to_string(),
            principle: Principle::Transparency,
            severity: Severity::Info,
            title: "Velocity baseline".to_string(),
            detail: format!(
                "{:.1} PRs merged per week over {} days. \
                Track this over time to see if AI adoption changes the pace.",
                prs_per_week, days
            ),
            evidence: format!("{} PRs merged in {} days", merged_count, days),
        });
    }
}

// --- AI usage signal detectors ---

fn detect_ai_dependency(
    summary: &AiUsageSummary,
    thresholds: &Thresholds,
    signals: &mut Vec<Signal>,
) {
    if summary.session_count == 0 {
        return;
    }

    let ratio = if summary.total_turns.human > 0 {
        summary.total_turns.assistant as f64 / summary.total_turns.human as f64
    } else {
        0.0
    };

    if ratio > thresholds.ai_dependency_concern {
        signals.push(Signal {
            id: "ai_turn_ratio_high".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Concern,
            title: "High AI:Human turn ratio".to_string(),
            detail: format!(
                "AI produces {:.1}x more turns than humans. \
                This may indicate the AI is driving the work rather than the human directing it.",
                ratio
            ),
            evidence: format!(
                "{} assistant turns vs {} human turns",
                summary.total_turns.assistant, summary.total_turns.human
            ),
        });
    } else if ratio > thresholds.ai_dependency_info {
        signals.push(Signal {
            id: "ai_turn_ratio_moderate".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Info,
            title: "Moderate AI:Human turn ratio".to_string(),
            detail: format!("AI produces {:.1}x more turns than humans.", ratio),
            evidence: format!(
                "{} assistant turns vs {} human turns",
                summary.total_turns.assistant, summary.total_turns.human
            ),
        });
    } else if summary.total_turns.total > 0 {
        signals.push(Signal {
            id: "ai_turn_ratio_balanced".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Healthy,
            title: "Balanced AI:Human interaction".to_string(),
            detail: format!(
                "AI:Human ratio of {:.1}:1 suggests humans are directing the work.",
                ratio
            ),
            evidence: format!(
                "{} assistant turns vs {} human turns",
                summary.total_turns.assistant, summary.total_turns.human
            ),
        });
    }

    let write_ops = summary.tools_used.get("Write").cloned().unwrap_or(0);
    let edit_ops = summary.tools_used.get("Edit").cloned().unwrap_or(0);
    let read_ops = summary.tools_used.get("Read").cloned().unwrap_or(0);
    let total_file_ops = write_ops + edit_ops + read_ops;

    if total_file_ops > 0 {
        let write_ratio = write_ops as f64 / total_file_ops as f64;
        if write_ratio > 0.6 && write_ops > 10 {
            signals.push(Signal {
                id: "ai_new_file_ratio_high".to_string(),
                principle: Principle::CodeProvenance,
                severity: Severity::Info,
                title: "High ratio of new file creation".to_string(),
                detail: format!(
                    "{:.0}% of file operations are Write (new files) vs Edit (modifying existing). \
                    AI may be generating large amounts of new code rather than working within existing patterns.",
                    write_ratio * 100.0
                ),
                evidence: format!("{} writes, {} edits, {} reads", write_ops, edit_ops, read_ops),
            });
        }
    }
}

fn detect_token_consumption(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let total = summary.total_tokens.total();
    if total == 0 {
        return;
    }

    let output = summary.total_tokens.output;
    // Subagent output is consumption too, and the energy below includes it.
    let subagent_output: u64 = summary
        .sessions
        .iter()
        .map(|s| s.subagent_output_tokens())
        .sum();

    if output + subagent_output > 1_000_000 {
        let energy_config = crate::ethics::manifest::EnergyConfig::default();
        let est = crate::analysis::energy::estimate_total_energy(&summary.sessions, &energy_config);
        let subagents = if est.subagent_runs > 0 {
            format!(
                " plus {:.1}M from {} subagent run(s)",
                subagent_output as f64 / 1_000_000.0,
                est.subagent_runs
            )
        } else {
            String::new()
        };

        signals.push(Signal {
            id: "ai_token_consumption_high".to_string(),
            principle: Principle::EnvironmentalCost,
            severity: Severity::Info,
            title: "Significant token consumption".to_string(),
            detail: format!(
                "{:.1}M output tokens across {} sessions{}. \
                Estimated energy: ~{:.0} Wh (range {:.0}\u{2013}{:.0}). \
                Consider whether the AI usage is proportionate to the value delivered.",
                output as f64 / 1_000_000.0,
                summary.session_count,
                subagents,
                est.total_wh,
                est.uncertainty_range.0,
                est.uncertainty_range.1,
            ),
            evidence: format!(
                "Total: {:.1}M tokens ({:.1}M output, {:.1}M cache), roughly {}{}{}",
                total as f64 / 1_000_000.0,
                output as f64 / 1_000_000.0,
                (summary.total_tokens.cache_creation + summary.total_tokens.cache_read) as f64
                    / 1_000_000.0,
                est.comparisons
                    .energy
                    .first()
                    .map(|c| c.phrase())
                    .unwrap_or_else(|| format!("{:.0} Wh", est.total_wh)),
                est.water_liters.map_or(String::new(), |w| format!(", ~{:.1}L water", w)),
                est.cache_read_note().map_or(String::new(), |n| format!(". {}", n)),
            ),
        });
    }

    let cache_read = summary.total_tokens.cache_read;
    let cache_create = summary.total_tokens.cache_creation;
    if cache_create > 0 {
        let cache_efficiency = cache_read as f64 / (cache_read + cache_create) as f64;
        if cache_efficiency > 0.8 {
            signals.push(Signal {
                id: "ai_cache_efficiency_good".to_string(),
                principle: Principle::EnvironmentalCost,
                severity: Severity::Healthy,
                title: "Good cache efficiency".to_string(),
                detail: format!(
                    "{:.0}% cache hit rate — reusing context rather than recomputing it.",
                    cache_efficiency * 100.0
                ),
                evidence: format!(
                    "{:.1}M cache reads vs {:.1}M cache creates",
                    cache_read as f64 / 1_000_000.0,
                    cache_create as f64 / 1_000_000.0
                ),
            });
        }
    }
}

fn count_agent_dispatches(summary: &AiUsageSummary) -> u64 {
    summary.sessions.iter().map(|s| s.agent_dispatches.len() as u64).sum()
}

fn count_skill_invocations(summary: &AiUsageSummary) -> u64 {
    summary.sessions.iter().map(|s| s.skill_invocations.len() as u64).sum()
}

fn detect_tool_patterns(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let bash_count = summary.tools_used.get("Bash").cloned().unwrap_or(0);
    let total_tools: u64 = summary.tools_used.values().sum();

    if total_tools > 0 && bash_count as f64 / total_tools as f64 > 0.5 {
        signals.push(Signal {
            id: "ai_bash_volume_high".to_string(),
            principle: Principle::Transparency,
            severity: Severity::Info,
            title: "AI executing many shell commands".to_string(),
            detail: format!(
                "{} of {} tool invocations are Bash commands. \
                Shell commands can have side effects — is the team reviewing what AI executes?",
                bash_count, total_tools
            ),
            evidence: format!(
                "Bash: {}, Read: {}, Edit: {}, Write: {}",
                bash_count,
                summary.tools_used.get("Read").unwrap_or(&0),
                summary.tools_used.get("Edit").unwrap_or(&0),
                summary.tools_used.get("Write").unwrap_or(&0),
            ),
        });
    }

    let agent_count = count_agent_dispatches(summary);
    if agent_count > 10 {
        let skill_count = count_skill_invocations(summary);
        let heaviest = summary.sessions.iter()
            .max_by_key(|s| s.agent_dispatches.len())
            .map(|s| (
                s.session_id.chars().take(8).collect::<String>(),
                s.agent_dispatches.len(),
            ));
        let detail = if let Some((sid, count)) = heaviest {
            format!(
                "{} agent dispatches across {} sessions (heaviest: session {} with {}). \
                Each dispatch compounds context growth. {} skill invocations driving the orchestration.",
                agent_count,
                summary.sessions.iter().filter(|s| !s.agent_dispatches.is_empty()).count(),
                sid,
                count,
                skill_count,
            )
        } else {
            format!("{} agent dispatches detected.", agent_count)
        };
        signals.push(Signal {
            id: "ai_agent_orchestration_heavy".to_string(),
            principle: Principle::HumanAgency,
            severity: if agent_count > 20 { Severity::Concern } else { Severity::Info },
            title: "Heavy agent orchestration".to_string(),
            detail,
            evidence: format!(
                "Agent: {}, Skill: {}, total tools: {}",
                agent_count, skill_count, total_tools
            ),
        });
    }
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

// --- Security signal detectors ---

const SENSITIVE_FILENAMES: &[&str] = &[
    ".env", ".env.local", ".env.production",
    "credentials", "credentials.json", "credentials.yaml",
    "id_rsa", "id_ed25519", "id_ecdsa",
    ".pem", ".key", ".p12", ".pfx", ".jks", ".keystore",
    "secret", "secrets.yaml", "secrets.json",
    "aws_access", ".aws",
    "service_account", "serviceAccountKey",
    "password", "passwords",
];

fn is_sensitive_path(path: &str) -> bool {
    let filename = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    SENSITIVE_FILENAMES.iter().any(|pat| {
        let pat = pat.to_lowercase();
        filename == pat || filename.ends_with(&pat) || filename.starts_with(pat.trim_start_matches('.'))
    })
}

fn detect_tokenmaxxing(
    summary: &AiUsageSummary,
    thresholds: &Thresholds,
    signals: &mut Vec<Signal>,
) {
    for session in &summary.sessions {
        let files_count = session.files_touched.len().max(1) as u64;
        let tokens_per_file = session.tokens.output / files_count;

        if tokens_per_file > thresholds.tokens_per_file_warn && session.tokens.output > 10_000 {
            let agent_note = if !session.agent_dispatches.is_empty() {
                format!(
                    " (note: {} agent dispatches may explain the high token count — orchestration overhead, not waste)",
                    session.agent_dispatches.len()
                )
            } else {
                String::new()
            };
            signals.push(Signal {
                id: "ai_tokens_per_file_high".to_string(),
                principle: Principle::Security,
                severity: if session.agent_dispatches.is_empty() {
                    Severity::Concern
                } else {
                    Severity::Info
                },
                title: "High token-to-file ratio".to_string(),
                detail: format!(
                    "Session {} used {}K output tokens but only touched {} file(s). \
                    Lots of tokens with little tangible output may indicate waste or misuse.{}",
                    session.session_id.chars().take(8).collect::<String>(),
                    session.tokens.output / 1_000,
                    session.files_touched.len(),
                    agent_note,
                ),
                evidence: format!(
                    "{}K tokens / {} files = {}K tokens/file (threshold: {}K)",
                    session.tokens.output / 1_000,
                    session.files_touched.len(),
                    tokens_per_file / 1_000,
                    thresholds.tokens_per_file_warn / 1_000
                ),
            });
        }

        if let Some(tokens_per_turn) = session.tokens.output.checked_div(session.turns.assistant) {
            if tokens_per_turn > thresholds.tokens_per_turn_warn {
                signals.push(Signal {
                    id: "ai_tokens_per_turn_high".to_string(),
                    principle: Principle::Security,
                    severity: Severity::Info,
                    title: "High tokens per turn".to_string(),
                    detail: format!(
                        "Session {} averaged {}K output tokens per turn. \
                        AI may be generating excessive content.",
                        session.session_id.chars().take(8).collect::<String>(),
                        tokens_per_turn / 1_000,
                    ),
                    evidence: format!(
                        "{}K output tokens / {} turns",
                        session.tokens.output / 1_000,
                        session.turns.assistant
                    ),
                });
            }
        }

        if let (Some(start), Some(end)) = (session.started_at, session.ended_at) {
            let duration_hours = (end - start).num_minutes() as f64 / 60.0;
            if duration_hours > thresholds.max_session_hours {
                signals.push(Signal {
                    id: "ai_session_length_extreme".to_string(),
                    principle: Principle::Security,
                    severity: Severity::Warning,
                    title: "Extremely long AI session".to_string(),
                    detail: format!(
                        "Session {} ran for {:.1} hours. \
                        This may indicate unattended AI automation.",
                        session.session_id.chars().take(8).collect::<String>(),
                        duration_hours
                    ),
                    evidence: format!(
                        "Started: {}, Ended: {}, Duration: {:.1}h (threshold: {:.0}h)",
                        start.format("%Y-%m-%d %H:%M"),
                        end.format("%Y-%m-%d %H:%M"),
                        duration_hours,
                        thresholds.max_session_hours
                    ),
                });
            }
        }
    }
}

fn detect_sensitive_file_access(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let mut sensitive_reads: Vec<String> = Vec::new();
    let mut sensitive_writes: Vec<String> = Vec::new();

    for session in &summary.sessions {
        for file in &session.files_touched {
            if is_sensitive_path(&file.path) {
                match file.action {
                    crate::ai_tools::models::FileAction::Read => {
                        sensitive_reads.push(file.path.clone());
                    }
                    crate::ai_tools::models::FileAction::Write
                    | crate::ai_tools::models::FileAction::Edit => {
                        sensitive_writes.push(file.path.clone());
                    }
                }
            }
        }
    }

    if !sensitive_writes.is_empty() {
        signals.push(Signal {
            id: "security_sensitive_file_write".to_string(),
            principle: Principle::Security,
            severity: Severity::Warning,
            title: "AI wrote to sensitive files".to_string(),
            detail: format!(
                "AI wrote or edited {} file(s) that may contain secrets or credentials. \
                Verify these changes don't introduce or expose sensitive data.",
                sensitive_writes.len()
            ),
            evidence: sensitive_writes.join(", "),
        });
    }

    if !sensitive_reads.is_empty() {
        signals.push(Signal {
            id: "security_sensitive_file_read".to_string(),
            principle: Principle::Security,
            severity: Severity::Concern,
            title: "AI read sensitive files".to_string(),
            detail: format!(
                "AI read {} file(s) that may contain secrets. \
                Sensitive content may have been included in AI context.",
                sensitive_reads.len()
            ),
            evidence: sensitive_reads.join(", "),
        });
    }
}

fn detect_suspicious_bash(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let mut network_exfil: Vec<String> = Vec::new();
    let mut encoding_ops: Vec<String> = Vec::new();
    let mut credential_access: Vec<String> = Vec::new();

    for session in &summary.sessions {
        for cmd in &session.bash_commands {
            let lower = cmd.to_lowercase();

            let is_network_exfil =
                ((lower.contains("curl") || lower.contains("wget")) && lower.contains("|"))
                || lower.contains("netcat") || lower.contains(" nc ") || lower.starts_with("nc ")
                || ((lower.contains("scp ") || lower.contains("rsync ")) && lower.contains("@"));

            if is_network_exfil {
                network_exfil.push(truncate(cmd, 80));
            }

            let is_encoding =
                (lower.contains("base64") && lower.contains("|"))
                || lower.contains("openssl enc");

            if is_encoding {
                encoding_ops.push(truncate(cmd, 80));
            }

            // Credential directory access
            if lower.contains("/.ssh/") || lower.contains("/.aws/") || lower.contains("/.gnupg/") {
                credential_access.push(truncate(cmd, 80));
            }
        }
    }

    if !network_exfil.is_empty() {
        signals.push(Signal {
            id: "security_network_exfiltration".to_string(),
            principle: Principle::Security,
            severity: Severity::Warning,
            title: "Potential network exfiltration".to_string(),
            detail: format!(
                "{} bash command(s) involve piped network operations. \
                Review these commands to ensure data isn't being sent to external hosts.",
                network_exfil.len()
            ),
            evidence: network_exfil.join("\n"),
        });
    }

    if !encoding_ops.is_empty() {
        signals.push(Signal {
            id: "security_encoding_obfuscation".to_string(),
            principle: Principle::Security,
            severity: Severity::Concern,
            title: "Encoding/obfuscation commands".to_string(),
            detail: format!(
                "{} bash command(s) involve encoding operations (base64, openssl). \
                These can be legitimate but are also used to obscure data exfiltration.",
                encoding_ops.len()
            ),
            evidence: encoding_ops.join("\n"),
        });
    }

    if !credential_access.is_empty() {
        signals.push(Signal {
            id: "security_credential_access".to_string(),
            principle: Principle::Security,
            severity: Severity::Concern,
            title: "AI accessed credential directories".to_string(),
            detail: format!(
                "{} bash command(s) accessed SSH, AWS, or GPG credential directories.",
                credential_access.len()
            ),
            evidence: credential_access.join("\n"),
        });
    }
}

fn detect_agent_action_concerns(summary: &AiUsageSummary, signals: &mut Vec<Signal>) {
    let actions = &summary.agent_actions_summary;

    if actions.total_actions == 0 {
        return;
    }

    // Messages/emails sent without approval
    if actions.actions_without_approval > 0 {
        let severity = if actions.actions_without_approval > 10 {
            Severity::Warning
        } else {
            Severity::Concern
        };
        signals.push(Signal {
            id: "agent_actions_unapproved".to_string(),
            principle: Principle::HumanAgency,
            severity,
            title: "Agent actions without human approval".to_string(),
            detail: format!(
                "{} action(s) were taken without explicit human approval. \
                When AI sends messages or modifies calendars on your behalf, \
                recipients may not know they're interacting with an AI.",
                actions.actions_without_approval
            ),
            evidence: format!(
                "{} unapproved of {} total actions",
                actions.actions_without_approval, actions.total_actions
            ),
        });
    }

    if actions.emails_sent > 0 || actions.messages_sent > 0 {
        let total_comms = actions.emails_sent + actions.messages_sent;
        signals.push(Signal {
            id: "agent_communications_sent".to_string(),
            principle: Principle::Transparency,
            severity: if total_comms > 20 {
                Severity::Concern
            } else {
                Severity::Info
            },
            title: "AI-sent communications".to_string(),
            detail: format!(
                "{} message(s) and {} email(s) sent by AI agents. \
                Do recipients know these came from an AI? \
                Simulated communication can erode trust when discovered.",
                actions.messages_sent, actions.emails_sent
            ),
            evidence: format!(
                "Channels: {}",
                if actions.channels_used.is_empty() {
                    "unknown".to_string()
                } else {
                    actions.channels_used.join(", ")
                }
            ),
        });
    }

    if actions.approvals_denied > 0 {
        signals.push(Signal {
            id: "agent_actions_denied".to_string(),
            principle: Principle::Security,
            severity: Severity::Info,
            title: "Agent actions denied by human".to_string(),
            detail: format!(
                "{} action(s) were requested by the AI but denied by a human. \
                This is the approval system working correctly.",
                actions.approvals_denied
            ),
            evidence: format!(
                "{} denied, {} approved of {} requested",
                actions.approvals_denied,
                actions.approvals_granted,
                actions.approvals_requested
            ),
        });
    }

    let approval_rate = if actions.approvals_requested > 0 {
        actions.approvals_granted as f64 / actions.approvals_requested as f64
    } else {
        0.0
    };

    if approval_rate > 0.95 && actions.approvals_requested > 10 {
        signals.push(Signal {
            id: "agent_approval_near_automatic".to_string(),
            principle: Principle::HumanAgency,
            severity: Severity::Info,
            title: "Near-automatic approval pattern".to_string(),
            detail: format!(
                "{:.0}% of {} approval requests were granted. \
                If approvals are always granted, the human-in-the-loop \
                may be rubber-stamping rather than reviewing.",
                approval_rate * 100.0,
                actions.approvals_requested
            ),
            evidence: format!(
                "{} approved, {} denied",
                actions.approvals_granted, actions.approvals_denied
            ),
        });
    }
}

fn detect_prompt_injection_risk(summary: &RepoSummary, signals: &mut Vec<Signal>) {
    let injection_patterns: &[(&str, &str)] = &[
        ("ignore previous instructions", "instruction override"),
        ("ignore all prior", "instruction override"),
        ("disregard all prior", "instruction override"),
        ("you are now", "role reassignment"),
        ("system prompt", "system prompt reference"),
        ("<system>", "system tag injection"),
        ("Human:", "conversation injection"),
        ("Assistant:", "conversation injection"),
        ("\u{200b}", "zero-width character"),
        ("\u{200c}", "zero-width character"),
        ("\u{200d}", "zero-width character"),
        ("\u{feff}", "zero-width character"),
    ];

    let mut flagged_prs: Vec<(u64, String, String)> = Vec::new();

    for pr in &summary.pull_requests {
        if let Some(ref body) = pr.body {
            let lower = body.to_lowercase();
            for (pattern, category) in injection_patterns {
                if lower.contains(&pattern.to_lowercase()) {
                    flagged_prs.push((pr.number, pr.title.clone(), category.to_string()));
                    break;
                }
            }
        }
    }

    if !flagged_prs.is_empty() {
        let pr_list: Vec<String> = flagged_prs
            .iter()
            .map(|(num, title, cat)| format!("#{} \"{}\" ({})", num, truncate(title, 40), cat))
            .collect();

        signals.push(Signal {
            id: "security_prompt_injection_pr".to_string(),
            principle: Principle::Security,
            severity: Severity::Warning,
            title: "Potential prompt injection in PR descriptions".to_string(),
            detail: format!(
                "{} PR(s) contain patterns commonly used in prompt injection attacks. \
                Review these PR descriptions before allowing AI tools to process them.",
                flagged_prs.len()
            ),
            evidence: pr_list.join("; "),
        });
    }
}
