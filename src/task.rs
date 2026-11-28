use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::git::git;
use crate::project::Project;
use crate::settings;
use crate::store::{IssueRow, Link, Store, Worker};
use crate::tracker::{self, Account, Detail, Rejected, Stage, Tracker};
use crate::util::{read_secret, run, table, which};
use crate::worker::{self, SpawnOpts};

pub const DEFAULT_FILTER: &str = "assignee in (currentUser(), EMPTY)";

pub fn add(store: &Store, account: Account) -> Result<()> {
    let name = if tracker::needs_token(&account.kind) {
        login(&account)?
    } else {
        tracker::open(&account)?.whoami()?
    };
    let id = store.tracker_upsert(&account)?;
    println!("tracker {id}: {} {} as {name}", account.kind, account.site);
    println!("next: trantor link KEY, from the repository that project's tickets belong to");
    Ok(())
}

fn login(account: &Account) -> Result<String> {
    if let Ok(token) = tracker::secret(&account.secret, &account.account) {
        match tracker::connect(account, token)?.whoami() {
            Err(e) if e.is::<Rejected>() => eprintln!(
                "the {} tracker rejected the token in keychain service {}; give a new one",
                account.kind, account.secret
            ),
            name => return name,
        }
    }
    let token = read_secret(&format!("API token for {} at {}: ", account.account, account.site))?;
    let name = tracker::connect(account, token.clone())?.whoami()?;
    tracker::store_secret(&account.secret, &account.account, &token)?;
    println!("stored the token in keychain service {}", account.secret);
    Ok(name)
}

pub fn list(store: &Store) -> Result<()> {
    let trackers = store.trackers()?;
    if trackers.is_empty() {
        println!("no trackers yet; add one with: trantor tracker add jira --site URL --account EMAIL");
        return Ok(());
    }
    let links = store.links()?;
    let mut rows = vec![vec![
        "ID".to_string(),
        "KIND".into(),
        "SITE".into(),
        "ACCOUNT".into(),
        "LINKS".into(),
    ]];
    for t in &trackers {
        let linked: Vec<String> = links
            .iter()
            .filter(|l| l.tracker_id == t.id)
            .map(|l| format!("{}={}", l.key, l.project))
            .collect();
        rows.push(vec![
            t.id.to_string(),
            t.account.kind.clone(),
            t.account.site.clone(),
            t.account.account.clone(),
            linked.join(" "),
        ]);
    }
    table(&rows);
    Ok(())
}

pub fn link(
    store: &Store,
    project: &Project,
    key: &str,
    filter: Option<String>,
    tracker_id: Option<i64>,
) -> Result<()> {
    let trackers = store.trackers()?;
    let id = match (tracker_id, trackers.as_slice()) {
        (Some(id), _) if trackers.iter().any(|t| t.id == id) => id,
        (Some(id), _) => bail!("no tracker {id}; see: trantor tracker ls"),
        (None, [only]) => only.id,
        (None, []) => bail!("no trackers yet; add one with: trantor tracker add"),
        (None, _) => bail!("several trackers exist; pass --tracker ID (see: trantor tracker ls)"),
    };
    let filter = filter.unwrap_or_else(|| DEFAULT_FILTER.to_string());
    store.link_set(id, key, project.id, &filter)?;
    println!("linked {key} to {}", project.root.display());
    let n = sync(store)?;
    println!("{n} issue(s) cached");
    Ok(())
}

pub fn sync(store: &Store) -> Result<usize> {
    let links = store.links()?;
    let mut count = 0;
    let mut failed = Vec::new();
    for t in store.trackers()? {
        let mine: Vec<&Link> = links.iter().filter(|l| l.tracker_id == t.id).collect();
        if mine.is_empty() {
            continue;
        }
        let client = match tracker::open(&t.account) {
            Ok(client) => client,
            Err(e) => {
                failed.push(format!("{}: {e:#}", t.account.site));
                continue;
            }
        };
        for l in mine {
            match client.search(&l.key, &l.filter) {
                Ok(issues) => {
                    count += issues.len();
                    store.put_issues(t.id, &l.key, &issues, true)?;
                }
                Err(e) => failed.push(format!("{}: {e:#}", l.key)),
            }
        }
    }
    if !failed.is_empty() {
        bail!("sync failed for {}", failed.join("; "));
    }
    Ok(count)
}

