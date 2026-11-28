mod agent;
mod board;
mod cleanup;
mod daemon;
mod git;
mod hook;
mod mux;
mod project;
mod settings;
mod skill;
mod store;
mod task;
mod tracker;
mod util;
mod worker;

use std::env;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use project::Project;
use store::{Scope, Store, Worker};

#[derive(Parser)]
#[command(
    name = "trantor",
    version,
    about = "A command center for coding agents in the terminal"
)]
struct Cli {
    /// Act on the project at DIR instead of the current directory
    #[arg(short, long, global = true, value_name = "DIR")]
    project: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create or reopen this project's state and list its workers
    Init,
    /// Start a worker in a new pane; the spec comes from --spec or stdin
    Spawn(SpawnArgs),
    /// Block until a worker reports, dies or goes quiet.
    /// Exit 0 = something to handle, 2 = timeout, 3 = nobody working
    Wait {
        /// Give up after this long (seconds, Nm or Nh)
        #[arg(long = "for", value_name = "D", default_value = "30m")]
        limit: String,
        /// Watch every project, not only this one
        #[arg(long)]
        all: bool,
        ids: Vec<String>,
    },
    /// Send follow-up instructions to a worker (argument or stdin)
    Tell { id: String, message: Vec<String> },
    /// Print the tail of a worker's screen
    Peek {
        id: String,
        #[arg(default_value_t = 40)]
        lines: usize,
    },
    /// Press keys in a worker's pane (enter, esc, ctrl+c, ...)
    Key {
        id: String,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Go to a worker's pane
    Focus { id: String },
    /// List workers and their state
    Status {
        /// Every project, not only this one
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Close workers and clean up: a clean worktree goes to Trash, a merged branch is deleted
    Close {
        /// Skip the cleanup
        #[arg(long)]
        keep: bool,
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Clean up every closed worker and move old worker state to Trash
    Clean {
        #[arg(long, short = 'n')]
        dry_run: bool,
        #[arg(long, value_name = "N", default_value_t = 7)]
        state_days: i64,
    },
    /// Print the project's state directory
    Dir,
    /// Connect a ticket tracker
    Tracker {
        #[command(subcommand)]
        cmd: TrackerCmd,
    },
    /// Map a tracker project key (such as PROJ) to this repository
    Link {
        key: String,
        /// Extra filter in the tracker's query language; '' for none
        #[arg(long, value_name = "QUERY")]
        jql: Option<String>,
        #[arg(long, value_name = "ID")]
        tracker: Option<i64>,
    },
    /// Refresh the cached issues from every tracker now
    Sync,
    /// List cached issues
    Issues {
        /// Every project, not only this one
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// File, read or comment on one ticket
    Issue {
        #[command(subcommand)]
        cmd: IssueCmd,
    },
    /// Start a worker on a ticket: worktree, branch, In Progress, spec from the ticket
    Start(StartArgs),
    /// List the variables every worker in this project gets; <root> is the project root
    Env {
        #[command(subcommand)]
        cmd: Option<EnvCmd>,
    },
    /// List the settings, print one (KEY) or change one (KEY VALUE); ticket.* keys belong to this project
    Config {
        /// Restore this setting to its default
        #[arg(long, value_name = "KEY", conflicts_with_all = ["key", "value"])]
        unset: Option<String>,
        key: Option<String>,
        value: Option<String>,
    },
    /// Show every worker in every project, live
    Board,
    /// Open the board beside this pane
    Up,
    /// Record a worker state change; called by agent CLI hooks
    #[command(hide = true)]
    Hook,
    /// Manage the background daemon
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCmd,
    },
    /// Print or install the orchestrator skill built into this binary
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Print the skill
    Show,
    /// Write DIR/trantor/SKILL.md
    Install {
        /// Skills directory [default: ~/.claude/skills]
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Replace a skill file that differs from this version's
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum TrackerCmd {
    /// Add or update a tracker; for jira, asks for the token (or reads a piped one) if the keychain has none that works
    Add {
        /// jira, or file for a JSON list of issues on disk
        #[arg(value_parser = ["jira", "file"])]
        kind: String,
        /// The Jira site URL, or the path of the issues file
        #[arg(long, value_name = "URL")]
        site: String,
        /// The login the token belongs to
        #[arg(long)]
        account: String,
        /// Keychain service that holds the token
        #[arg(long, value_name = "SERVICE")]
        keychain: Option<String>,
    },
    Ls,
}

#[derive(Subcommand)]
enum IssueCmd {
    /// File a ticket in a linked project and print its key and URL
    New {
        /// Linked project key, such as PROJ
        key: String,
        #[arg(long)]
        title: String,
        /// Description file (otherwise read from stdin)
        #[arg(long, value_name = "FILE")]
        body: Option<PathBuf>,
        /// Issue type
        #[arg(long = "type", value_name = "TYPE", default_value = "Task")]
        kind: String,
    },
    /// Print a ticket's title, status, assignee, URL and description
    Show { key: String },
    /// Comment on a ticket (argument or stdin)
    Comment { key: String, text: Vec<String> },
}

#[derive(Args)]
struct StartArgs {
    /// Ticket key, such as PROJ-12
    key: String,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    effort: Option<String>,
    #[arg(long, value_name = "MODE")]
    permission: Option<String>,
    #[arg(long, value_name = "CMD")]
    command: Option<String>,
    #[arg(long)]
    session: Option<String>,
    /// Set a variable in the worker's environment (repeatable); wins over trantor env
    #[arg(long, value_name = "KEY=VALUE")]
    env: Vec<String>,
    #[arg(long, value_name = "D", default_value = "4m")]
    quiet: String,
    /// Leave the ticket's status alone
    #[arg(long)]
    keep_status: bool,
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Give every new worker in this project these variables
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        pairs: Vec<String>,
    },
    /// Stop giving new workers these variables
    Unset {
        #[arg(required = true)]
        keys: Vec<String>,
    },
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run in the foreground
    Run,
    Status,
    Stop,
}

#[derive(Args)]
struct SpawnArgs {
    id: String,
    /// claude, gpt or gemini [default: setting worker.provider]
    #[arg(long)]
    provider: Option<String>,
    /// Exact model ID [default: setting worker.model, else the provider's]
    #[arg(long)]
    model: Option<String>,
    /// [default: setting worker.effort]
    #[arg(long)]
    effort: Option<String>,
    /// Task spec file (otherwise read from stdin)
    #[arg(long, value_name = "FILE")]
    spec: Option<PathBuf>,
    /// Working directory (default: the project root)
    #[arg(long, value_name = "DIR")]
    cwd: Option<PathBuf>,
    /// Give the worker its own git worktree on branch trantor/ID
    #[arg(long)]
    worktree: bool,
    /// Permission mode passed to the agent CLI
    #[arg(long, value_name = "MODE")]
    permission: Option<String>,
    /// Set a variable in the worker's environment (repeatable); wins over trantor env
    #[arg(long, value_name = "KEY=VALUE")]
    env: Vec<String>,
    /// Run this shell command as the worker instead of a known agent CLI
    #[arg(long, value_name = "CMD")]
    command: Option<String>,
    /// Rex session to open the worker in (default: trantor-workers, made on first use)
    #[arg(long)]
    session: Option<String>,
    /// Report the worker quiet after its screen is unchanged this long
    #[arg(long, value_name = "D", default_value = "4m")]
    quiet: String,
}

struct Ctx {
    store: Store,
    cwd: PathBuf,
}

impl Ctx {
    fn project(&self) -> Result<Project> {
        project::open(&self.store, &self.cwd)
    }

    fn known(&self) -> Result<Option<Project>> {
        project::known(&self.store, &self.cwd)
    }

    fn worker(&self, name: &str) -> Result<Worker> {
        if let Some(p) = self.known()?
            && let Some(w) = self.store.worker(p.id, name)?
        {
            return Ok(w);
        }
        let mut found = self.store.workers_named(name)?;
        match found.len() {
            0 => bail!("no such worker: {name} (see: trantor status --all)"),
            1 => Ok(found.remove(0)),
            _ => bail!(
                "worker {name} exists in several projects ({}); pass --project DIR",
                found
                    .iter()
                    .map(|w| w.project.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn run() -> Result<u8> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            // clap exits 2 on a usage error, which `wait` already uses for a
            // timeout; an orchestrator must be able to tell them apart.
            let _ = e.print();
            return Ok(if e.use_stderr() { 64 } else { 0 });
        }
    };
    // Old state can move only into an empty state directory, so this runs
    // before anything, the daemon included, creates files there.
    if !matches!(cli.cmd, Cmd::Skill { .. } | Cmd::Hook) {
        store::carry_over()?;
    }
    match &cli.cmd {
        Cmd::Daemon { cmd } => {
            match cmd {
                DaemonCmd::Run => daemon::run()?,
                DaemonCmd::Status => daemon::status(),
                DaemonCmd::Stop => daemon::stop()?,
            }
            return Ok(0);
        }
        // A broken hook must never stop the agent that called it.
        Cmd::Hook => {
            let _ = store::carry_over().and_then(|()| hook::run());
            return Ok(0);
        }
        Cmd::Skill { cmd } => {
            return match cmd {
                SkillCmd::Show => {
                    skill::show();
                    Ok(0)
                }
                SkillCmd::Install { dir, force } => skill::install(dir.clone(), *force),
            };
        }
        _ => daemon::ensure()?,
    }

    let ctx = Ctx {
        store: Store::open()?,
        cwd: match cli.project {
            Some(dir) => dir,
            None => env::current_dir()?,
        },
    };
    let store = &ctx.store;

    match cli.cmd {
        Cmd::Init => worker::init(store, &ctx.project()?)?,
        Cmd::Spawn(a) => worker::spawn(
            store,
            &ctx.project()?,
            worker::SpawnOpts {
                quiet: util::parse_duration(&a.quiet)?,
                id: a.id,
                provider: a.provider,
                model: a.model,
                effort: a.effort,
                permission: a.permission,
                command: a.command,
                spec: a.spec,
                spec_text: None,
                cwd: a.cwd,
                worktree: a.worktree,
                branch: None,
                task: None,
                env: a.env,
                session: a.session,
            },
        )?,
        Cmd::Wait { limit, all, ids } => {
            let limit = util::parse_duration(&limit)?;
            let project_id = if all {
                None
            } else if ids.is_empty() {
                match ctx.known()? {
                    Some(p) => Some(p.id),
                    None => {
                        println!("no working workers");
                        return Ok(3);
                    }
                }
            } else {
                let mut owner = None;
                for id in &ids {
                    let w = ctx.worker(id)?;
                    if owner.is_some_and(|o| o != w.project_id) {
                        bail!("those workers belong to different projects; use --all");
                    }
                    owner = Some(w.project_id);
                }
                owner
            };
            let scope = Scope {
                project_id,
                names: ids,
            };
            return worker::wait(store, &scope, limit, all);
        }
        Cmd::Tell { id, message } => {
            let text = if message.is_empty() {
                piped("no message: pass it as an argument or on stdin")?
            } else {
                message.join(" ")
            };
            worker::tell(store, &ctx.worker(&id)?, &text)?;
        }
        Cmd::Peek { id, lines } => worker::peek(&ctx.worker(&id)?, lines)?,
        Cmd::Key { id, keys } => worker::key(store, &ctx.worker(&id)?, &keys)?,
        Cmd::Focus { id } => worker::focus(&ctx.worker(&id)?)?,
        Cmd::Status { all, json } => {
            if all {
                worker::status(store, None, json)?;
            } else {
                match ctx.known()? {
                    Some(p) => worker::status(store, Some(&p), json)?,
                    None if json => println!("[]"),
                    None => println!("no workers yet"),
                }
            }
        }
        Cmd::Close { keep, ids } => {
            let workers = ids
                .iter()
                .map(|id| ctx.worker(id))
                .collect::<Result<Vec<_>>>()?;
            worker::close(store, &workers, keep)?;
        }
        Cmd::Clean {
            dry_run,
            state_days,
        } => cleanup::clean(store, &ctx.project()?, dry_run, state_days)?,
        Cmd::Dir => println!("{}", ctx.project()?.dir().display()),
        Cmd::Tracker { cmd } => match cmd {
            TrackerCmd::Add {
                kind,
                site,
                account,
                keychain,
            } => {
                let site = match kind.as_str() {
                    "file" => std::path::absolute(&site)?.display().to_string(),
                    _ => site.trim_end_matches('/').to_string(),
                };
                let stored = store
                    .trackers()?
                    .into_iter()
                    .find(|t| t.account.kind == kind && t.account.site == site)
                    .map(|t| t.account.secret);
                task::add(
                    store,
                    tracker::Account {
                        secret: keychain
                            .or(stored)
                            .unwrap_or_else(|| format!("trantor-{kind}")),
                        site,
                        kind,
                        account,
                    },
                )?
            }
            TrackerCmd::Ls => task::list(store)?,
        },
        Cmd::Link { key, jql, tracker } => {
            task::link(store, &ctx.project()?, &key.to_uppercase(), jql, tracker)?
        }
        Cmd::Sync => println!("{} issue(s) cached", task::sync(store)?),
        Cmd::Issues { all, json } => {
            let project = if all { None } else { ctx.known()? };
            task::issues(store, project.as_ref(), json)?;
        }
        Cmd::Issue { cmd } => match cmd {
            IssueCmd::New {
                key,
                title,
                body,
                kind,
            } => {
                let body = match body {
                    Some(path) => std::fs::read_to_string(&path)
                        .with_context(|| format!("could not read {}", path.display()))?,
                    None => piped("no description: pass --body FILE or pipe it on stdin")?,
                };
                task::create(store, &key, &kind, &title, &body)?
            }
            IssueCmd::Show { key } => task::show(store, &key)?,
            IssueCmd::Comment { key, text } => {
                let text = if text.is_empty() {
                    piped("no comment: pass it as an argument or on stdin")?
                } else {
                    text.join(" ")
                };
                task::comment(store, &key, &text)?
            }
        },
        Cmd::Start(a) => task::start(
            store,
            &a.key,
            task::StartOpts {
                quiet: util::parse_duration(&a.quiet)?,
                provider: a.provider,
                model: a.model,
                effort: a.effort,
                permission: a.permission,
                command: a.command,
                session: a.session,
                env: a.env,
                keep_status: a.keep_status,
            },
        )?,
        Cmd::Env { cmd } => {
            let project = ctx.project()?;
            match cmd {
                None => worker::env_list(store, &project)?,
                Some(EnvCmd::Set { pairs }) => worker::env_set(store, &project, &pairs)?,
                Some(EnvCmd::Unset { keys }) => worker::env_unset(store, &project, &keys)?,
            }
        }
        Cmd::Config { unset, key, value } => settings::config(
            store,
            ctx.known()?.as_ref(),
            key.as_deref(),
            value.as_deref(),
            unset.as_deref(),
        )?,
        Cmd::Board => board::run()?,
        Cmd::Up => worker::up()?,
        Cmd::Daemon { .. } | Cmd::Hook | Cmd::Skill { .. } => unreachable!(),
    }
    Ok(0)
}

fn piped(missing: &str) -> Result<String> {
    if std::io::stdin().is_terminal() {
        bail!("{missing}");
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

fn main() -> ExitCode {
    // println! panics when a reader such as `head` closes the pipe. Restoring
    // SIGPIPE instead would also kill trantor on a write to a child or a socket.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info
            .payload_as_str()
            .is_some_and(|m| m.starts_with("failed printing to stdout") && m.contains("Broken pipe"))
        {
            std::process::exit(0);
        }
        report(info);
    }));
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("trantor: {e:#}");
            ExitCode::from(1)
        }
    }
}
