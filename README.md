# trantor

Trantor is a command center for coding agents in the terminal.

When you run many agents at the same time, you lose track of them. Trantor
keeps you in one place. You talk to one orchestrator agent. The orchestrator
starts one worker for each ticket. Each worker has its own pane and its own git
worktree. Trantor tells you when a worker completes its work or needs you. When
the work is merged, trantor closes the pane and removes the worktree.

## Status

Trantor is new, and its commands can change.

- The worker lifecycle, the board and the orchestrator skill work.
- Jira works as a ticket tracker. GitHub, GitLab and Linear are not done.
- Rex is the only terminal that trantor supports at this time.
- We use trantor each day on macOS. It is written for Linux also, but we did
  not test it there.

## Requirements

You must have these items:

- macOS or Linux.
- Rust 1.89 or later, with `cargo`.
- `git`.
- Rex, the terminal multiplexer that holds the panes. Start trantor from a Rex
  pane.
- One agent CLI or more for the workers: `claude` (Claude Code), `codex` or
  `agy`. You can also give your own command.

These items are optional:

- `gh`, the GitHub CLI. Trantor uses it to find the pull request of each
  worker.
- A keychain for tracker tokens: `security` on macOS or `secret-tool` on Linux.
- A trash command: `trash` on macOS or `gio` on Linux. Trantor does not delete
  files. It moves them to the Trash.

If you want the board to move the Rex app to the pane of a worker, turn on
Remote Control in the Rex app. You find it in Settings, below General.

## Install

1. Get the source.

   ```sh
   git clone https://github.com/runlevellabs/trantor.git
   cd trantor
   ```

2. Build and install the binary.

   ```sh
   cargo install --path .
   ```

   Cargo puts `trantor` in `~/.cargo/bin`. Make sure that this directory is on
   your `PATH`.

3. Install the orchestrator skill for your agent.

   ```sh
   trantor skill install
   ```

   This command writes `~/.claude/skills/trantor/SKILL.md`. To use a different
   directory, add `--dir DIR`.

4. Make sure that the installation is correct.

   ```sh
   trantor --version
   ```

To get a new version, pull the source and do steps 2 and 3 again.

## Quick start

Do these steps in a Rex pane, in the directory of a git repository.

1. Open the board.

   ```sh
   trantor up
   ```

   The board opens at the right of your pane.

2. Write a task for a worker in a file. Tell the worker what to do, which files
   it can change, and how to prove the result.

3. Start the worker.

   ```sh
   trantor spawn api-fix --spec task.md --worktree
   ```

4. Wait for the worker.

   ```sh
   trantor wait
   ```

   The command stops when a worker has a report for you or needs you.

5. Read the report. Then look at the changes on the branch `trantor/api-fix`.

6. Close the worker.

   ```sh
   trantor close api-fix
   ```

In usual work, you do not type these commands. You ask the orchestrator, and it
uses them for you. See "The orchestrator" below.

## How trantor works

Trantor is one binary with three parts. All three parts use the same state.

- **The daemon** starts when it is necessary. It monitors the workers and
  records each change as an event.
- **The CLI** is the set of commands. The orchestrator uses these commands.
- **The board** shows each worker in each project. It puts the workers that
  need you at the top.

Trantor uses these words:

| Word | Meaning |
|---|---|
| Project | A git repository. A project can have a link to a ticket tracker. |
| Ticket | One item of work in a tracker. |
| Worker | One agent CLI in one pane. A worker has one task, one worktree and one branch. |
| Report | The file that a worker writes when it stops. |
| Event | A change in the condition of a worker. |
| Orchestrator | The agent that you talk to. It starts the workers and examines their work. |

Trantor obeys four rules:

- **Speed.** Each command gives its result immediately. The board stays smooth.
- **One place to look.** A worker does not take the focus from you. Trantor
  brings to you the things that need you.
- **The tracker has the truth.** Trantor reads tickets and moves them. It does
  not keep a second list of tasks.
- **No lost work.** Trantor moves files to the Trash. It keeps a worktree that
  has changes that are not committed. It keeps a branch that is not merged.

## Workers

Use these commands from a project directory.

```sh
trantor init                              # show the state of the project
trantor spawn api-fix --spec task.md      # start a worker
trantor spawn ui --worktree < task.md     # start a worker in its own worktree
trantor wait                              # stop until a worker needs you
trantor wait --all                        # the same, for all projects
trantor status --all                      # show each worker in each project
trantor tell api-fix "Add a test for 404" # send more instructions to a worker
trantor peek api-fix                      # show the last lines of the pane
trantor focus api-fix                     # go to the pane
trantor close api-fix                     # close the pane and clean up
trantor clean                             # clean up after closed workers
```

