# AGENTS.md

Rules for agents working on cogitor. Read `README.md` for what the tool does
and `TASKS.md` for what to build next.

## What this is

Cogitor is a command center for coding agents. One orchestrator session runs
many workers, each in its own terminal tab, and one board shows what every
worker is doing. Tickets come from Jira, GitHub issues, GitLab issues and
Linear, and finished work cleans up after itself.

## Principles

1. **Speed is a feature.** Every command returns at once and the board never
   stutters. Measure before adding a dependency, a subprocess or a network call
   to a hot path. Rust, no async runtime until something needs one.
2. **One place to look.** The user stays in one thread and one board. A worker
   never takes focus. Anything that needs the user shows up on the board and in
   the orchestrator's thread.
3. **The tracker is the source of truth.** A task is a ticket. Cogitor mirrors
   ticket state and moves it; it does not keep a second task list.
4. **Terminals sit behind a trait.** Rex is the first backend. Native terminals
   come after the MVP. Nothing outside `src/mux/` may call `rex` or assume Rex
   IDs mean anything.
5. **Never destroy work.** Removal goes to the Trash, never `rm`. A worktree
   with uncommitted changes and a branch with unmerged commits always stay.
6. **Tasks over documents.** No ADRs and no long specs. A change starts from a
   ticket, small enough to finish and run live.

## Rules

- **No unit tests.** Prove a change with `scripts/e2e` or a live run, and say
  which one you ran. Extend `scripts/e2e` when you add behaviour it can reach.
- **No comments**, unless the code holds a trap a careful reader would fall
  into. Explain the trap in one or two lines. Help text on CLI flags is not a
  comment.
- **Keep CI out.** No GitHub Actions beyond what the user asks for.
- **Few dependencies.** Add one only when it removes real code.
- **Match the layout.** One binary crate. Modules, not crates, until a module
  needs its own build.
- A worker on a ticket commits on its own branch, with the ticket key at the
  start of each subject. Never push, merge or open a pull request unless the
  task says so.

## Layout

```text
src/main.rs       CLI surface and dispatch
src/store.rs      SQLite state: projects, workers, events, settings
src/settings.rs   user settings: keys, defaults, allowed values, cogitor config
src/project.rs    project root and the per-project .cogitor/ directory
src/worker.rs     spawn, tell, peek, key, wait, status, close
src/agent.rs      how each agent CLI is launched
src/cleanup.rs    worktree, branch and state cleanup
src/daemon.rs     background loop that turns reports and pane state into events
src/tracker.rs    the Tracker trait and the Jira client
src/task.rs       tracker commands, starting a worker on a ticket, pull requests, close-out
src/hook.rs       state changes reported by agent CLI hooks
src/skill.rs      the orchestrator skill compiled into the binary
src/board.rs      the board TUI
src/git.rs        git calls, argv only
src/util.rs       time, paths, subprocess and table helpers
src/mux/          terminal backends behind the Backend trait
scripts/e2e       live end-to-end run against a real Rex session
```

State lives in two places. `~/.local/state/cogitor/` (or `$COGITOR_HOME`) holds
the database every project shares. `<project>/.cogitor/` holds specs, reports,
worktrees and the ledger; it ignores itself in git.

## Build and run

```sh
cargo build
scripts/e2e            # needs a running Rex; uses a throwaway repo and state
```

`scripts/e2e` creates a Rex session of its own, runs its tabs there and kills
that session when it exits, pass or fail. It never touches your session, so
several runs can go at once.

## Cogitor builds itself

Open work lives in the tracker, not in this repository: Jira project `KAN`.
`TASKS.md` lists finished milestones only; do not edit it on a ticket branch,
because every other ticket branch would conflict with you.

You are probably a worker that the installed cogitor started, in a worktree
under `.cogitor/worktrees/`. The live daemon, board and other workers run
from that installed build and share one state directory. Keep your build away
from it:

- Build and test with debug builds (`cargo build`, `cargo run`). A debug build
  keeps its state in a throwaway directory, so it cannot touch live workers.
- Never run a release build of your branch, and never set `COGITOR_HOME` to
  the live state directory.
- Never run `cogitor` from `PATH` to close, tell or clean workers. That is
  the orchestrator's job.
- A schema change is a new entry at the end of `MIGRATIONS`. Never edit an
  entry that has shipped.
