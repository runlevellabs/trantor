# cogitor

A command center for coding agents in the terminal.

Running many agents at once gets messy: tabs pile up, tickets drift, and you
lose the thread switching between them. Cogitor keeps you in one place. You
talk to one orchestrator agent. It starts a worker per ticket, each in its own
tab and worktree, tells you when one finishes or needs you, and closes the tab
and the worktree when the work has merged.

Status: early. The worker lifecycle, the board and Jira work on Rex. Pull
request tracking and more trackers are next; see `TASKS.md`.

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

### Orchestrator

`skills/cogitor/SKILL.md` is an agent skill that turns a Claude Code session
into the command center: it starts workers, waits on them in the background,
reviews their diffs, sends fix rounds and lands accepted work, and tells you
what happened as it goes. The binary carries the skill, so the installed skill
always matches the installed cogitor:

```sh
cogitor skill install                 # writes ~/.claude/skills/cogitor/SKILL.md
cogitor skill install --dir ~/.agents/skills
cogitor skill show                    # print it
```

`install` refuses to replace a skill file you changed; pass `--force` to
replace it. Run it again after upgrading cogitor.

### Tickets

Store the tracker's API token in the keychain, then connect it and map a
project key to a repository:

```sh
security add-generic-password -U -s cogitor-jira -a you@example.com -w "$(pbpaste)"
cogitor tracker add jira --site https://yourco.atlassian.net --account you@example.com
cogitor link KAN                # run in the repository KAN's tickets belong to
cogitor issues                  # cached issues; the daemon refreshes them every minute
cogitor start KAN-12            # worktree, branch cogitor/KAN-12, spec from the ticket, In Progress
cogitor issue new KAN --title "Fix the login redirect" --body notes.md   # or pipe the description
cogitor issue show KAN-12       # title, status, assignee, URL and description
cogitor issue comment KAN-12 "Blocked on the API key"
```

`cogitor start` on a ticket that already has a worker jumps to its tab. When a
ticket reaches Done, cogitor closes the worker's tab, sends a clean worktree to
the Trash and deletes the merged branch. A worktree with uncommitted work
stays, and the board says why.

`cogitor link` shows issues assigned to you or to nobody; `--jql` sets another
filter. On the board, `2` or Tab opens the Issues view: Enter starts or
focuses, `o` opens the issue's pull request (or the ticket, see `open.target`
below), `s` syncs now.

### Settings

```sh
cogitor config                          # every setting; defaults are marked
cogitor config worker.effort            # print one
cogitor config worker.model claude-opus-5-5
cogitor config --unset worker.model     # back to the default
```

| Key | Values | Default |
|---|---|---|
| `worker.provider` | `claude`, `gpt`, `gemini` | `claude` |
| `worker.model` | an exact model ID | the provider's default |
| `worker.effort` | `medium`, `high`, `xhigh` | `high` (gpt and gemini: the CLI's own) |
| `workers.per_tab` | 1 to 8 | 4 |
| `open.target` | `pr`, `ticket` | `pr` |

`spawn` and `start` use these when `--provider`, `--model` or `--effort` is
missing; a flag always wins. The model and effort apply only to the configured
provider. `COGITOR_CLAUDE_MODEL` still sets the Claude model when
`worker.model` is unset. On the board, `4` opens the Settings view: `←`/`→`
or Enter change a value, Enter on the model edits it, and an empty model
restores the default.

The macOS `security` prompt cuts a pasted secret at 128 characters, which is
shorter than an Atlassian token; pass the token as shown instead.

### Environment

| Variable | Use |
|---|---|
| `COGITOR_HOME` | State directory (default `~/.local/state/cogitor`) |
| `COGITOR_TRASH` | Command that moves a path to the Trash (default `trash`, then `gio trash`) |
| `COGITOR_CLAUDE_MODEL` | Default model for Claude workers when `worker.model` is unset |
| `COGITOR_OPENER` | Command the board's `o` key opens URLs with (default `open`, then `xdg-open`) |
| `COGITOR_TRACKER_TOKEN` | Tracker token, for machines without a keychain |

Extra rules for every worker go in `~/.config/cogitor/protocol.md`; cogitor
appends them to each spec.

Variables every worker in a project should get go in the project's defaults.
`<root>` in a value becomes the project root, so worktrees can share one build
directory. `--env KEY=VALUE` on `spawn` or `start` wins over a default.

```sh
cogitor env set 'CARGO_TARGET_DIR=<root>/target'
cogitor env                     # list the defaults
cogitor env unset CARGO_TARGET_DIR
```

## Develop

Read `AGENTS.md` first. There are no unit tests; `scripts/e2e` drives a real
terminal session end to end.
