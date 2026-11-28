use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent;
use crate::cleanup;
use crate::daemon;
use crate::git::git;
use crate::mux::{self, PaneState, Place, Spawn};
use crate::project::Project;
use crate::settings;
use crate::store::{NewWorker, Scope, Store, Worker};
use crate::util::{age, now, table, valid_id};

const PROTOCOL: &str = "
---

## Worker protocol

You are worker `{id}`. An orchestrator agent assigned this task and will review
your work. The human talks to the orchestrator, not to you.

- Work only in `{cwd}` and only inside the scope the spec gives you.
- Do not commit, push, open pull requests or message anyone unless the spec says so.
- Do not rename, focus or rearrange the terminal session, its tabs or its
  panes, even if your environment suggests naming the session. They belong to
  the user.
- If you need a decision or cannot proceed, stop and report instead of guessing.
- Nobody watches your pane: a confirmation prompt stops you until the
  orchestrator notices. Do not raise one. Never run a command that discards
  work (`git restore`, `git checkout --`, `git reset --hard`, `git clean`,
  `git stash drop`, `rm`); undo your own edits by editing, and move files you
  no longer need to the Trash.
- If a tool call is denied, do not retry it or work around it. Take another
  route, or report BLOCKED with the exact command.
- End every turn by writing your report to `{report}`, replacing any earlier
  report at that path. The orchestrator only learns you have stopped when
  that file appears, so write it last, after all other work.
{extra}
Report format:

```text
STATUS: DONE | BLOCKED | QUESTION
SUMMARY: <one or two sentences>

## Changes
<by file>

## Evidence
<each success criterion, the exact command you ran and its result>

## Open items
<deviations, risks, questions; \"none\" if none>
```

The first line must be the STATUS line. Keep the report short; no file or log dumps.
";

pub fn report_path(w: &Worker) -> PathBuf {
    Project::of(w).worker_dir(&w.name).join("report.md")
}

fn read_report(path: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let status = lines.next()?.strip_prefix("STATUS:")?.trim().to_string();
    let summary = lines
        .find_map(|l| l.strip_prefix("SUMMARY:"))
        .unwrap_or_default()
        .trim()
        .to_string();
    (!status.is_empty()).then_some((status, summary))
}

pub fn mark_reported(store: &Store, w: &Worker) -> Result<bool> {
    let path = report_path(w);
    let Some((status, summary)) = read_report(&path) else {
        return Ok(false);
    };
    store.transition(
        w.id,
        &[
            ("status", &"reported"),
            ("report_status", &status),
            ("activity", &""),
            ("note", &summary),
        ],
        "reported",
        &format!("{status} {}", path.display()),
    )?;
    Ok(true)
}

fn write_hooks(path: &Path) -> Result<()> {
    let exe = env::current_exe()?;
    let run = serde_json::json!([{ "hooks": [{
        "type": "command",
        "command": format!("'{}' hook", exe.display()),
        "timeout": 5
    }] }]);
    let hooks = serde_json::json!({ "hooks": {
        "UserPromptSubmit": run,
        "PostToolUse": run,
        "Notification": run,
        "Stop": run
    } });
    fs::write(path, serde_json::to_string_pretty(&hooks)?)?;
    Ok(())
}

pub struct SpawnOpts {
    pub id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub command: Option<String>,
    pub spec: Option<PathBuf>,
    pub spec_text: Option<String>,
    pub cwd: Option<PathBuf>,
    pub worktree: bool,
    pub branch: Option<String>,
    pub task: Option<(i64, String)>,
    pub env: Vec<String>,
    pub session: Option<String>,
    pub quiet: i64,
}

pub fn parse_env(pair: &str) -> Result<(String, String)> {
    let (key, value) = pair
        .split_once('=')
        .filter(|(k, _)| valid_env_key(k))
        .with_context(|| format!("--env needs KEY=VALUE, got: {pair}"))?;
    Ok((key.to_string(), value.to_string()))
}

