//! The shared analysis pipeline: collect, then analyze into a snapshot.
//!
//! Every command that assesses a project goes through here so they agree
//! on scope, interval, coverage accounting, and the shape of the result.
//! `collect` never turns a source failure into silence: a GitHub error is
//! recorded as `Failed` with the message, not dropped as "no GitHub data".

use crate::ai_tools::models::AiUsageSummary;
use crate::analysis::energy;
use crate::error::Result;
use crate::ethics;
use crate::ethics::manifest::Thresholds;
use crate::github::models::RepoSummary;
use crate::ingest;
use crate::interval::Interval;
use crate::project::{ProjectScope, RepoSource};
use crate::snapshot::*;
use jiff::Timestamp;

/// What to collect. Exactly one of `repo` or `pr` may be set; with `pr`
/// the interval is replaced by the pull request's own lifetime. With
/// neither, the repository comes from the manifest or the checkout's
/// `origin` remote unless `no_github` is set.
pub struct CollectRequest<'a> {
    pub scope: &'a ProjectScope,
    pub interval: Interval,
    pub repo: Option<&'a str>,
    pub pr: Option<&'a str>,
    pub no_github: bool,
}

/// What collect() will do about GitHub, decided before any network call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubPlan {
    /// Fetch this repository; the source says where the name came from.
    Fetch(String, RepoSource),
    /// Do not fetch, for this reason (goes into coverage as Skipped).
    Skip(String),
}

/// Pure decision: explicit flag wins and is always attempted; a detected
/// repository is attempted only when a token is available, so a project
/// without GitHub auth sees one quiet "skipped" line rather than a failure
/// on every run.
pub fn plan_github(
    scope: &ProjectScope,
    explicit: Option<&str>,
    no_github: bool,
    token_available: bool,
) -> GithubPlan {
    if no_github {
        return GithubPlan::Skip("--no-github".into());
    }
    match scope.github_repo(explicit) {
        Some((repo, RepoSource::Flag)) => GithubPlan::Fetch(repo, RepoSource::Flag),
        Some((repo, source)) if token_available => GithubPlan::Fetch(repo, source),
        Some((repo, source)) => GithubPlan::Skip(format!(
            "{} detected from {} but no GitHub auth; run `gh auth login` or set CONSCIENCE_GITHUB_TOKEN",
            repo, source
        )),
        None => GithubPlan::Skip(
            "no --repo, no github.repo in conscience.yaml, and no GitHub origin remote".into(),
        ),
    }
}

pub struct Collected {
    pub github: Option<RepoSummary>,
    pub ai: Option<AiUsageSummary>,
    pub coverage: Coverage,
    /// The interval actually applied (differs from the request for `pr`).
    pub interval: Interval,
}

