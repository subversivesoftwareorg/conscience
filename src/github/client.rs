use crate::error::{ConscienceError, Result};
use crate::github::models::{CommitSummary, PullRequestSummary, RepoSummary};
use chrono::{DateTime, Utc};
use octocrab::Octocrab;

pub struct GitHubClient {
    client: Octocrab,
}

impl GitHubClient {
    /// The underlying octocrab client, for API calls implemented in other
    /// modules of this crate.
    pub fn octocrab(&self) -> &Octocrab {
        &self.client
    }

    pub fn new(client: Octocrab) -> Self {
        Self { client }
    }

    pub fn parse_pr_url(input: &str) -> Result<(String, String, u64)> {
        // "org/repo#123" short form
        if let Some((repo_part, num_str)) = input.split_once('#') {
            let (owner, repo) = Self::parse_repo(repo_part)?;
            let number: u64 = num_str.parse().map_err(|_| {
                ConscienceError::InvalidRepo(format!("invalid PR number in '{}'", input))
            })?;
            return Ok((owner, repo, number));
        }

        // Full URL: https://github.com/owner/repo/pull/123
        let path = input
            .trim_end_matches('/')
            .strip_prefix("https://github.com/")
            .ok_or_else(|| ConscienceError::InvalidRepo(format!("not a GitHub PR URL: '{}'", input)))?;

        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() < 4 || parts[2] != "pull" {
            return Err(ConscienceError::InvalidRepo(format!(
                "expected github.com/owner/repo/pull/N, got '{}'",
                input
            )));
        }

        let number: u64 = parts[3].parse().map_err(|_| {
            ConscienceError::InvalidRepo(format!("invalid PR number in '{}'", input))
        })?;

        Ok((parts[0].to_string(), parts[1].to_string(), number))
    }

    pub fn parse_repo(repo: &str) -> Result<(String, String)> {
        let parts: Vec<&str> = repo.split('/').collect();
        if parts.len() != 2 {
            return Err(ConscienceError::InvalidRepo(repo.to_string()));
        }
        Ok((parts[0].to_string(), parts[1].to_string()))
    }

