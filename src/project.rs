use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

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
        self.root.join(".cogitor")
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