pub async fn collect(req: CollectRequest<'_>) -> Result<Collected> {
    let mut coverage = Coverage {
        manifest_found: req.scope.manifest.is_some(),
        ..Default::default()
    };
    let mut interval = req.interval;

    // GitHub first: for a PR it defines the interval the AI sessions use.
    let github = if let Some(pr) = req.pr {
        match ingest::github::ingest_pr(pr).await {
            Ok(s) => {
                interval = pr_interval(&s);
                coverage.github_commits = s.commits.len() as u64;
                coverage.github_pull_requests = s.pull_requests.len() as u64;
                coverage.sources.push(SourceCoverage {
                    source: "github".into(),
                    status: SourceStatus::Collected,
                    detail: format!("PR with {} commits", s.commits.len()),
                });
                Some(s)
            }
            Err(e) => {
                coverage.sources.push(SourceCoverage {
                    source: "github".into(),
                    status: SourceStatus::Failed,
                    detail: e.to_string(),
                });
                None
            }
        }
    } else {
        match plan_github(
            req.scope,
            req.repo,
            req.no_github,
            crate::github::auth::token_available(),
        ) {
            GithubPlan::Fetch(repo, source) => {
                if source != RepoSource::Flag {
                    eprintln!("GitHub repository: {} (from {})", repo, source);
                }
                match ingest::github::ingest_github(&repo, &interval).await {
                    Ok(s) => {
                        coverage.github_commits = s.commits.len() as u64;
                        coverage.github_pull_requests = s.pull_requests.len() as u64;
                        coverage.sources.push(SourceCoverage {
                            source: "github".into(),
                            status: SourceStatus::Collected,
                            detail: format!(
                                "{} commits, {} PRs from {} ({})",
                                s.commits.len(),
                                s.pull_requests.len(),
                                repo,
                                source
                            ),
                        });
                        Some(s)
                    }
                    Err(e) => {
                        eprintln!("Warning: GitHub collection failed: {}", e);
                        coverage.sources.push(SourceCoverage {
                            source: "github".into(),
                            status: SourceStatus::Failed,
                            detail: e.to_string(),
                        });
                        None
                    }
                }
            }
            GithubPlan::Skip(reason) => {
                coverage.sources.push(SourceCoverage {
                    source: "github".into(),
                    status: SourceStatus::Skipped,
                    detail: reason,
                });
                None
            }
        }
    };

    // Every AI tool with data contributes; coverage gets one line per tool.
    let ai = match ingest::ai::ingest_ai(Some(req.scope), Some(&interval)) {
        Ok(ingested) => {
            coverage.ai_sessions_in_range = ingested.summary.session_count;
            coverage.ai_sessions_undated = ingested.summary.undated_sessions;
            for t in &ingested.tools {
                let (status, detail) = match (&t.error, t.detected, t.sessions_in_range) {
                    (Some(e), _, _) => (SourceStatus::Failed, e.clone()),
                    (None, false, _) => (SourceStatus::Unavailable, "no data on this machine".to_string()),
                    (None, true, 0) => (
                        SourceStatus::Unavailable,
                        "no sessions in range for this project".to_string(),
                    ),
                    (None, true, n) => {
                        let mut d = format!("{} sessions", n);
                        if t.undated > 0 {
                            d.push_str(&format!(", {} undated", t.undated));
                        }
                        (SourceStatus::Collected, d)
                    }
                };
                coverage.sources.push(SourceCoverage {
                    source: t.key.to_string(),
                    status,
                    detail,
                });
            }
            if ingested.summary.session_count > 0 {
                Some(ingested.summary)
            } else {
                None
            }
        }
        Err(e) => {
            coverage.sources.push(SourceCoverage {
                source: "ai".into(),
                status: SourceStatus::Failed,
                detail: e.to_string(),
            });
            None
        }
    };

    Ok(Collected {
        github,
        ai,
        coverage,
        interval,
    })
}

/// The window a pull request's work happened in: from its earliest commit
/// (or its opening, if earlier) to merge, close, or now. A PR opened and
/// merged in six minutes still covers the hours of work that produced it.
pub fn pr_interval(s: &RepoSummary) -> Interval {
    let earliest_commit = s.commits.iter().map(|c| c.date).min();
    let start = match earliest_commit {
        Some(c) if c < s.period_start => c,
        _ => s.period_start,
    };
    Interval::between(start, s.period_end)
}

