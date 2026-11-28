# cogitor

A command center for coding agents in the terminal.

Running many agents at once gets messy: tabs pile up, tickets drift, and you
lose the thread switching between them. Cogitor keeps you in one place. You
talk to one orchestrator agent. It starts a worker per ticket, each in its own
tab and worktree, tells you when one finishes or needs you, and closes the tab
and the worktree when the work has merged.

Status: early. The worker lifecycle and the board work on Rex. The tracker
integrations are next; see `TASKS.md`.

## How it fits together

One binary, three faces over one state store:

- **Daemon.** Starts on demand. Watches workers and turns what it sees into
  events.
- **CLI.** What the orchestrator agent calls: `spawn`, `wait`, `tell`, `peek`,
  `status`, `close`, `clean`.
- **Board.** A terminal UI over the same state: every worker in every project,
  grouped by what needs you, with a live view of the selected worker.

| Term | Meaning |
|---|---|
| Project | A repository, plus its tracker mapping |
| Task | A ticket in Jira, GitHub, GitLab or Linear, or a local ad-hoc task |
| Worker | An agent CLI in its own tab, bound to one task, worktree and branch |
| Event | A worker state change: reported, quiet or dead |
| Backend | The terminal that hosts workers. Rex today; native terminals later |

## Principles

- **Speed is a feature.** Commands return at once; the board never stutters.
- **One place to look.** Workers never take focus. What needs you comes to you.
- **The tracker is the source of truth.** Cogitor mirrors and moves tickets.
- **Never destroy work.** Removal goes to the Trash. Dirty worktrees and
  unmerged branches stay.

## Install

```sh
cargo install --path .
```

Needs `git` and a supported terminal backend (Rex today).
Workers run whichever agent CLI you route them to: `claude`, `codex`, `agy` or
your own command.

## Use

Run these from a project directory, inside a Rex pane.

```sh
cogitor up                                # open the board beside this pane
cogitor init                              # open the project's state
cogitor spawn api-fix --spec spec.md      # start a worker in a new tab
cogitor spawn ui --worktree < spec.md     # isolated worktree on branch cogitor/ui
cogitor wait                              # block until a worker reports, dies or goes quiet
cogitor status --all                      # every worker in every project
cogitor tell api-fix "also cover the 404" # follow-up round, same worker
cogitor peek api-fix                      # tail of the worker's screen
cogitor close api-fix                     # close the tab and clean up
cogitor clean                             # sweep closed workers
```

A worker ends each turn by writing a report whose first line is
`STATUS: DONE | BLOCKED | QUESTION`. `cogitor wait` prints one line per event:

```text
api-fix DONE /path/to/project/.cogitor/workers/api-fix/report.md
ui WAITING Claude needs your permission to use Bash; run: cogitor peek ui
docs QUIET screen unchanged for 4m and no report; run: cogitor peek docs
```

Claude workers report their state through hooks, so `WAITING`, `IDLE` and the
report arrive at once. Other agents fall back to `QUIET`, which fires when the
screen stops changing.

On the board: `j`/`k` move, Enter jumps to the worker's tab, `t` sends a
follow-up, `x` closes the worker, `a` shows closed workers, `q` quits.

### Environment

| Variable | Use |
|---|---|
| `COGITOR_HOME` | State directory (default `~/.local/state/cogitor`) |
| `COGITOR_TRASH` | Command that moves a path to the Trash (default `trash`, then `gio trash`) |
| `COGITOR_CLAUDE_MODEL` | Default model for Claude workers |

Extra rules for every worker go in `~/.config/cogitor/protocol.md`; cogitor
appends them to each spec.

## Develop

Read `AGENTS.md` first. There are no unit tests; `scripts/e2e` drives a real
terminal session end to end.
