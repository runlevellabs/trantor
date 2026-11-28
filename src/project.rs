use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git::git;
use crate::store::{Store, Worker};

const LEDGER: &str = "\
This file is the orchestrator's memory across context compaction. Update it at
every decision, dispatch and verdict. Rewrite stale lines; do not stack history.

## Goal

## Success criteria

## Worker preferences

## Plan

## Workers

## Decisions

## Next step
";

pub struct Project {
    pub id: i64,
    pub root: PathBuf,
    pub name: String,
    pub session: String,
}

impl Project {
    pub fn of(w: &Worker) -> Project {
        Project {
            id: w.project_id,
            root: PathBuf::from(&w.root),
            name: w.project.clone(),
            session: String::new(),
        }
    }

    pub fn dir(&self) -> PathBuf {
        let dir = self.root.join(".trantor");
        // Until carry_over() can move it, the directory from before the rename
        // stays in use: open workers still read and write there.
        let old = self.root.join(".cogitor");
        if !dir.exists() && old.is_dir() {
            return old;
        }
        dir
    }

    // Before trantor this tool was cogitor, which kept this directory as .cogitor.
    pub fn carry_over(&self, store: &Store) -> Result<()> {
        let old = self.root.join(".cogitor");
        let new = self.root.join(".trantor");
        if new.exists() || !old.is_dir() {
            return Ok(());
        }
        let open: Vec<String> = store
            .workers(Some(self.id))?
            .into_iter()
            .filter(|w| w.status != "closed")
            .map(|w| w.name)
            .collect();
        if !open.is_empty() {
            bail!(
                "cannot move {} to {} while worker(s) {} still run in it; close them first with: \
                 trantor close {}",
                old.display(),
                new.display(),
                open.join(", "),
                open.join(" ")
            );
        }
        fs::rename(&old, &new)
            .with_context(|| format!("could not move {} to {}", old.display(), new.display()))?;
        store.move_cwd(self.id, &old.to_string_lossy(), &new.to_string_lossy())?;
        let worktrees: Vec<String> = fs::read_dir(new.join("worktrees"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".git").is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if !worktrees.is_empty() {
            let mut args = vec!["worktree", "repair"];
            args.extend(worktrees.iter().map(String::as_str));
            git(&self.root, &args).with_context(|| {
                format!(
                    "moved {} to {}, but its worktrees still point at the old path; run: git -C {} {}",
                    old.display(),
                    new.display(),
                    self.root.display(),
                    args.join(" ")
                )
            })?;
        }
        eprintln!(
            "trantor: moved {} to {} and repaired {} worktree(s)",
            old.display(),
            new.display(),
            worktrees.len()
        );
        Ok(())
    }

    pub fn ledger(&self) -> PathBuf {
        self.dir().join("ledger.md")
    }

    pub fn worker_dir(&self, name: &str) -> PathBuf {
        self.dir().join("workers").join(name)
    }

    pub fn worktree_dir(&self, name: &str) -> PathBuf {
        self.dir().join("worktrees").join(name)
    }

    fn ensure_state(&self) -> Result<()> {
        let dir = self.dir();
        fs::create_dir_all(dir.join("workers"))
            .with_context(|| format!("could not create {}", dir.display()))?;
        let ignore = dir.join(".gitignore");
        if !ignore.exists() {
            fs::write(ignore, "*\n")?;
        }
        if !self.ledger().exists() {
            fs::write(
                self.ledger(),
                format!("# Orchestrator ledger: {}\n\n{LEDGER}", self.name),
            )?;
        }
        Ok(())
    }
}

// A worker's worktree is its own git toplevel, so the project is found through
// the shared .git directory instead.
pub fn find_root(cwd: &Path) -> PathBuf {
    if let Ok(common) = git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) {
        let common = PathBuf::from(common);
        if common.file_name().is_some_and(|n| n == ".git")
            && let Some(parent) = common.parent()
        {
            return parent.to_path_buf();
        }
    }
    if let Ok(top) = git(cwd, &["rev-parse", "--show-toplevel"]) {
        return PathBuf::from(top);
    }
    cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf())
}

pub fn open(store: &Store, cwd: &Path) -> Result<Project> {
    let root = find_root(cwd);
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let row = store.project_upsert(&root.to_string_lossy(), &name)?;
    let project = Project {
        id: row.id,
        root,
        name: row.name,
        session: row.session,
    };
    project.carry_over(store)?;
    project.ensure_state()?;
    Ok(project)
}

pub fn known(store: &Store, cwd: &Path) -> Result<Option<Project>> {
    let root = find_root(cwd);
    Ok(store
        .project_by_root(&root.to_string_lossy())?
        .map(|row| Project {
            id: row.id,
            root: PathBuf::from(row.root),
            name: row.name,
            session: row.session,
        }))
}