fn valid_env_key(k: &str) -> bool {
    !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn env_list(store: &Store, project: &Project) -> Result<()> {
    let vars = store.env_defaults(project.id)?;
    if vars.is_empty() {
        println!("no environment defaults; set one with: trantor env set KEY=VALUE");
    }
    for (k, v) in vars {
        println!("{k}={v}");
    }
    Ok(())
}

pub fn env_set(store: &Store, project: &Project, pairs: &[String]) -> Result<()> {
    let vars = pairs
        .iter()
        .map(|p| parse_env(p))
        .collect::<Result<Vec<_>>>()?;
    for (k, v) in &vars {
        store.env_set(project.id, k, v)?;
        println!("{k}={v}");
    }
    Ok(())
}

pub fn env_unset(store: &Store, project: &Project, keys: &[String]) -> Result<()> {
    for k in keys {
        if !valid_env_key(k) {
            bail!("not a variable name: {k}");
        }
        if store.env_unset(project.id, k)? {
            println!("unset {k}");
        } else {
            println!("{k} was not set");
        }
    }
    Ok(())
}

fn read_spec(file: Option<&Path>) -> Result<String> {
    let text = match file {
        Some(path) => fs::read_to_string(path)
            .with_context(|| format!("no such spec file: {}", path.display()))?,
        None => {
            if std::io::stdin().is_terminal() {
                bail!("no spec: pass --spec FILE or pipe the spec on stdin");
            }
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            text
        }
    };
    if text.trim().is_empty() {
        bail!("the spec is empty");
    }
    Ok(text)
}

fn spec_title(spec: &str, task: &str) -> String {
    let first = spec.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let title = first.strip_prefix("TASK:").unwrap_or(first).trim_start();
    let title = title
        .strip_prefix(task)
        .filter(|_| !task.is_empty())
        .and_then(|t| t.strip_prefix(':'))
        .unwrap_or(title);
    title.trim().to_string()
}

fn extra_protocol() -> String {
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".config"));
    let mut path = dir.join("trantor/protocol.md");
    if !path.exists() {
        path = dir.join("cogitor/protocol.md");
    }
    match fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => format!("{}\n", text.trim_end()),
        _ => String::new(),
    }
}

const WORKERS_SESSION: &str = "workers.session";

fn placement(
    store: &Store,
    backend: &dyn mux::Backend,
    chosen: Option<String>,
) -> Result<(String, Place)> {
    let session = match chosen {
        Some(session) => session,
        None => match store.setting(WORKERS_SESSION)? {
            Some(session) if backend.session_alive(&session) => session,
            _ => {
                let place = Place::Session {
                    label: "trantor-workers".into(),
                    tab: "workers 1".into(),
                };
                return Ok((String::new(), place));
            }
        },
    };
    let per_tab: usize = settings::get(store, "workers.per_tab")?.parse()?;
    let ours: HashSet<String> = store
        .workers(None)?
        .into_iter()
        .filter(|w| w.session == session)
        .map(|w| w.pane)
        .collect();
    let tabs = backend.tabs(&session)?;
    let free = tabs.iter().find(|t| {
        !t.tiles.is_empty()
            && t.tiles.len() < per_tab
            && t.tiles.iter().all(|tile| ours.contains(&tile.pane))
    });
    if let Some(tab) = free {
        let area = |r: &[f64; 4]| r[2] * r[3];
        let mut big = &tab.tiles[0];
        for tile in &tab.tiles[1..] {
            if area(&tile.rect) > area(&big.rect) + 1e-6 {
                big = tile;
            }
        }
        let place = Place::Split {
            anchor: big.pane.clone(),
            below: big.rect[3] > big.rect[2] + 1e-6,
            ratio: 50,
        };
        return Ok((session, place));
    }
    let label = (1..)
        .map(|n| format!("workers {n}"))
        .find(|l| tabs.iter().all(|t| t.label != *l))
        .unwrap_or_default();
    Ok((session, Place::Tab(label)))
}

