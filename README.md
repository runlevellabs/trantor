# trantor

A command center for coding agents in the terminal.

Running many agents at once gets messy: tabs pile up, tickets drift, and you
lose the thread switching between them. Trantor keeps you in one place. You
talk to one orchestrator agent. It starts a worker per ticket, each in its own
pane and worktree, tells you when one finishes or needs you, and closes the pane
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
| Worker | An agent CLI in its own pane, bound to one task, worktree and branch |
| Event | A worker state change: reported, quiet or dead |
| Backend | The terminal that hosts workers. Rex today; native terminals later |

## Principles

- **Speed is a feature.** Commands return at once; the board never stutters.
- **One place to look.** Workers never take focus. What needs you comes to you.
- **The tracker is the source of truth.** Trantor mirrors and moves tickets.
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
trantor up                                # open the board beside this pane
trantor init                              # open the project's state
trantor spawn api-fix --spec spec.md      # start a worker in a new pane
trantor spawn ui --worktree < spec.md     # isolated worktree on branch trantor/ui
trantor wait                              # block until a worker reports, dies or goes quiet
trantor status --all                      # every worker in every project
trantor tell api-fix "also cover the 404" # follow-up round, same worker
trantor peek api-fix                      # tail of the worker's screen
trantor close api-fix                     # close the pane and clean up
trantor clean                             # sweep closed workers
```

A worker ends each turn by writing a report whose first line is
`STATUS: DONE | BLOCKED | QUESTION`. `trantor wait` prints one line per event:

```text
api-fix DONE /path/to/project/.trantor/workers/api-fix/report.md
ui WAITING Claude needs your permission to use Bash; run: trantor peek ui
docs QUIET screen unchanged for 4m and no report; run: trantor peek docs
```

Claude workers report their state through hooks, so `WAITING`, `IDLE` and the
report arrive at once. Other agents fall back to `QUIET`, which fires when the
screen stops changing.

On the board: `j`/`k` move, Enter jumps to the worker's pane, `t` sends a
follow-up, `x` closes the worker, `a` shows closed workers, `q` quits.

### Orchestrator

`skills/trantor/SKILL.md` is an agent skill that turns a Claude Code session
into the command center: it starts workers, waits on them in the background,
reviews their diffs, sends fix rounds and lands accepted work, and tells you
what happened as it goes. The binary carries the skill, so the installed skill
always matches the installed trantor:

```sh
trantor skill install                 # writes ~/.claude/skills/trantor/SKILL.md
trantor skill install --dir ~/.agents/skills
trantor skill show                    # print it
```

`install` refuses to replace a skill file you changed; pass `--force` to
replace it. Run it again after upgrading trantor.

### Tickets

Store the tracker's API token in the keychain, then connect it and map a
project key to a repository:

```sh
security add-generic-password -U -s trantor-jira -a you@example.com -w "$(pbpaste)"
trantor tracker add jira --site https://yourco.atlassian.net --account you@example.com
trantor link KAN                # run in the repository KAN's tickets belong to
trantor issues                  # cached issues; the daemon refreshes them every minute
trantor start KAN-12            # worktree, branch trantor/KAN-12, spec from the ticket, In Progress
trantor issue new KAN --title "Fix the login redirect" --body notes.md   # or pipe the description
trantor issue show KAN-12       # title, status, assignee, URL and description
trantor issue comment KAN-12 "Blocked on the API key"
```

`trantor start` on a ticket that already has a worker jumps to its pane. When a
ticket reaches Done, trantor closes the worker's pane, sends a clean worktree to
the Trash and deletes the merged branch. A worktree with uncommitted work
stays, and the board says why.

`trantor link` shows issues assigned to you or to nobody; `--jql` sets another
filter. On the board, `2` or Tab opens the Issues view: Enter starts or
focuses, `o` opens the issue's pull request (or the ticket, see `open.target`
below), `s` syncs now.

### Settings

```sh
trantor config                          # every setting; defaults are marked
trantor config worker.effort            # print one
trantor config worker.model claude-opus-5-5
trantor config --unset worker.model     # back to the default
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
provider. `TRANTOR_CLAUDE_MODEL` still sets the Claude model when
`worker.model` is unset. On the board, `4` opens the Settings view: `←`/`→`
or Enter change a value, Enter on the model edits it, and an empty model
restores the default.

