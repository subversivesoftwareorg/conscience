# Conscience

A tool for evaluating the impact of AI-assisted work — measuring not just velocity and output, but whether AI is serving human flourishing.

## Project Vision

Conscience asks the question posed by Pope Leo XIV in *Magnifica Humanitas*: "Does AI make human life on earth 'more human' in every aspect of that life?" (MH 129). It also heeds the Leiden Declaration's call to "evaluate the ethical consequences of your work, and take action accordingly."

This is not a productivity dashboard. It is a discernment tool. It measures what teams ship *and* interrogates whether that work serves the common good, preserves human agency, and distributes benefit equitably.

### The Name

"Conscience" — from the Latin *conscientia* (shared knowledge, awareness). The project embodies the encyclical's insistence that "we cannot consider AI to be morally neutral" (MH 104) and that every technical tool "embodies choices and priorities through what it measures, ignores and optimizes."

## Ethical Framework

The project is grounded in two reference documents (stored in `refs/`):

1. **Magnifica Humanitas** (Leo XIV, May 2026) — Encyclical on safeguarding the human person in the time of AI. Key principles this project operationalizes:
   - **Human Dignity**: The value of persons does not depend on what they achieve or produce (MH 52). AI impact measurement must not reduce developers to output metrics.
   - **Common Good**: Not the sum of individual benefits, but "a greater good that belongs to everyone" (MH 60). Features shipped must be evaluated for who they serve.
   - **Subsidiarity**: Decisions should be made at the closest level to the persons involved (MH 70). Teams should own their own evaluation, not have it imposed from above.
   - **Solidarity**: "No one is saved alone" (MH 73). Individual productivity gains that come at the cost of team learning or junior developer growth are not gains.
   - **Social Justice**: "Every institution is called to serve the human person" (MH 77). AI tools that concentrate benefit among senior engineers while de-skilling others fail this test.

2. **Leiden Declaration on AI and Mathematics** (June 2026) — Practical recommendations this project enforces:
   - Disclose tool use transparently
   - Retain human responsibility for correctness
   - Affirm the humanity of authorship
   - Put effort into proper attribution
   - Don't believe the hype — verify claims against evidence

## Impact Dimensions

Conscience evaluates AI-assisted work across five axes. No single axis is sufficient alone.

### 1. Velocity & Output
What was shipped? How fast? Measured through:
- Lines of code changed (additions, deletions, modifications)
- PRs opened, reviewed, merged, and time-to-merge
- Features completed per sprint/cycle
- Commit frequency and patterns

**Conscience check**: Raw velocity without direction serves no one. "More power does not necessarily imply something better" (MH 93).

### 2. Quality & Safety
Is the work correct, secure, and maintainable? Measured through:
- Bug rates (pre-release, post-release)
- Security vulnerabilities introduced vs. caught
- Test coverage delta
- Review feedback density and sentiment
- CI/CD pass rates

**Conscience check**: AI-generated code that passes tests but introduces subtle security issues or architectural debt is a net negative.

### 3. Business Value
Does the work advance meaningful goals? Measured through:
- Feature-to-revenue mapping (when available)
- Customer impact metrics
- Strategic goal alignment scores (human-rated)
- Time-to-value for key initiatives

**Conscience check**: Revenue extraction that harms users or externalizes costs fails the common good test.

### 4. Developer Experience
Are humans growing, or being de-skilled? Measured through:
- Developer satisfaction surveys (periodic)
- Learning indicators (new languages, patterns, domains explored)
- Cognitive load proxies (context-switching frequency, session length)
- Junior-to-senior growth trajectories
- Pair programming and collaboration patterns

**Conscience check**: "Current approaches to technology can paradoxically de-skill workers, subject them to automated surveillance and relegate them to rigid and repetitive tasks" (MH 150). If AI is making developers into prompt-jockeys who can't code without it, that's a failure.