/// Turn collected data into a snapshot: signals, scorecard, reflections,
/// structured metrics, and the analyzer/config that produced them.
pub fn analyze(scope: &ProjectScope, collected: Collected) -> Snapshot {
    let manifest = scope.manifest.as_ref();
    let thresholds: Thresholds = manifest.map(|m| m.thresholds.clone()).unwrap_or_default();

    let analysis = ethics::analyze(collected.github.as_ref(), collected.ai.as_ref(), manifest);

    let mut metrics = Vec::new();
    if let Some(ai) = &collected.ai {
        metrics.extend(ai_metrics(ai));
        metrics.extend(energy_metrics(ai, &thresholds));
    }
    if let Some(gh) = &collected.github {
        metrics.extend(github_metrics(gh));
    }

    Snapshot {
        schema_version: SCHEMA_VERSION,
        snapshot_id: stamp_id(Timestamp::now()),
        project: ProjectIdentity {
            id: format!("{:016x}", fnv1a(scope.root.to_string_lossy().as_bytes())),
            name: scope.display_name(),
            root: scope.root.to_string_lossy().to_string(),
            github_repo: collected
                .github
                .as_ref()
                .map(|g| format!("{}/{}", g.owner, g.repo))
                .or_else(|| manifest.and_then(|m| m.github.repo.clone())),
            worktrees: scope
                .worktrees
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
        },
        interval: collected.interval,
        coverage: collected.coverage,
        metrics,
        analyzer: AnalyzerInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            config_fingerprint: fingerprint(&thresholds),
            thresholds_source: if manifest.is_some() {
                "manifest"
            } else {
                "defaults"
            }
            .into(),
        },
        analysis,
    }
}

