# Milestones

What is built. Open work lives in the tracker, Jira project `KAN`; see
"Trantor builds itself" in `AGENTS.md`. Each milestone ended with a live run.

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

- [x] `trantor board`: workers grouped by state, redrawn when the store changes
- [x] Live preview of the selected worker's screen, or its report once it has reported
- [x] Enter jumps to the worker's tab; `t` tells, `x` closes
- [x] `trantor hook`: Claude Code hooks report working, waiting and stopped
- [x] Waiting and idle states shown on the board and delivered by `wait`
- [x] `trantor up`: open the board beside the orchestrator's pane

## M3 Jira (core)

Jira needs a real site and token, so it is proven by live runs, not by `scripts/e2e`.

- [x] `trantor tracker add jira`: site and account in the store, token in the keychain
- [x] `Tracker` trait; Jira implementation (search, get, move to In Progress)
- [x] `trantor link KEY`: map a tracker project to a repository, with a query filter
- [x] `trantor start KEY`: worktree, branch `trantor/KEY`, spec built from the ticket, In Progress
- [x] Daemon syncs issues every minute; `trantor sync` does it now
- [x] Close-out: a ticket that reaches Done closes the worker and cleans up; uncommitted work stays
- [x] Issues view on the board: start or focus, open in the browser
