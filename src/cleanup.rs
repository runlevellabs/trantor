use std::env;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};

use crate::git::{self, git};
use crate::project::Project;
use crate::store::{Store, Worker};
use crate::util::{newest_mtime, now, run, table, which};

const STATE_DAYS: i64 = 7;
// Branches this tool creates; cogitor/ is from before the rename to trantor.
const OURS: [&str; 2] = ["trantor/", "cogitor/"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    None,
    Removed,
    Deleted,
    Kept,
    Failed,
    Gone,
}

struct Outcome {
    act: Act,
    info: String,
}

fn outcome(act: Act, info: impl Into<String>) -> Outcome {
    Outcome {
        act,
        info: info.into(),
    }
}

// The only way trantor removes files. Never rm, git clean,
// git worktree remove --force or git branch -D.
fn trash(path: &Path) -> Result<()> {
    let mut cmd = if let Some(custom) = env::var_os("TRANTOR_TRASH") {
        Command::new(custom)
    } else if let Some(native) = which("trash") {
        Command::new(native)
    } else if which("gio").is_some() {
        let mut gio = Command::new("gio");
        gio.arg("trash");
        gio
    } else {
        bail!("no Trash command found; set TRANTOR_TRASH");
    };
    run(cmd.arg(path)).map(drop)
}

fn real(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn worktree(p: &Project, w: &Worker, dry: bool) -> Outcome {
    let wt = p.worktree_dir(&w.name);
    if w.branch.is_empty() && !wt.exists() {
        return outcome(Act::None, "");
    }
    if !wt.exists() {
        if !dry {
            let _ = git(&p.root, &["worktree", "prune"]);
        }
        return outcome(Act::Gone, "already gone");
    }
    // Without this check, git would answer for the project repository around it.
    match git(&wt, &["rev-parse", "--show-toplevel"]) {
        Ok(top) if real(Path::new(&top)) == real(&wt) => {}
        _ => return outcome(Act::Kept, "not a git worktree; check it by hand"),
    }
    let changes = match git(&wt, &["status", "--porcelain"]) {
        Ok(changes) => changes,
        Err(e) => return outcome(Act::Kept, format!("git status failed: {e}")),
    };
    if !changes.is_empty() {
        let paths: Vec<&str> = changes.lines().map(str::trim_start).collect();
        let mut shown = paths[..paths.len().min(3)].join(", ");
        if paths.len() > 3 {
            shown.push_str(", ...");
        }
        return outcome(
            Act::Kept,
            format!("uncommitted changes in {} path(s): {shown}", paths.len()),
        );
    }
    if !git::ok(&wt, &["symbolic-ref", "-q", "HEAD"]) {
        let head = git(&wt, &["rev-parse", "HEAD"]).unwrap_or_default();
        let holders = git(
            &p.root,
            &["for-each-ref", "--contains", &head, "refs/heads"],
        );
        if holders.map(|h| h.is_empty()).unwrap_or(true) {
            return outcome(Act::Kept, format!("detached HEAD {head} is on no branch"));
        }
    }
    if dry {
        return outcome(Act::Removed, "clean; would move to Trash");
    }
    if let Err(e) = trash(&wt) {
        return outcome(Act::Failed, format!("Trash failed, kept: {e}"));
    }
    let _ = git(&p.root, &["worktree", "prune"]);
    outcome(Act::Removed, "clean; moved to Trash")
}

// Run after worktree(): a branch checked out in a worktree stays.
fn branch(p: &Project, w: &Worker, dry: bool, wt: Act) -> Outcome {
    let name = &w.branch;
    if !OURS.iter().any(|prefix| name.starts_with(prefix)) {
        return outcome(Act::None, "");
    }
    let head = format!("refs/heads/{name}");
    let Ok(sha) = git(&p.root, &["rev-parse", "-q", "--verify", &head]) else {
        return outcome(Act::Gone, "already gone");
    };
    // A dry run has not removed the worktree it plans to remove.
    let skip = (dry && wt == Act::Removed).then(|| real(&p.worktree_dir(&w.name)));
    let listing = git(&p.root, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let mut path = "";
    let mut holders = Vec::new();
    for line in listing.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = p;
        } else if line.strip_prefix("branch ") == Some(head.as_str())
            && Path::new(path).is_dir()
            && Some(real(Path::new(path))) != skip
        {
            holders.push(path);
        }
    }
    if !holders.is_empty() {
        return outcome(Act::Kept, format!("checked out in {}", holders.join(", ")));
    }

    let default = git::default_branch(&p.root);
    let default_ref = default.as_ref().map(|d| format!("refs/heads/{d}"));
    let merged_into = |target: &str| git::ok(&p.root, &["merge-base", "--is-ancestor", &sha, target]);
    let pr_merged = w.pr_state == "merged" && !w.pr_head.is_empty();
    let into = if merged_into("HEAD") {
        "HEAD".to_string()
    } else if let Some(d) = default.as_ref().filter(|_| merged_into(default_ref.as_deref().unwrap_or(""))) {
        d.clone()
    } else if pr_merged && sha == w.pr_head {
        format!("pull request #{}", w.pr_number)
    } else if pr_merged {
        let ahead = git(&p.root, &["rev-list", "--count", &sha, "--not", &w.pr_head]);
        let ahead = ahead.unwrap_or_else(|_| "?".into());
        return outcome(
            Act::Kept,
            format!("unmerged: {ahead} commit(s) not in merged pull request #{}", w.pr_number),
        );
    } else {
        let mut args = vec!["rev-list", "--count", sha.as_str(), "--not", "HEAD"];
        if let Some(r) = &default_ref {
            args.push(r);
        }
        let ahead = git(&p.root, &args).unwrap_or_else(|_| "?".into());
        return outcome(
            Act::Kept,
            format!(
                "unmerged: {ahead} commit(s) not on {}",
                default.as_deref().unwrap_or("HEAD")
            ),
        );
    };
    if dry {
        return outcome(Act::Deleted, format!("merged into {into}; would delete"));
    }
    let deleted = if into == "HEAD" {
        git(&p.root, &["branch", "-d", name])
    } else {
        // git branch -d only checks HEAD and the upstream. The ancestry test or
        // the merged pull request's head proved every commit merged; the
        // old-value guard refuses if the branch moved since.
        git(&p.root, &["update-ref", "-d", &head, &sha])
    };
    match deleted {
        Ok(_) => outcome(Act::Deleted, format!("merged into {into}")),
        Err(e) => outcome(Act::Kept, format!("could not delete: {e}")),
    }
}