pub fn worker_for<'a>(workers: &'a [Worker], issue: &IssueRow) -> Option<&'a Worker> {
    let mut mine = workers
        .iter()
        .filter(|w| w.tracker_id == issue.tracker_id && w.task == issue.issue.key);
    let first = mine.next()?;
    Some(mine.find(|w| w.status != "closed").unwrap_or(first))
}

pub fn issues(store: &Store, project: Option<&Project>, json: bool) -> Result<()> {
    let issues = store.issues(project.map(|p| p.id))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&issues)?);
        return Ok(());
    }
    if issues.is_empty() {
        println!("no issues cached; link a project with: trantor link KEY");
        return Ok(());
    }
    let workers = store.workers(None)?;
    let mut rows = vec![vec![
        "KEY".to_string(),
        "STATUS".into(),
        "WORKER".into(),
        "PROJECT".into(),
        "TITLE".into(),
    ]];
    for i in &issues {
        rows.push(vec![
            i.issue.key.clone(),
            i.issue.status.clone(),
            worker_for(&workers, i).map(|w| w.state()).unwrap_or_else(|| "-".into()),
            i.project.clone(),
            i.issue.title.clone(),
        ]);
    }
    table(&rows);
    Ok(())
}

struct Workflow {
    skills: Vec<String>,
    instructions: String,
    pr: bool,
}

impl Workflow {
    fn of(store: &Store, project_id: i64) -> Result<Workflow> {
        let get = |key| settings::get_in(store, Some(project_id), key);
        Ok(Workflow {
            skills: settings::skills(&get("ticket.skills")?).map(String::from).collect(),
            instructions: get("ticket.instructions")?.trim().to_string(),
            pr: get("ticket.delivery")? == "pr",
        })
    }
}

fn spec(d: &Detail, project: &Project, branch: &str, flow: &Workflow) -> String {
    let i = &d.issue;
    let key = &i.key;
    let description = match d.description.trim() {
        "" => "(the ticket has no description)",
        text => text,
    };
    let mut text = format!(
        "TASK: {key}: {title}\n\n\
         TICKET: {url}\n\
         TYPE: {kind}\n\n\
         DESCRIPTION (the ticket's own text):\n{description}\n\n\
         CONTEXT: You are in a git worktree of {project} on branch `{branch}`. Read the \
         project's AGENTS.md or CLAUDE.md first and follow it.\n",
        title = i.title,
        url = i.url,
        kind = i.kind,
        project = project.name,
    );
    if !flow.instructions.is_empty() {
        text += &format!(
            "PROJECT INSTRUCTIONS (the project's standing instructions for every ticket):\n{}\n",
            flow.instructions
        );
    }
    if !flow.skills.is_empty() {
        text += &format!(
            "SKILLS: Take the ticket to completion with these skills, in this order: {}. \
             Invoke each one yourself when its turn comes; nobody will type it for you.\n",
            flow.skills.join(", ")
        );
    }
    text += "SCOPE: This repository. Change only what the ticket needs.\n";
    if flow.pr {
        text += &format!(
            "SUCCESS CRITERIA: The ticket is satisfied, the project's own checks pass and its \
             pull request is green. Name the checks you ran in the report.\n\
             CONSTRAINTS: Commit your work on this branch; start each commit subject with \
             \"{key}\". Surgical changes; match the existing style; no new dependencies unless \
             the ticket asks for one.\n\
             DELIVERY: Push your branch and open a pull request for it. Stay with the pull \
             request until its checks pass and every automatic review is answered: fix what \
             fails or what a review rightly finds, push again, and reply to each review comment. \
             Do not merge it unless the ticket says so. Once it is green, report DONE with the \
             pull request's URL.\n"
        );
    } else {
        text += &format!(
            "SUCCESS CRITERIA: The ticket is satisfied and the project's own checks pass. Name \
             the checks you ran in the report.\n\
             CONSTRAINTS: Commit your work on this branch; start each commit subject with \
             \"{key}\". Do not push and do not open a pull request. Surgical changes; match the \
             existing style; no new dependencies unless the ticket asks for one.\n"
        );
    }
    text
}

pub struct StartOpts {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub command: Option<String>,
    pub session: Option<String>,
    pub env: Vec<String>,
    pub quiet: i64,
    pub keep_status: bool,
}

fn link_for(store: &Store, prefix: &str) -> Result<Link> {
    store
        .links()?
        .into_iter()
        .find(|l| l.key == prefix)
        .with_context(|| format!("no project is linked to {prefix}; run: trantor link {prefix}"))
}

