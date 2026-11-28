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

Jira needs a real site and token, so it is proven by live runs, not by `scripts/e2e`.

- [x] `cogitor tracker add jira`: site and account in the store, token in the keychain
- [x] `Tracker` trait; Jira implementation (search, get, move to In Progress)
- [x] `cogitor link KEY`: map a tracker project to a repository, with a query filter
- [x] `cogitor start KEY`: worktree, branch `cogitor/KEY`, spec built from the ticket, In Progress
- [x] Daemon syncs issues every minute; `cogitor sync` does it now
- [x] Close-out: a ticket that reaches Done closes the worker and cleans up; uncommitted work stays
- [x] Issues view on the board: start or focus, open in the browser
- [ ] PR tracking through `gh`: the ticket moves to In Review and gets the PR link when the PR opens
- [ ] Close-out on merge: a merged PR closes the worker and deletes the branch whose tip the PR merged
- [ ] Today view: ready to merge, needs you, in progress, up next, done since yesterday
- [ ] Project filter on the Issues view (left and right)
- [ ] `tracker add` reads the token itself and stores it in the keychain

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