// Run after worktree().
fn state(p: &Project, w: &Worker, dry: bool, days: i64, wt: Act) -> Outcome {
    let dir = p.worker_dir(&w.name);
    let age_days = (now() - newest_mtime(&dir).max(w.updated_at)) / 86400;
    if matches!(wt, Act::Kept | Act::Failed) {
        return outcome(Act::Kept, "its worktree is still on disk");
    }
    if age_days < days {
        return outcome(
            Act::Kept,
            format!("newest file {age_days}d old; limit {days}d"),
        );
    }
    if dry {
        return outcome(
            Act::Removed,
            format!("newest file {age_days}d old; would move to Trash"),
        );
    }
    if dir.exists()
        && let Err(e) = trash(&dir)
    {
        return outcome(Act::Failed, format!("Trash failed, kept: {e}"));
    }
    outcome(
        Act::Removed,
        format!("newest file {age_days}d old; moved to Trash"),
    )
}

pub fn after_close(p: &Project, w: &Worker) -> bool {
    let wt = worktree(p, w, false);
    let path = p.worktree_dir(&w.name);
    match wt.act {
        Act::Removed => println!("  worktree moved to Trash: {}", path.display()),
        Act::Kept | Act::Failed => println!("  worktree kept: {} ({})", path.display(), wt.info),
        Act::Gone => println!("  worktree already gone"),
        _ => {}
    }
    let br = branch(p, w, false, wt.act);
    match br.act {
        Act::Deleted => println!("  branch {} deleted ({})", w.branch, br.info),
        Act::Kept => println!("  branch {} kept ({})", w.branch, br.info),
        _ => {}
    }
    wt.act == Act::Failed
}

pub fn hint(workers: &[Worker]) -> Option<String> {
    let due = workers
        .iter()
        .filter(|w| w.status == "closed")
        .filter(|w| {
            let p = Project::of(w);
            p.worktree_dir(&w.name).exists()
                || now() - newest_mtime(&p.worker_dir(&w.name)).max(w.updated_at)
                    >= STATE_DAYS * 86400
        })
        .count();
    (due > 0).then(|| {
        format!(
            "cleanup: {due} closed worker(s) still have a worktree on disk or state older than \
             {STATE_DAYS}d; run: trantor clean"
        )
    })
}

pub fn clean(store: &Store, p: &Project, dry: bool, days: i64) -> Result<()> {
    let word = |act: Act| match (act, dry) {
        (Act::Removed, true) => "would remove",
        (Act::Deleted, true) => "would delete",
        (Act::Removed, false) => "removed",
        (Act::Deleted, false) => "deleted",
        (Act::Kept, _) => "kept",
        (Act::Failed, _) => "failed",
        _ => "",
    };
    let mut rows = vec![vec![
        "WORKER".to_string(),
        "ITEM".into(),
        "RESULT".into(),
        "DETAIL".into(),
    ]];
    let mut failed = false;
    let mut owned = Vec::new();
    for w in store.workers(Some(p.id))? {
        if !w.branch.is_empty() {
            owned.push(w.branch.clone());
        }
        if w.status != "closed" {
            rows.push(vec![
                w.name.clone(),
                "-".into(),
                "untouched".into(),
                format!("state {}", w.state()),
            ]);
            continue;
        }
        let wt = worktree(p, &w, dry);
        if !matches!(wt.act, Act::None | Act::Gone) {
            rows.push(vec![
                w.name.clone(),
                "worktree".into(),
                word(wt.act).into(),
                wt.info.clone(),
            ]);
        }
        let br = branch(p, &w, dry, wt.act);
        if !matches!(br.act, Act::None | Act::Gone) {
            rows.push(vec![
                w.name.clone(),
                format!("branch {}", w.branch),
                word(br.act).into(),
                br.info,
            ]);
        }
        let st = state(p, &w, dry, days, wt.act);
        rows.push(vec![
            w.name.clone(),
            "state".into(),
            word(st.act).into(),
            st.info,
        ]);
        if st.act == Act::Removed && !dry {
            store.update(w.id, &[("archived", &true)])?;
        }
        failed |= wt.act == Act::Failed || st.act == Act::Failed;
    }
    if !dry {
        let _ = git(&p.root, &["worktree", "prune"]);
    }
    let branches = git(
        &p.root,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/trantor/",
            "refs/heads/cogitor/",
        ],
    )
    .unwrap_or_default();
    for b in branches.lines().filter(|b| !owned.iter().any(|o| o == b)) {
        rows.push(vec![
            "-".into(),
            format!("branch {b}"),
            "kept".into(),
            "no worker record owns it".into(),
        ]);
    }
    if dry {
        println!("dry run: nothing will change");
    }
    table(&rows);
    if failed {
        bail!("some cleanup failed; the rows marked failed are still on disk");
    }
    Ok(())
}