fn client(store: &Store, tracker_id: i64) -> Result<Box<dyn Tracker>> {
    let account = store
        .trackers()?
        .into_iter()
        .find(|t| t.id == tracker_id)
        .context("the link's tracker is gone")?
        .account;
    tracker::open(&account)
}

fn ticket(store: &Store, key: &str) -> Result<(String, Box<dyn Tracker>)> {
    let key = key.to_uppercase();
    let prefix = key.split('-').next().unwrap_or_default();
    let link = link_for(store, prefix)?;
    Ok((key, client(store, link.tracker_id)?))
}

pub fn create(store: &Store, project_key: &str, kind: &str, title: &str, body: &str) -> Result<()> {
    let project_key = project_key.to_uppercase();
    let link = link_for(store, &project_key)?;
    let issue = client(store, link.tracker_id)?.create(&project_key, kind, title, body.trim_end())?;
    println!("{} {}", issue.key, issue.url);
    store.put_issues(link.tracker_id, &project_key, &[issue], false)?;
    Ok(())
}

pub fn show(store: &Store, key: &str) -> Result<()> {
    let (key, client) = ticket(store, key)?;
    let d = client.get(&key)?;
    let i = &d.issue;
    let assignee = if i.assignee.is_empty() { "-" } else { &i.assignee };
    println!("{}: {}", i.key, i.title);
    println!("Status:   {}", i.status);
    println!("Assignee: {assignee}");
    println!("URL:      {}", i.url);
    println!();
    match d.description.trim() {
        "" => println!("(no description)"),
        text => println!("{text}"),
    }
    Ok(())
}

pub fn comment(store: &Store, key: &str, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        bail!("the comment is empty");
    }
    let (key, client) = ticket(store, key)?;
    client.comment(&key, text.trim_end())?;
    println!("commented on {key}");
    Ok(())
}

pub fn start(store: &Store, key: &str, o: StartOpts) -> Result<()> {
    let key = key.to_uppercase();
    let prefix = key.split('-').next().unwrap_or_default();
    let link = link_for(store, prefix)?;
    let project = Project {
        id: link.project_id,
        root: PathBuf::from(&link.root),
        name: link.project.clone(),
        session: String::new(),
    };
    let id = key.to_lowercase();
    if let Some(w) = store.worker(project.id, &id)? {
        if w.status != "closed" {
            println!("{key} already has a worker ({})", w.state());
            return worker::focus(&w);
        }
        store.archive(w.id)?;
    }
    project.carry_over(store)?;

    let flow = Workflow::of(store, project.id)?;
    let client = client(store, link.tracker_id)?;
    let detail = client.get(&key)?;
    let branch = format!("trantor/{key}");
    worker::spawn(
        store,
        &project,
        SpawnOpts {
            id,
            provider: o.provider,
            model: o.model,
            effort: o.effort,
            permission: o.permission,
            command: o.command,
            spec: None,
            spec_text: Some(spec(&detail, &project, &branch, &flow)),
            cwd: None,
            worktree: true,
            branch: Some(branch),
            task: Some((link.tracker_id, key.clone())),
            env: o.env,
            session: o.session,
            quiet: o.quiet,
        },
    )?;

    let mut issue = detail.issue;
    if !o.keep_status && issue.category == "todo" {
        match client.advance(&key, Stage::Doing) {
            Ok(Some(status)) => {
                println!("{key} moved to {status}");
                issue.status = status;
                issue.category = "doing".into();
            }
            Ok(None) => println!("{key} left in {}: its workflow has no in-progress step from here", issue.status),
            Err(e) => println!("{key} left in {}: {e:#}", issue.status),
        }
    }
    store.put_issues(link.tracker_id, prefix, &[issue], false)?;
    Ok(())
}

pub fn pulls(store: &Store) -> Result<()> {
    let gh = which("gh").is_some();
    let mut on_github: HashMap<String, bool> = HashMap::new();
    let mut failed = Vec::new();
    for mut w in store.workers(None)? {
        if w.branch.is_empty() || w.status == "closed" {
            continue;
        }
        // A skill may create or rename the branch; the worktree knows which one is real.
        if let Ok(now_on) = git(Path::new(&w.cwd), &["branch", "--show-current"])
            && !now_on.is_empty()
            && now_on != w.branch
        {
            store.update_screen(w.id, &[("branch", &now_on)])?;
            w.branch = now_on;
        }
        if !gh {
            continue;
        }
        let hosted = *on_github.entry(w.root.clone()).or_insert_with(|| {
            git(Path::new(&w.root), &["remote", "-v"]).is_ok_and(|r| r.contains("github"))
        });
        if !hosted {
            continue;
        }
        if let Err(e) = pull(store, &w) {
            failed.push(format!("{}/{}: {e:#}", w.project, w.name));
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("; "));
    }
    Ok(())
}