pub fn spawn(store: &Store, project: &Project, o: SpawnOpts) -> Result<()> {
    let id = o.id.as_str();
    if !valid_id(id) {
        bail!("worker ID must be lowercase letters, digits and hyphens, at most 40 characters");
    }
    let mut merged: BTreeMap<String, String> = store.env_defaults(project.id)?.into_iter().collect();
    for pair in &o.env {
        let (key, value) = parse_env(pair)?;
        merged.insert(key, value);
    }
    let root = project.root.to_string_lossy();
    let user_env: Vec<(String, String)> = merged
        .into_iter()
        .map(|(k, v)| (k, v.replace("<root>", &root)))
        .collect();
    let backend_name = "rex";
    if let Some(w) = store.worker(project.id, id)? {
        bail!(
            "worker {id} already exists (status: {}); pick a new ID or use: trantor tell {id}",
            w.status
        );
    }

    let wdir = project.worker_dir(id);
    let cwd = if o.worktree {
        project.worktree_dir(id)
    } else {
        let dir = o.cwd.clone().unwrap_or_else(|| project.root.clone());
        dir.canonicalize()
            .ok()
            .filter(|d| d.is_dir())
            .with_context(|| format!("no such directory: {}", dir.display()))?
    };
    let spec_text = match o.spec_text.clone() {
        Some(text) => text,
        None => read_spec(o.spec.as_deref())?,
    };
    // The model and effort settings were chosen for the configured provider;
    // a worker on another provider keeps that provider's own defaults.
    let configured = settings::get(store, "worker.provider")?;
    let custom = o.command.is_some();
    let ours = !custom && o.provider.as_deref().is_none_or(|p| agent::canonical(p) == configured);
    let setting = |key| if ours { store.setting(key) } else { Ok(None) };
    let provider = o.provider.clone().or((!custom).then_some(configured.clone()));
    let model = o.model.clone().or(setting("worker.model")?);
    let effort = o.effort.clone().or(setting("worker.effort")?);
    let launch = agent::launch(&agent::Request {
        provider: provider.as_deref(),
        model: model.as_deref(),
        effort: effort.as_deref(),
        permission: o.permission.as_deref(),
        command: o.command.as_deref(),
        name: id,
        cwd: &cwd,
        worker_dir: &wdir,
        worktree: o.worktree,
        hooks: &wdir.join("hooks.json"),
    })?;

    let mut branch = String::new();
    if o.worktree {
        branch = o.branch.clone().unwrap_or_else(|| format!("trantor/{id}"));
        fs::create_dir_all(project.dir().join("worktrees"))?;
        let path = cwd.to_string_lossy();
        let head = format!("refs/heads/{branch}");
        // A task restarted after its worker closed picks up the worktree or
        // the branch it left behind.
        if !cwd.exists() {
            if crate::git::ok(&project.root, &["show-ref", "-q", "--verify", &head]) {
                git(&project.root, &["worktree", "add", &path, &branch])
            } else {
                git(&project.root, &["worktree", "add", "-b", &branch, &path])
            }
            .with_context(|| format!("could not create the worktree for {id}"))?;
        }
    }

    fs::create_dir_all(&wdir)?;
    let report = wdir.join("report.md");
    let spec = wdir.join("spec.md");
    if report.exists() {
        fs::rename(&report, wdir.join("report.stale.md"))?;
    }
    let protocol = PROTOCOL
        .replace("{id}", id)
        .replace("{cwd}", &cwd.to_string_lossy())
        .replace("{report}", &report.to_string_lossy())
        .replace("{extra}", &extra_protocol());
    fs::write(&spec, format!("{}\n{protocol}", spec_text.trim_end()))?;

    write_hooks(&wdir.join("hooks.json"))?;

    let mut env = user_env.clone();
    env.extend(inherited_env());
    env.push(("TRANTOR_WORKER".into(), id.to_string()));
    env.push((
        "TRANTOR_PROJECT".into(),
        project.root.to_string_lossy().into_owned(),
    ));
    env.push(("TRANTOR_SPEC".into(), spec.to_string_lossy().into_owned()));
    env.push(("TRANTOR_REPORT".into(), report.to_string_lossy().into_owned()));

    let backend = mux::get(backend_name)?;
    let chosen = o.session.is_some();
    let (session, place) = placement(store, backend.as_ref(), o.session)?;
    let pane = backend.spawn(&Spawn {
        session: &session,
        label: id,
        cwd: &cwd,
        argv: &launch.argv,
        env: &env,
        place,
        keep_open: true,
    })?;
    if !chosen && pane.session != session {
        store.set_setting(WORKERS_SESSION, Some(&pane.session))?;
    }

    let env_json = serde_json::to_string(&user_env.iter().cloned().collect::<BTreeMap<_, _>>())?;
    let env_line: Vec<String> = user_env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let task = o.task.as_ref().map(|t| t.1.as_str()).unwrap_or_default();
    let row = store.insert_worker(&NewWorker {
        project_id: project.id,
        name: id,
        provider: launch.provider,
        model: &launch.model,
        effort: &launch.effort,
        cwd: &cwd.to_string_lossy(),
        branch: &branch,
        backend: backend_name,
        pane: &pane,
        quiet_secs: o.quiet,
        env: &env_json,
        task,
        tracker_id: o.task.as_ref().map(|t| t.0).unwrap_or(0),
        title: &spec_title(&spec_text, task),
    })?;
    store.event(row, "spawned", "")?;

    println!(
        "spawned {id}: {}/{} effort={}",
        launch.provider, launch.model, launch.effort
    );
    println!("  pane:   {}", pane.pane);
    println!("  cwd:    {}", cwd.display());
    if !env_line.is_empty() {
        println!("  env:    {}", env_line.join(" "));
    }
    println!("  spec:   {}", spec.display());
    println!("  report: {}", report.display());
    Ok(())
}