### 5. Ethical Implication
Is the work aligned with human flourishing? Evaluated through:
- **Job displacement risk**: Is AI augmenting human capability or replacing meaningful work? Are humans still learning?
- **Code provenance**: IP/licensing concerns, whether AI-generated code introduces unknown patterns or dependencies
- **Equity of benefit**: Are AI tools benefiting all team members, or concentrating advantage? Are early-career developers being supported or sidelined?
- **Environmental cost**: Token usage, compute costs, energy implications of AI-assisted workflows
- **Transparency**: Is AI involvement disclosed? Can stakeholders see what was human-directed vs. machine-generated?

**Conscience check**: "The digital economy's functioning relies on the silent work of millions of people engaged in essential yet largely unseen activities" (MH 173). Who bears the hidden costs of our AI usage?

## Architecture

### Tech Stack
Rust CLI. Key dependencies:
- **clap** — CLI argument parsing with derive macros
- **octocrab** — Async GitHub API client
- **tokio** — Async runtime
- **serde/serde_json** — Serialization
- **jiff** — Date/time handling (also what octocrab uses)
- **comfy-table** — Terminal table rendering
- **yaml_serde** — `conscience.yaml` parsing (serde_yaml, maintained by the YAML organization)

Build: `cargo build`
Run: `cargo run -- <command>`
Install: `cargo install --path .`

### Data Sources

#### GitHub (repos, PRs, commits, CI)
- Git history analysis: commit frequency, diff sizes, contributor patterns
- PR metadata: review cycles, comment density, approval patterns
- CI/CD logs: build times, test results, deployment frequency
- GitHub API for programmatic access

#### Claude Code Logs
- Session transcripts in `~/.claude/projects/` contain full conversation history
- Extractable metrics: tokens consumed, tools called, code generated vs. accepted
- Session duration, human-vs-AI turn ratios
- Privacy-sensitive — must be handled with explicit consent and configurable anonymization

#### Other AI Tool Signals
- Copilot: telemetry where available, commit message patterns ("Generated by Copilot")
- Cursor/Windsurf: session logs if accessible
- Generic heuristics: detecting AI-generated code patterns

#### Project Management
- Jira/Linear integration for tying commits to tickets to business goals
- Sprint velocity correlation with AI adoption patterns

### Interfaces

1. **CLI Tool** (primary): Commands for ingesting data, running analysis, generating reports
2. **Claude Code Skill**: Invoke analysis during development sessions via `/conscience`
3. **Periodic Reports**: Markdown/PDF summaries for team retrospectives, leadership reviews

## Development Principles

### For This Codebase
- **Practice what we preach**: This project is itself AI-assisted. We disclose that openly and track our own metrics.
- **Privacy by design**: Never store raw conversation transcripts. Extract metrics, discard content. All data collection requires explicit opt-in.
- **No surveillance tool**: Conscience is for teams to evaluate themselves, not for management to monitor individuals. Reports should aggregate, not surveil.
- **Subsidiarity in design**: Teams configure their own evaluation criteria. No one-size-fits-all scoring.
- **Honest measurement**: "It is important to move beyond the current metrics of development" (MH 159). Don't optimize for easily-measured proxy metrics.

### Guiding Questions (from the references)
When evaluating a feature, PR, or sprint, Conscience should help teams ask:
1. Did this work serve the people who will use it, or just the metrics that track it?
2. Are team members growing through this work, or becoming dependent on tools they don't understand?
3. Who benefits from this? Who bears the costs?
4. Would we be comfortable disclosing exactly how AI was used here?
5. Is this building Jerusalem (shared responsibility, piece by piece) or Babel (impressive but dehumanizing)?

## Project Status

**Phase**: Platform — Abuse detection (tokenmaxxing, secret exposure, suspicious bash, prompt injection), multi-project analysis, GitHub Actions integration, dashboard push command.

## Commands

Six verbs. `examine` and `reflect` are activities on one project; `report`
holds diagnostic topics; `retro` and `push` work from saved records.
Defaults: the current directory is the project; `--all` is explicit;
`--days`/`--since` set one interval shared by every source; `--json` is
the machine format everywhere; every run prints what it covered.