fn pull(store: &Store, w: &Worker) -> Result<()> {
    let out = run(Command::new("gh").current_dir(&w.root).args([
        "pr",
        "list",
        "--head",
        &w.branch,
        "--state",
        "all",
        "--json",
        "number,url,state,isDraft,headRefOid,statusCheckRollup",
    ]))?;
    let prs: Vec<Value> = serde_json::from_str(&out).context("gh printed something other than a list")?;
    let Some(pr) = prs.iter().find(|p| p["state"] == "OPEN").or(prs.first()) else {
        return Ok(());
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let number = pr["number"].as_i64().unwrap_or(0);
    let url = text(&pr["url"]);
    let state = text(&pr["state"]).to_lowercase();
    let draft = pr["isDraft"].as_bool().unwrap_or(false);
    let head = text(&pr["headRefOid"]);
    let checks = checks(&pr["statusCheckRollup"]).to_string();
    if (number, &url, &state, draft, &head, &checks)
        != (w.pr_number, &w.pr_url, &w.pr_state, w.pr_draft, &w.pr_head, &w.pr_checks)
    {
        store.update_screen(
            w.id,
            &[
                ("pr_number", &number),
                ("pr_url", &url),
                ("pr_state", &state),
                ("pr_draft", &draft),
                ("pr_head", &head),
                ("pr_checks", &checks),
            ],
        )?;
    }
    let ready = state == "open" && !draft && !w.task.is_empty();
    if ready && w.pr_told != number && !store.pr_told(w.tracker_id, &w.task, number)? {
        announce(store, w, number, &url)?;
    }
    Ok(())
}

fn checks(rollup: &Value) -> &'static str {
    let mut seen = false;
    let mut pending = false;
    for c in rollup.as_array().into_iter().flatten() {
        seen = true;
        let outcome = [&c["conclusion"], &c["state"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        match outcome {
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => return "failing",
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => {}
            _ => pending = true,
        }
    }
    match (seen, pending) {
        (false, _) => "",
        (true, true) => "pending",
        (true, false) => "passing",
    }
}

// Moving the ticket comes first: a failed comment retries the whole step, and
// a second move to the same review status changes nothing.
fn announce(store: &Store, w: &Worker, number: i64, url: &str) -> Result<()> {
    let account = store
        .trackers()?
        .into_iter()
        .find(|t| t.id == w.tracker_id)
        .context("the worker's tracker is gone")?
        .account;
    let client = tracker::open(&account)?;
    if let Some(status) = client.advance(&w.task, Stage::Review)? {
        println!("{} moved to {status} for pull request #{number}", w.task);
    }
    client.comment(&w.task, &format!("Pull request #{number}: {url}"))?;
    store.update_screen(w.id, &[("pr_told", &number)])?;
    Ok(())
}

// A ticket that reached Done or a merged pull request closes its worker and
// cleans up. Uncommitted work is never closed over: the worker stays and says why.
pub fn close_out(store: &Store) -> Result<()> {
    let issues = store.issues(None)?;
    for w in store.workers(None)? {
        if w.status == "closed" {
            continue;
        }
        let done = !w.task.is_empty()
            && issues.iter().any(|i| {
                i.tracker_id == w.tracker_id && i.issue.key == w.task && i.issue.category == "done"
            });
        let why = if done {
            format!("{} is done", w.task)
        } else if w.pr_state == "merged" {
            format!("pull request #{} is merged", w.pr_number)
        } else {
            continue;
        };
        let dirty = git(Path::new(&w.cwd), &["status", "--porcelain"])
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        if dirty {
            let note = format!("{why}, but uncommitted work is here");
            if w.note != note {
                store.update(w.id, &[("note", &note)])?;
            }
            continue;
        }
        println!("{why}; closing {}/{}", w.project, w.name);
        if let Err(e) = worker::close(store, std::slice::from_ref(&w), false) {
            eprintln!("{}/{}: {e:#}", w.project, w.name);
        }
    }
    Ok(())
}