A worker with `--worktree` works on the branch `trantor/ID`. Its worktree is in
`.trantor/worktrees/ID` in the project. The directory `.trantor/` does not show
in `git status`.

### Reports and events

When a worker stops, it writes a report. The first line of the report gives the
status: `DONE`, `BLOCKED` or `QUESTION`.

`trantor wait` prints one line for each event:

```text
api-fix DONE /path/to/project/.trantor/workers/api-fix/report.md
ui WAITING Claude needs your permission to use Bash; run: trantor peek ui
docs QUIET screen unchanged for 4m and no report; run: trantor peek docs
```

| Event | Meaning |
|---|---|
| `DONE`, `BLOCKED`, `QUESTION` | The worker wrote a report. |
| `WAITING` | The worker is at a permission prompt. |
| `IDLE` | The worker stopped and did not write a report. |
| `QUIET` | The screen of the worker did not change for some minutes. |
| `DEAD` | The process of the worker stopped. |

Claude workers tell trantor about their condition through hooks. Thus trantor
sees `WAITING`, `IDLE` and the report immediately. For other agents, trantor
uses only `QUIET` and `DEAD`.

`trantor wait` gives each event one time. The exit code is 0 for an event, 2
for a timeout, and 3 when no worker is at work.

### Where the workers open

Workers open in a Rex session of their own, with the name `trantor-workers`.
Trantor makes this session the first time it is necessary. Your own session
does not get new tabs.

Each tab in that session holds a small number of workers, side by side. The
setting `workers.per_tab` gives the number. When a tab is full, trantor opens a
new tab. When you close a worker, the next worker uses its place.

To put workers in a different session, add `--session S` to `spawn` or `start`.

## The board

`trantor up` opens the board at the right of your pane. `trantor board` opens
it in the pane where you are.

The board has four views. Push `1`, `2`, `3` or `4`, or push Tab.

| View | What it shows |
|---|---|
| Workers | Each worker, in groups: Needs you, Working, Done, Closed. |
| Issues | The tickets of each project that has a tracker. |
| Today | The things to look at now: pull requests that are ready, workers that need you, work in progress, the next tickets. |
| Settings | The settings. You can change them here. |

Each row starts with a mark, the ticket or the name of the worker, and a title.
The last column shows the newest important fact, such as a question or the
condition of a pull request. The bottom part of the board shows the screen of
the worker that you selected, or its report.

A group of completed work with more than three rows is folded. Move to its
heading and push Enter to open it.

| Key | Effect |
|---|---|
| `j`, `k` | Move down and up. |
| Enter | Go to the pane of the worker. On a ticket with no worker, start a worker. |
| `t` | Send more instructions to the worker. |
| `x` | Close the worker. |
| `o` | Open the pull request or the ticket in the browser. |
| `s` | Get the tickets from the tracker now. |
| `a` | Show or hide closed workers. |
| `q` | Stop the board. |

## The orchestrator

The orchestrator is an agent session that uses trantor for you. The skill in
`skills/trantor/SKILL.md` tells Claude Code how to do this work.

With the skill, the agent does these things:

- It makes a plan and starts the workers.
- It waits for events in the background.
- It reads each report and examines the changes.
- It sends corrections to a worker when the work is not correct.
- It merges the work that it accepts, if you permit this.
- It tells you in a few lines what occurred.

The skill is part of the binary. Thus the installed skill always agrees with
the installed trantor.

```sh
trantor skill install                 # write ~/.claude/skills/trantor/SKILL.md
trantor skill install --dir DIR       # write DIR/trantor/SKILL.md
trantor skill show                    # print the skill
```

If you changed the skill file, `install` does not replace it. Add `--force` to
replace it. Install the skill again after each new version of trantor.

To start, open your agent in a Rex pane and ask it to orchestrate your work.

## Tickets

Trantor can read tickets from a tracker and start a worker on a ticket.

1. Connect the tracker. Trantor asks you for the API token and keeps it in the
   keychain.

   ```sh
   trantor tracker add jira --site https://yourco.atlassian.net --account you@example.com
   ```

2. Go to the repository where the tickets of a project belong. Then make the
   link.

   ```sh
   trantor link PROJ
   ```

   `PROJ` is the key of the project in the tracker. Trantor shows the tickets
   that are assigned to you or to no person. To use a different filter, add
   `--jql`.

3. Use the tickets.

   ```sh
   trantor issues                  # list the tickets; the daemon gets them each minute
   trantor start PROJ-12           # start a worker on a ticket
   trantor issue show PROJ-12      # print a ticket
   trantor issue new PROJ --title "Fix the login redirect" --body notes.md
   trantor issue comment PROJ-12 "Blocked on the API key"
   ```