pub fn tell(store: &Store, w: &Worker, text: &str) -> Result<()> {
    if matches!(w.status.as_str(), "closed" | "dead") {
        bail!("worker {} is {}; spawn a new worker", w.name, w.status);
    }
    if text.trim().is_empty() {
        bail!("the message is empty");
    }
    let backend = mux::get(&w.backend)?;
    let pane = w.pane();
    if backend.state(&pane) != PaneState::Live {
        store.update(w.id, &[("status", &"dead")])?;
        bail!("worker {} is no longer running", w.name);
    }

    let dir = Project::of(w).worker_dir(&w.name);
    let report = dir.join("report.md");
    if report.exists() {
        fs::rename(&report, dir.join(format!("report.{}.md", w.round)))?;
    }
    let round = w.round + 1;
    fs::create_dir_all(dir.join("notes"))?;
    let note = dir.join("notes").join(format!("{round}.md"));
    fs::write(&note, format!("{}\n", text.trim_end()))?;
    store.settle(w.id)?;
    store.update(
        w.id,
        &[
            ("round", &round),
            ("status", &"working"),
            ("report_status", &""),
            ("activity", &""),
            ("note", &""),
            ("screen_hash", &""),
            ("screen_since", &now()),
            ("quiet_reported", &false),
        ],
    )?;
    store.event(w.id, "told", &note.to_string_lossy())?;

    backend.send_text(
        &pane,
        &format!(
            "Orchestrator follow-up {round}: read {} and act on it. When you stop, write a \
             fresh report to {} as the worker protocol says.",
            note.display(),
            report.display()
        ),
    )?;
    sleep(Duration::from_millis(400));
    backend.send_key(&pane, "enter")?;
    println!(
        "sent follow-up {round} to {} ({})",
        w.name,
        note.display()
    );
    Ok(())
}

pub fn peek(w: &Worker, lines: usize) -> Result<()> {
    let screen = mux::get(&w.backend)?.capture(&w.pane())?;
    let all: Vec<&str> = screen.lines().collect();
    for line in &all[all.len().saturating_sub(lines)..] {
        println!("{line}");
    }
    Ok(())
}

pub fn key(store: &Store, w: &Worker, keys: &[String]) -> Result<()> {
    let backend = mux::get(&w.backend)?;
    for k in keys {
        backend.send_key(&w.pane(), k)?;
    }
    store.update(
        w.id,
        &[
            ("activity", &""),
            ("screen_hash", &""),
            ("screen_since", &now()),
            ("quiet_reported", &false),
        ],
    )
}

pub fn focus(w: &Worker) -> Result<()> {
    mux::get(&w.backend)?.focus(&w.pane())?;
    let name = if w.task.is_empty() { &w.name } else { &w.task };
    println!("focused {name}");
    Ok(())
}