    pub async fn fetch_summary(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<RepoSummary> {
        let commits = self.fetch_commits(owner, repo, since, until).await?;
        let pull_requests = self.fetch_pull_requests(owner, repo, since, until).await?;

        Ok(RepoSummary {
            owner: owner.to_string(),
            repo: repo.to_string(),
            period_start: since,
            period_end: until,
            commits,
            pull_requests,
        })
    }

    async fn fetch_commits(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<CommitSummary>> {
        let mut commits = Vec::new();
        let mut page = 1u32;

        loop {
            let response = self
                .client
                .repos(owner, repo)
                .list_commits()
                .since(to_jiff(since))
                .until(to_jiff(until))
                .per_page(100)
                .page(page)
                .send()
                .await?;

            if response.items.is_empty() {
                break;
            }

            for commit in &response.items {
                let author = commit
                    .author
                    .as_ref()
                    .map(|a| a.login.clone())
                    .unwrap_or_else(|| {
                        commit
                            .commit
                            .author
                            .as_ref()
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| "unknown".to_string())
                    });

                let date = commit
                    .commit
                    .author
                    .as_ref()
                    .and_then(|a| a.date)
                    .map(to_chrono)
                    .unwrap_or(since);

                commits.push(CommitSummary {
                    sha: commit.sha.clone(),
                    author,
                    message: commit.commit.message.clone(),
                    date,
                    additions: None,
                    deletions: None,
                });
            }

            if response.next.is_none() {
                break;
            }
            page += 1;
        }

        Ok(commits)
    }

    pub async fn fetch_single_pr(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<PullRequestSummary> {
        let pr = self
            .client
            .pulls(owner, repo)
            .get(number)
            .await?;

        let created = pr.created_at.map(to_chrono).unwrap_or_else(Utc::now);
        let author = pr
            .user
            .as_ref()
            .map(|u| u.login.clone())
            .unwrap_or_else(|| "unknown".to_string());

        let time_to_merge = pr.merged_at.map(to_chrono).map(|merged| {
            let duration = merged - created;
            duration.num_minutes() as f64 / 60.0
        });

        Ok(PullRequestSummary {
            number: pr.number,
            title: pr.title.clone().unwrap_or_default(),
            author,
            body: pr.body.clone(),
            state: pr
                .state
                .as_ref()
                .map(|s| format!("{:?}", s).to_lowercase())
                .unwrap_or_else(|| "unknown".to_string()),
            created_at: created,
            merged_at: pr.merged_at.map(to_chrono),
            closed_at: pr.closed_at.map(to_chrono),
            additions: pr.additions,
            deletions: pr.deletions,
            changed_files: pr.changed_files,
            review_comments: pr.review_comments.unwrap_or(0),
            time_to_merge_hours: time_to_merge,
        })
    }

    pub async fn fetch_pr_commits(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Vec<CommitSummary>> {
        let commits_page = self
            .client
            .pulls(owner, repo)
            .pr_commits(number)
            .per_page(250)
            .send()
            .await?;

        let mut commits = Vec::new();
        for commit in &commits_page.items {
            let author = commit
                .author
                .as_ref()
                .map(|a| a.login.clone())
                .unwrap_or_else(|| {
                    commit
                        .commit
                        .author
                        .as_ref()
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| "unknown".to_string())
                });

            let date = commit
                .commit
                .author
                .as_ref()
                .and_then(|a| a.date)
                .map(to_chrono)
                .unwrap_or_else(Utc::now);

            commits.push(CommitSummary {
                sha: commit.sha.clone(),
                author,
                message: commit.commit.message.clone(),
                date,
                additions: None,
                deletions: None,
            });
        }

        Ok(commits)
    }

    async fn fetch_pull_requests(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
        _until: DateTime<Utc>,
    ) -> Result<Vec<PullRequestSummary>> {
        let mut prs = Vec::new();
        let mut page = 1u32;

        loop {
            let response = self
                .client
                .pulls(owner, repo)
                .list()
                .state(octocrab::params::State::All)
                .sort(octocrab::params::pulls::Sort::Updated)
                .direction(octocrab::params::Direction::Descending)
                .per_page(100)
                .page(page)
                .send()
                .await?;

            if response.items.is_empty() {
                break;
            }

            let mut found_old = false;
            for pr in &response.items {
                let created = pr.created_at.map(to_chrono).unwrap_or(since);
                if created < since {
                    found_old = true;
                    continue;
                }

                let author = pr
                    .user
                    .as_ref()
                    .map(|u| u.login.clone())
                    .unwrap_or_else(|| "unknown".to_string());

                let time_to_merge = pr.merged_at.map(to_chrono).map(|merged| {
                    let duration = merged - created;
                    duration.num_minutes() as f64 / 60.0
                });

                prs.push(PullRequestSummary {
                    number: pr.number,
                    title: pr.title.clone().unwrap_or_default(),
                    author,
                    body: pr.body.clone(),
                    state: pr
                        .state
                        .as_ref()
                        .map(|s| format!("{:?}", s).to_lowercase())
                        .unwrap_or_else(|| "unknown".to_string()),
                    created_at: created,
                    merged_at: pr.merged_at.map(to_chrono),
                    closed_at: pr.closed_at.map(to_chrono),
                    additions: None,
                    deletions: None,
                    changed_files: None,
                    review_comments: 0,
                    time_to_merge_hours: time_to_merge,
                });
            }

            if found_old || response.next.is_none() {
                break;
            }
            page += 1;
        }

        Ok(prs)
    }
}

// octocrab's models carry `jiff::Timestamp`; the rest of conscience works in
// `chrono`. These two conversions keep that difference inside this file.
// Milliseconds are finer than anything GitHub reports.

fn to_chrono(ts: jiff::Timestamp) -> DateTime<Utc> {
    // jiff's range (years -9999..=9999) lies inside chrono's, so this
    // conversion cannot fail.
    DateTime::from_timestamp_millis(ts.as_millisecond()).unwrap_or_default()
}

fn to_jiff(dt: DateTime<Utc>) -> jiff::Timestamp {
    // chrono's range is wider than jiff's. These values bound a query
    // window, so clamp to the nearest end rather than fail.
    jiff::Timestamp::from_millisecond(dt.timestamp_millis()).unwrap_or(if dt.timestamp() < 0 {
        jiff::Timestamp::MIN
    } else {
        jiff::Timestamp::MAX
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_round_trip_through_jiff() {
        let merged: DateTime<Utc> = "2026-09-21T04:05:10Z".parse().unwrap();
        assert_eq!(to_jiff(merged).to_string(), "2026-09-21T04:05:10Z");
        assert_eq!(to_chrono(to_jiff(merged)), merged);

        // Before the epoch, jiff gives seconds and nanoseconds the same sign.
        let early: DateTime<Utc> = "1969-12-31T23:59:59.250Z".parse().unwrap();
        assert_eq!(to_chrono(to_jiff(early)), early);
    }

    #[test]
    fn query_bounds_outside_jiffs_range_clamp() {
        let far_past = DateTime::<Utc>::MIN_UTC;
        let far_future = DateTime::<Utc>::MAX_UTC;
        assert_eq!(to_jiff(far_past), jiff::Timestamp::MIN);
        assert_eq!(to_jiff(far_future), jiff::Timestamp::MAX);
    }
}