Three settings belong to a project rather than to you, so work and home
repositories can differ. `trantor config` lists them under the project's name
and reads or changes them for the current project, or the one `-p DIR` names:

| Key | Values | Default |
|---|---|---|
| `ticket.skills` | skill names separated by commas, in the order to use them | none |
| `ticket.instructions` | text added to every ticket's spec | none |
| `ticket.delivery` | `branch`, `pr` | `branch` |

`trantor start` writes them into the ticket's spec. The worker is told to
invoke the skills itself, in order. With `branch` it commits on its branch and
the orchestrator lands the work; with `pr` it pushes, opens a pull request,
stays with it until the checks pass and automatic reviews are answered, and
reports DONE with the URL. It never merges unless the ticket says so. Trantor
follows the branch the worktree is on, so a skill may make or rename the
branch and the pull request is still found; cleanup still deletes only
`trantor/` branches and leaves one a skill made. The Settings view shows a
section for each project with a linked tracker.

Workers open in a Rex session of their own, `trantor-workers`, which trantor
creates in the background the first time it needs one; your own session gains
no tabs. Each tab there holds up to `workers.per_tab` workers, tiled side by
side, and tabs are named `workers 1`, `workers 2` and so on. A new worker takes
the first free place, so closing one frees room for the next. `--session S` on
`spawn` or `start` tiles workers into session S instead.

The macOS `security` prompt cuts a pasted secret at 128 characters, which is
shorter than an Atlassian token; pass the token as shown instead.

### Environment

| Variable | Use |
|---|---|
| `TRANTOR_HOME` | State directory (default `~/.local/state/trantor`) |
| `TRANTOR_TRASH` | Command that moves a path to the Trash (default `trash`, then `gio trash`) |
| `TRANTOR_CLAUDE_MODEL` | Default model for Claude workers when `worker.model` is unset |
| `TRANTOR_OPENER` | Command the board's `o` key opens URLs with (default `open`, then `xdg-open`) |
| `TRANTOR_TRACKER_TOKEN` | Tracker token, for machines without a keychain |
| `TRANTOR_MIGRATE_FROM` | An old state directory to move into an empty state directory; see below |

Extra rules for every worker go in `~/.config/trantor/protocol.md`; trantor
appends them to each spec.

Variables every worker in a project should get go in the project's defaults.
`<root>` in a value becomes the project root, so worktrees can share one build
directory. `--env KEY=VALUE` on `spawn` or `start` wins over a default.

```sh
trantor env set 'CARGO_TARGET_DIR=<root>/target'
trantor env                     # list the defaults
trantor env unset CARGO_TARGET_DIR
```

### Coming from cogitor

Trantor used to be called cogitor, and it carries the old state over:

- The first command moves `~/.local/state/cogitor` to
  `~/.local/state/trantor` and renames `cogitor.db` to `trantor.db`, if the
  new directory is missing or empty. It refuses while the old daemon runs;
  stop it with `cogitor daemon stop` first.
- To bring over an old state directory by hand, name it in
  `TRANTOR_MIGRATE_FROM`. Trantor moves it the same way into its own state
  directory (`TRANTOR_HOME` or the default), if that is still empty:
  `TRANTOR_MIGRATE_FROM=/path/to/old/state trantor status --all`.
- Opening a project (`init`, `spawn`, `start`, `env` and the like) renames
  its `.cogitor/` to `.trantor/`, repairs the git worktrees inside it and
  updates the workers' recorded paths. An open worker still runs in the old
  path, so the move waits until every worker in the project is closed; until
  then trantor keeps using `.cogitor/`.
- Cleanup deletes merged `cogitor/` branches as well as `trantor/` ones.
- Without `~/.config/trantor/protocol.md`, trantor reads
  `~/.config/cogitor/protocol.md`.
- A tracker keeps the keychain service it was added with, such as
  `cogitor-jira`; a new one defaults to `trantor-jira`.

## Develop

Read `AGENTS.md` first. There are no unit tests; `scripts/e2e` drives a real
terminal session end to end.