pub fn status(store: &Store, project: Option<&Project>, json: bool) -> Result<()> {
    let workers = store.workers(project.map(|p| p.id))?;
    let pane_state = |w: &Worker| match w.status.as_str() {
        "closed" => "-",
        _ => mux::get(&w.backend)
            .map(|b| b.state(&w.pane()).as_str())
            .unwrap_or("?"),
    };
    if json {
        let mut out = Vec::new();
        for w in &workers {
            let mut v = serde_json::to_value(w)?;
            v["state"] = w.state().into();
            v["pane_state"] = pane_state(w).into();
            out.push(v);
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if workers.is_empty() {
        println!("no workers yet");
        return Ok(());
    }
    let mut head = vec!["ID", "PROVIDER", "MODEL", "EFFORT", "STATE", "ROUND", "PANE", "AGE", "CWD"];
    if project.is_none() {
        head.insert(0, "PROJECT");
    }
    let mut rows = vec![head.into_iter().map(String::from).collect::<Vec<_>>()];
    for w in &workers {
        let mut row = vec![
            w.name.clone(),
            w.provider.clone(),
            w.model.clone(),
            w.effort.clone(),
            w.state(),
            w.round.to_string(),
            pane_state(w).to_string(),
            age(now() - w.spawned_at),
            w.cwd.clone(),
        ];
        if project.is_none() {
            row.insert(0, w.project.clone());
        }
        rows.push(row);
    }
    table(&rows);
    if let Some(hint) = cleanup::hint(&workers) {
        println!("{hint}");
    }
    Ok(())
}

pub fn init(store: &Store, project: &Project) -> Result<()> {
    if let Ok((backend, session)) = mux::current() {
        let last = &project.session;
        if !last.is_empty() && *last != session && mux::get(backend)?.session_alive(last) {
            println!("WARNING: this state was last used from another live session ({last}).");
            println!("         Another orchestrator may own these workers. Check before acting.");
        }
        store.set_project_session(project.id, &session)?;
    }
    println!("state:   {}", project.dir().display());
    println!("ledger:  {}", project.ledger().display());
    println!("project: {}", project.root.display());
    println!();
    status(store, Some(project), false)
}

// A pane starts from the login environment, not from this process, so a
// state directory chosen here has to be handed on by name.
fn inherited_env() -> Vec<(String, String)> {
    env::var("TRANTOR_HOME")
        .map(|home| vec![("TRANTOR_HOME".to_string(), home)])
        .unwrap_or_default()
}

pub fn up() -> Result<()> {
    let (backend, session) = mux::current()?;
    let here = mux::current_pane()?;
    let exe = env::current_exe()?.to_string_lossy().into_owned();
    let mut vars = inherited_env();
    vars.extend(env::var("TRANTOR_OPENER").map(|o| ("TRANTOR_OPENER".to_string(), o)));
    let pane = mux::get(backend)?.spawn(&Spawn {
        session: &session,
        label: "board",
        cwd: &env::current_dir()?,
        argv: &[exe, "board".into()],
        env: &vars,
        place: Place::Split {
            anchor: here,
            below: false,
            ratio: 45,
        },
        keep_open: false,
    })?;
    println!("board opened to the right of this pane: {}", pane.pane);
    Ok(())
}

pub fn wait(store: &Store, scope: &Scope, limit: i64, many_projects: bool) -> Result<u8> {
    let start = Instant::now();
    let mut polls: u64 = 0;
    loop {
        // Read who is working before taking events: a worker that reports
        // between the two reads still counts as working this round, and its
        // event is picked up on the next one.
        let working: Vec<Worker> = store
            .workers(scope.project_id)?
            .into_iter()
            .filter(|w| w.status == "working" && scope.covers(w))
            .collect();
        let wakes = store.take_wakes(scope)?;
        if !wakes.is_empty() {
            for wake in wakes {
                if many_projects {
                    println!("{}/{} {}", wake.project, wake.worker, wake.detail);
                } else {
                    println!("{} {}", wake.worker, wake.detail);
                }
            }
            return Ok(0);
        }
        if working.is_empty() {
            println!("no working workers");
            return Ok(3);
        }
        if start.elapsed().as_secs() as i64 >= limit {
            println!("timeout after {}; still working:", age(limit));
            for w in working {
                println!("  {}", w.name);
            }
            return Ok(2);
        }
        if polls % 20 == 0 {
            daemon::ensure()?;
        }
        polls += 1;
        sleep(Duration::from_millis(250));
    }
}

pub fn close(store: &Store, workers: &[Worker], keep: bool) -> Result<()> {
    let mut failed = false;
    for w in workers {
        if let Ok(backend) = mux::get(&w.backend) {
            let _ = backend.close(&w.pane());
        }
        store.update(w.id, &[("status", &"closed")])?;
        store.event(w.id, "closed", "")?;
        store.settle(w.id)?;
        println!("closed {}", w.name);
        if !keep {
            failed |= cleanup::after_close(&Project::of(w), w);
        }
    }
    if failed {
        bail!("some cleanup failed; the items above marked kept are still on disk");
    }
    Ok(())
}