`trantor start` does these things:

- It makes a worktree on the branch `trantor/PROJ-12`.
- It writes the task for the worker from the text of the ticket.
- It starts the worker.
- It moves the ticket to In Progress.

If the ticket has a worker, `trantor start` goes to the pane of that worker.

Trantor follows the pull request of each worker, if `gh` is installed. When a
pull request opens, trantor adds its address to the ticket and moves the ticket
to the review status, if the tracker has one.

Trantor closes a worker when its ticket is Done or when its pull request is
merged. It moves the worktree to the Trash and deletes the merged branch. If the
worktree has changes that are not committed, trantor keeps the worker and the
worktree. The board tells you why.

## Settings

Use `trantor config` or the Settings view of the board.

```sh
trantor config                          # show each setting
trantor config worker.effort            # show one setting
trantor config worker.effort xhigh      # change a setting
trantor config --unset worker.effort    # go back to the default
```

These settings are for you, in all projects:

| Key | Values | Default |
|---|---|---|
| `worker.provider` | `claude`, `gpt`, `gemini` | `claude` |
| `worker.model` | an exact model ID | the default of the provider |
| `worker.effort` | `medium`, `high`, `xhigh` | `high` |
| `workers.per_tab` | 1 to 8 | 4 |
| `open.target` | `pr`, `ticket` | `pr` |

`spawn` and `start` use these settings. An option on the command line, such as
`--effort`, has priority. `open.target` tells the `o` key of the board what to
open.

These settings are for one project. Thus a project at work and a project at
home can be different. `trantor config` shows them below the name of the
project.

| Key | Values | Default |
|---|---|---|
| `ticket.skills` | names of agent skills, with commas between them | none |
| `ticket.instructions` | text for the task of each ticket | none |
| `ticket.delivery` | `branch`, `pr` | `branch` |

`trantor start` writes these settings into the task of the worker.

- With `ticket.skills`, the worker uses the skills in the sequence that you
  gave.
- With `ticket.delivery` set to `branch`, the worker commits on its branch and
  does not push. The orchestrator merges the work.
- With `ticket.delivery` set to `pr`, the worker pushes its branch and opens a
  pull request. It stays with the pull request until the checks are correct and
  each automatic review has an answer. It does not merge the pull request.

A skill can make its own branch. Trantor follows the branch that the worktree
is on, and thus it finds the pull request. Trantor deletes only the branches
that it made.

### Environment of the workers

A project can give variables to each of its workers. In a value, `<root>`
becomes the root directory of the project.

```sh
trantor env set 'CARGO_TARGET_DIR=<root>/target'
trantor env                       # show the variables
trantor env unset CARGO_TARGET_DIR
```

`--env KEY=VALUE` on `spawn` or `start` has priority.

### Rules for each worker

Trantor adds a set of rules to each task. The rules tell the worker to stay in
its scope and to write a report. To add your own rules, write them in
`~/.config/trantor/protocol.md`.

### Environment variables

| Variable | Use |
|---|---|
| `TRANTOR_HOME` | The state directory. The default is `~/.local/state/trantor`. |
| `TRANTOR_TRASH` | The command that moves a path to the Trash. |
| `TRANTOR_OPENER` | The command that opens an address in the browser. |
| `TRANTOR_CLAUDE_MODEL` | The model for Claude workers, when `worker.model` is not set. |
| `TRANTOR_TRACKER_TOKEN` | The tracker token, for a computer with no keychain. |
| `TRANTOR_MIGRATE_FROM` | An old state directory to move. See "The earlier name". |

## The earlier name

Trantor had the name cogitor before. If you used cogitor, trantor moves your
state for you:

- The first command moves `~/.local/state/cogitor` to
  `~/.local/state/trantor`. Stop the old daemon first with
  `cogitor daemon stop`.
- When you open a project, trantor changes the name of `.cogitor/` to
  `.trantor/`. It does this only when each worker in the project is closed.
- `trantor clean` also deletes merged branches that start with `cogitor/`.
- A tracker keeps the keychain entry that it had, such as `cogitor-jira`.

To move a state directory from a different location, give its path in
`TRANTOR_MIGRATE_FROM` and run a command, for example `trantor status --all`.

## Develop

Read `AGENTS.md` first.

Trantor has no unit tests. The script `scripts/e2e` operates a real Rex session
from start to end, with small programs in the place of the agents. Rex must be
in operation. The script also uses `jq` and `sqlite3`.

```sh
cargo build
scripts/e2e
```

## Licence

MIT. See `LICENSE`.