The GitHub repository defaults too: `--repo`, else `github.repo` in
conscience.yaml, else the checkout's `origin` remote when it is on GitHub.
A detected repo is only fetched when GitHub auth is available; otherwise
the coverage line says so and nothing fails. `--no-github` opts out.

```
# Check setup status (green/red checklist with directions)
conscience setup

# Ethical analysis of the current project. Default output answers three
# things: what was analyzed, what deserves attention, what is worth
# discussing. Writes a snapshot to .conscience/snapshots/ every run.
conscience examine [--repo <owner/repo> | --no-github] [--project <path>] [--days 30] [--json]
conscience examine --full ...                 # every signal, scorecard, all questions
conscience examine --pr <url|owner/repo#N> [--project <path>] [--json]   # one PR, over its lifetime
conscience examine --pr ... --comment      # post the (sanitized) analysis as a PR comment; edits its own earlier one
conscience examine --pr ... --markdown     # print the comment body instead of posting
conscience examine --all [--days 30] [--json]                            # every project on this machine
conscience examine --all --markdown [--output digest.md] [--days 7]      # Markdown digest

# Diagnostic reports (current project by default; --all for every project)
conscience report github [--repo <owner/repo>] [--project <path>] [--days 30]
conscience report ai [--tool claude-code] [--project <path>|--all]
conscience report energy [--project <path>|--all] [--days 30] [--json]
conscience report tokens [--since 4h] [--project <path>|--all] [--json]   # 90m, 4h, 2d, 1w
conscience report authorship [--repo <owner/repo>] [--project <path>] [--days 30] [--json]
conscience report attention [--days 7] [--project <path>] [--json] [--html <out.html>]  # all projects by default
conscience report history [--project <path>] [--days 90] [--json]   # compare saved snapshots, like with like
conscience report automation [--project <path>] [--days 90] [--json] # cron/launchd entries that invoke Claude, daemon jobs, program-launched runs, with what they produced

# Remove the launcher behind a `report automation` entry (cron line, launchd
# agent, daemon job). Shows the plan and asks; --dry-run only shows it. Session
# logs are never touched; the previous crontab is saved under ~/.claude/pruned/.
conscience prune <id> [--dry-run] [--yes]

# Reflection questions for team retrospectives (works with zero data; data enriches)
# --interactive answers each question at a prompt and prints a session summary
# --save persists answers to .conscience/reflections/<session-id>.json
conscience reflect [--repo <owner/repo> | --no-github] [--project <path>] [--days 30] [--interactive] [--save [path]] [--json]

# Aggregate saved reflection sessions into a team retrospective view
conscience retro [--dir <path>] [--days 30] [--json]

# Push a saved snapshot to a dashboard server: the latest one, or the given
# id/prefix/path. Never re-runs analysis. Only an allowlisted export leaves
# the machine (no paths, commands, or names in evidence); --show prints
# exactly what would be sent and sends nothing.
conscience push [<snapshot-id>] [--project <path>] [--endpoint <url>] [--show]

# What conscience takes up on disk: what it wrote (snapshots, reflections,
# config, prune backups) versus the AI tool logs it only reads and never
# deletes, with the growth rate of snapshots. --tidy removes snapshots older
# than --keep-days while always keeping the two most recent of each interval
# length (what history compares); shows the plan and asks; --dry-run only shows.
conscience du [--project <path> | --all] [--json]
conscience du --tidy [--keep-days 90] [--dry-run] [--yes]
```

Hidden but still accepted for one minor version, each printing a note:
`evaluate` (examine --pr), `examine-all` (examine --all), `digest`
(examine --all --markdown), `authorship`, `attention`, `retro-tokens`
(report ...), and `ingest` (raw JSON dump for debugging).

# Ethical analysis scoped to a single PR
conscience evaluate --pr <url|owner/repo#N> [--project <path>] [--json]

## References

- `refs/Encyclical Letter of His Holiness Leo XIV Magnifica Humanitas (15 May 2026).pdf`
- `refs/Leiden_Declaration_on_Artificial_Intelligence_and_Mathematics.pdf`