/// Collect and analyze in one step.
pub async fn run(req: CollectRequest<'_>) -> Result<Snapshot> {
    let scope = req.scope;
    let collected = collect(req).await?;
    Ok(analyze(scope, collected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scope(remote: Option<&str>, manifest_repo: Option<&str>) -> ProjectScope {
        let mut s = ProjectScope::from_root(PathBuf::from("/work/app"));
        s.remote_repo = remote.map(str::to_string);
        if let Some(r) = manifest_repo {
            let mut m = crate::ethics::manifest::Manifest::default();
            m.github.repo = Some(r.into());
            s.manifest = Some(m);
        }
        s
    }

    #[test]
    fn explicit_repo_is_always_fetched_even_without_a_token() {
        assert_eq!(
            plan_github(&scope(None, None), Some("acme/x"), false, false),
            GithubPlan::Fetch("acme/x".into(), RepoSource::Flag)
        );
    }

    #[test]
    fn detected_repo_is_fetched_only_with_a_token() {
        assert_eq!(
            plan_github(&scope(Some("acme/x"), None), None, false, true),
            GithubPlan::Fetch("acme/x".into(), RepoSource::Remote)
        );
        match plan_github(&scope(Some("acme/x"), None), None, false, false) {
            GithubPlan::Skip(reason) => {
                assert!(reason.contains("acme/x"), "{}", reason);
                assert!(reason.contains("origin remote"), "{}", reason);
                assert!(reason.contains("gh auth login"), "{}", reason);
            }
            other => panic!("expected skip, got {:?}", other),
        }
    }

    #[test]
    fn manifest_beats_remote_and_no_github_beats_everything() {
        assert_eq!(
            plan_github(&scope(Some("acme/fork"), Some("acme/upstream")), None, false, true),
            GithubPlan::Fetch("acme/upstream".into(), RepoSource::Manifest)
        );
        assert_eq!(
            plan_github(&scope(Some("acme/x"), Some("acme/y")), Some("acme/z"), true, true),
            GithubPlan::Skip("--no-github".into())
        );
    }

    #[test]
    fn nothing_to_detect_explains_the_three_options() {
        match plan_github(&scope(None, None), None, false, true) {
            GithubPlan::Skip(reason) => {
                assert!(reason.contains("--repo"));
                assert!(reason.contains("conscience.yaml"));
                assert!(reason.contains("origin"));
            }
            other => panic!("expected skip, got {:?}", other),
        }
    }
}

fn ai_metrics(ai: &AiUsageSummary) -> Vec<Metric> {
    let human = ai.total_turns.human as f64;
    let assistant = ai.total_turns.assistant as f64;
    let mut m = vec![
        Metric::observed("ai.sessions", ai.session_count as f64, "sessions"),
        Metric::observed("ai.human_turns", human, "turns"),
        Metric::observed("ai.assistant_turns", assistant, "turns"),
        Metric::observed("ai.input_tokens", ai.total_tokens.input as f64, "tokens"),
        Metric::observed("ai.output_tokens", ai.total_tokens.output as f64, "tokens"),
        // Main transcripts only, like the other ai.* tokens. energy.wh
        // counts subagents, so ratios of energy to output add this.
        Metric::observed(
            "ai.subagent_output_tokens",
            ai.sessions
                .iter()
                .map(|s| s.subagent_output_tokens())
                .sum::<u64>() as f64,
            "tokens",
        ),
        Metric::observed(
            "ai.cache_read_tokens",
            ai.total_tokens.cache_read as f64,
            "tokens",
        ),
        Metric::observed(
            "ai.cache_creation_tokens",
            ai.total_tokens.cache_creation as f64,
            "tokens",
        ),
        Metric::observed(
            "ai.files_touched",
            ai.files_touched_count as f64,
            "operations",
        ),
        Metric::observed(
            "ai.bash_commands",
            ai.all_bash_commands.len() as f64,
            "commands",
        ),
    ];
    if human > 0.0 {
        m.push(Metric::ratio(
            "ai.turn_ratio",
            assistant / human,
            "assistant_turns",
            "human_turns",
        ));
    }
    m
}

fn energy_metrics(ai: &AiUsageSummary, thresholds: &Thresholds) -> Vec<Metric> {
    let est = energy::estimate_total_energy(&ai.sessions, &thresholds.energy);
    let (low, high) = est.uncertainty_range;
    let mut m = vec![
        Metric::estimated("energy.wh", est.total_wh, "Wh", low, high),
        // The part of energy.wh resting on the unmeasured cache-read
        // coefficient, so readers of a snapshot can see how much that is.
        Metric::estimated(
            "energy.cache_read_wh",
            est.cache_read_wh,
            "Wh",
            est.cache_read_wh * energy::CACHE_READ_BAND.0,
            est.cache_read_wh * energy::CACHE_READ_BAND.1,
        ),
    ];
    if let Some(co2) = est.co2_kg {
        // Scale the CO2 bounds by the same relative spread as the energy.
        let (lo, hi) = if est.total_wh > 0.0 {
            (co2 * low / est.total_wh, co2 * high / est.total_wh)
        } else {
            (co2, co2)
        };
        m.push(Metric::estimated("energy.co2_kg", co2, "kg", lo, hi));
    }
    if let Some(water) = est.water_liters {
        let (lo, hi) = if est.total_wh > 0.0 {
            (water * low / est.total_wh, water * high / est.total_wh)
        } else {
            (water, water)
        };
        m.push(Metric::estimated("energy.water_liters", water, "L", lo, hi));
    }
    m
}

fn github_metrics(gh: &RepoSummary) -> Vec<Metric> {
    let merged: Vec<_> = gh
        .pull_requests
        .iter()
        .filter(|p| p.merged_at.is_some())
        .collect();
    let mut m = vec![
        Metric::observed("github.commits", gh.commits.len() as f64, "commits"),
        Metric::observed("github.pull_requests", gh.pull_requests.len() as f64, "prs"),
        Metric::observed("github.prs_merged", merged.len() as f64, "prs"),
    ];
    if !merged.is_empty() {
        let comments: u64 = merged.iter().map(|p| p.review_comments).sum();
        m.push(Metric::ratio(
            "github.review_comments_per_merged_pr",
            comments as f64 / merged.len() as f64,
            "comments",
            "merged_prs",
        ));
        let mut hours: Vec<f64> = merged
            .iter()
            .filter_map(|p| p.time_to_merge_hours)
            .collect();
        if !hours.is_empty() {
            hours.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mid = hours.len() / 2;
            let median = if hours.len() % 2 == 0 {
                (hours[mid - 1] + hours[mid]) / 2.0
            } else {
                hours[mid]
            };
            m.push(Metric::observed(
                "github.median_time_to_merge_hours",
                median,
                "hours",
            ));
        }
    }
    m
}
