# Tasks

Each milestone ends with a live run. Check a task off in the commit that
finishes it.

## M0 Scaffold

- [x] Repository, `AGENTS.md`, `README.md`, Cargo skeleton

## M1 Worker lifecycle on Rex

- [x] SQLite store shared by every project
- [x] `Backend` trait with the Rex implementation
- [x] `init`, `spawn`, `tell`, `peek`, `key`, `focus`, `status`, `close`, `clean`
- [x] Daemon that turns reports, dead panes and quiet screens into events
- [x] `wait` that delivers each event once
- [x] `scripts/e2e`

## M2 Board

- [x] `cogitor board`: workers grouped by state, redrawn when the store changes
- [x] Live preview of the selected worker's screen, or its report once it has reported
- [x] Enter jumps to the worker's tab; `t` tells, `x` closes
- [x] `cogitor hook`: Claude Code hooks report working, waiting and stopped
- [x] Waiting and idle states shown on the board and delivered by `wait`
- [x] `cogitor up`: open the board beside the orchestrator's pane
- [ ] Hooks for Codex and Gemini workers (they fall back to quiet detection)

## M3 Jira

- [ ] Config file: site, account, project key to repository mapping
- [ ] `Tracker` trait; Jira implementation (search, get, transition, comment)
- [ ] Issues and Today views on the board
- [ ] Launch from an issue: worktree, branch, In Progress, spec built from the ticket
- [ ] PR tracking through `gh`; issue moves to In Review when the PR opens
- [ ] Close-out: PR merged or issue Done closes the tab and cleans up

## M4 Orchestrator

- [ ] Skill that drives cogitor verbs and keeps the ledger across compaction
- [ ] Proactive reports: `wait --all` across projects
- [ ] Batch launch of marked issues

## M5 GitHub and GitLab issues

- [ ] GitHub issues implementation of `Tracker`, through `gh`
- [ ] GitLab issues implementation of `Tracker`
- [ ] A project can map to more than one tracker

## M6 Linear

- [ ] Linear implementation of `Tracker`

## Later

- [ ] Second backend: native terminals
- [ ] Daily log written from commits, PRs, tickets and sessions
- [ ] Stats: tokens, agent time, tickets and PRs by day, week and month
