use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params};
use serde::Serialize;

use crate::mux::Pane;
use crate::tracker::{Account, Issue};
use crate::util::now;

const MIGRATIONS: &[&str] = &["
CREATE TABLE projects (
  id INTEGER PRIMARY KEY,
  root TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  session TEXT NOT NULL DEFAULT ''
);
CREATE TABLE workers (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id),
  name TEXT NOT NULL,
  provider TEXT NOT NULL,
  model TEXT NOT NULL,
  effort TEXT NOT NULL,
  cwd TEXT NOT NULL,
  branch TEXT NOT NULL DEFAULT '',
  backend TEXT NOT NULL,
  session TEXT NOT NULL,
  window TEXT NOT NULL,
  pane TEXT NOT NULL,
  status TEXT NOT NULL,
  report_status TEXT NOT NULL DEFAULT '',
  round INTEGER NOT NULL DEFAULT 1,
  quiet_secs INTEGER NOT NULL,
  screen_hash TEXT NOT NULL DEFAULT '',
  screen_since INTEGER NOT NULL DEFAULT 0,
  quiet_reported INTEGER NOT NULL DEFAULT 0,
  env TEXT NOT NULL DEFAULT '{}',
  spawned_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  archived INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX workers_live_name ON workers(project_id, name) WHERE archived = 0;
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  worker_id INTEGER NOT NULL REFERENCES workers(id),
  kind TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT '',
  delivered INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX events_pending ON events(delivered, worker_id);
", "
ALTER TABLE workers ADD COLUMN activity TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN note TEXT NOT NULL DEFAULT '';
", "
CREATE TABLE trackers (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  site TEXT NOT NULL,
  account TEXT NOT NULL,
  secret TEXT NOT NULL,
  UNIQUE (kind, site)
);
CREATE TABLE links (
  tracker_id INTEGER NOT NULL REFERENCES trackers(id),
  key TEXT NOT NULL,
  project_id INTEGER NOT NULL REFERENCES projects(id),
  filter TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (tracker_id, key)
);
CREATE TABLE issues (
  tracker_id INTEGER NOT NULL REFERENCES trackers(id),
  key TEXT NOT NULL,
  project_key TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL,
  category TEXT NOT NULL,
  kind TEXT NOT NULL,
  assignee TEXT NOT NULL,
  priority TEXT NOT NULL,
  url TEXT NOT NULL,
  position INTEGER NOT NULL,
  seen_at INTEGER NOT NULL,
  done_at INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (tracker_id, key)
);
ALTER TABLE workers ADD COLUMN task TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN tracker_id INTEGER NOT NULL DEFAULT 0;
", "
CREATE TABLE project_env (
  project_id INTEGER NOT NULL REFERENCES projects(id),
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (project_id, key)
);
", "
ALTER TABLE workers ADD COLUMN pr_number INTEGER NOT NULL DEFAULT 0;
ALTER TABLE workers ADD COLUMN pr_url TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN pr_state TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN pr_draft INTEGER NOT NULL DEFAULT 0;
ALTER TABLE workers ADD COLUMN pr_head TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN pr_checks TEXT NOT NULL DEFAULT '';
ALTER TABLE workers ADD COLUMN pr_told INTEGER NOT NULL DEFAULT 0;
", "
CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
", "
ALTER TABLE workers ADD COLUMN title TEXT NOT NULL DEFAULT '';
", "
CREATE TABLE project_settings (
  project_id INTEGER NOT NULL REFERENCES projects(id),
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (project_id, key)
);
"];

const WORKER_COLS: &str = "w.id, w.project_id, p.name, p.root, w.name, w.provider, w.model, \
    w.effort, w.cwd, w.branch, w.backend, w.session, w.window, w.pane, w.status, \
    w.report_status, w.round, w.quiet_secs, w.screen_hash, w.screen_since, w.quiet_reported, \
    w.env, w.spawned_at, w.updated_at, w.activity, w.note, w.task, w.tracker_id, \
    w.pr_number, w.pr_url, w.pr_state, w.pr_draft, w.pr_head, w.pr_checks, w.pr_told, w.title";

pub fn home() -> PathBuf {
    if let Some(dir) = env::var_os("TRANTOR_HOME") {
        return dir.into();
    }
    // A debug build is a build under development, often by a worker that
    // trantor itself started. It must never open, migrate or close the live
    // state, so it gets a throwaway directory of its own per checkout.
    if cfg!(debug_assertions) {
        let mut hasher = DefaultHasher::new();
        env::current_exe().unwrap_or_default().hash(&mut hasher);
        return env::temp_dir().join(format!("trantor-dev-{:08x}", hasher.finish() as u32));
    }
    default_home("trantor")
}

fn default_home(name: &str) -> PathBuf {
    match env::var_os("XDG_STATE_HOME") {
        Some(dir) => PathBuf::from(dir).join(name),
        None => PathBuf::from(env::var_os("HOME").unwrap_or_default())
            .join(".local/state")
            .join(name),
    }
}

// Before trantor this tool was cogitor; its state moves here once.
pub fn carry_over() -> Result<()> {
    let to = home();
    let (from, asked) = match env::var_os("TRANTOR_MIGRATE_FROM") {
        Some(dir) => (PathBuf::from(dir), true),
        None if to == default_home("trantor") => (default_home("cogitor"), false),
        None => return Ok(()),
    };
    if !from.is_dir() {
        return Ok(());
    }
    if fs::read_dir(&to).is_ok_and(|mut d| d.next().is_some()) {
        if asked {
            bail!(
                "{} already holds state; nothing moved from {}",
                to.display(),
                from.display()
            );
        }
        return Ok(());
    }
    // Held until the move is done, so no daemon can start in the old directory meanwhile.
    let lock = match File::open(from.join("daemon.lock")) {
        Ok(lock) => Some(lock),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("could not open the old daemon lock"),
    };
    if lock.as_ref().is_some_and(|l| l.try_lock().is_err()) {
        bail!(
            "a daemon still runs from {}; run `cogitor daemon stop` first, then try again",
            from.display()
        );
    }
    // In WAL mode the newest commits may sit in the -wal file, so it moves with
    // the database. The database moves last: once it has its new name, this step is done.
    if !from.join("trantor.db").exists() {
        for suffix in ["-wal", "-shm", ""] {
            let old = from.join(format!("cogitor.db{suffix}"));
            if old.exists() {
                fs::rename(&old, from.join(format!("trantor.db{suffix}")))
                    .with_context(|| format!("could not rename {}", old.display()))?;
            }
        }
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&from, &to)
        .with_context(|| format!("could not move {} to {}", from.display(), to.display()))?;
    eprintln!("trantor: moved the state in {} to {}", from.display(), to.display());
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
pub struct Worker {
    pub id: i64,
    pub project_id: i64,
    pub project: String,
    pub root: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub cwd: String,
    pub branch: String,
    pub backend: String,
    pub session: String,
    pub window: String,
    pub pane: String,
    pub status: String,
    pub report_status: String,
    pub round: i64,
    pub quiet_secs: i64,
    pub screen_hash: String,
    pub screen_since: i64,
    pub quiet_reported: bool,
    pub env: String,
    pub spawned_at: i64,
    pub updated_at: i64,
    pub activity: String,
    pub note: String,
    pub task: String,
    pub tracker_id: i64,
    pub pr_number: i64,
    pub pr_url: String,
    pub pr_state: String,
    pub pr_draft: bool,
    pub pr_head: String,
    pub pr_checks: String,
    pub pr_told: i64,
    pub title: String,
}

impl Worker {
    pub fn pr(&self) -> String {
        if self.pr_number == 0 {
            return String::new();
        }
        let what = match self.pr_state.as_str() {
            "open" if self.pr_draft => "draft",
            "open" if !self.pr_checks.is_empty() => &self.pr_checks,
            state => state,
        };
        format!("#{} {what}", self.pr_number)
    }

    pub fn pane(&self) -> Pane {
        Pane {
            session: self.session.clone(),
            window: self.window.clone(),
            pane: self.pane.clone(),
        }
    }

    pub fn state(&self) -> String {
        match self.status.as_str() {
            "reported" => self.report_status.to_lowercase(),
            "working" if self.activity == "waiting" => "waiting".into(),
            "working" if self.activity == "idle" => "idle".into(),
            "working" if self.quiet_reported => "quiet".into(),
            other => other.into(),
        }
    }
}

pub struct NewWorker<'a> {
    pub project_id: i64,
    pub name: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub cwd: &'a str,
    pub branch: &'a str,
    pub backend: &'a str,
    pub pane: &'a Pane,
    pub quiet_secs: i64,
    pub env: &'a str,
    pub task: &'a str,
    pub tracker_id: i64,
    pub title: &'a str,
}

pub struct TrackerRow {
    pub id: i64,
    pub account: Account,
}

pub struct Link {
    pub tracker_id: i64,
    pub key: String,
    pub project_id: i64,
    pub project: String,
    pub root: String,
    pub filter: String,
}

#[derive(Clone, Serialize)]
pub struct IssueRow {
    pub tracker_id: i64,
    #[serde(flatten)]
    pub issue: Issue,
    pub project: String,
    pub root: String,
    pub done_at: i64,
}

pub struct ProjectRow {
    pub id: i64,
    pub root: String,
    pub name: String,
    pub session: String,
}

pub struct Wake {
    pub project: String,
    pub worker: String,
    pub detail: String,
}

pub struct Scope {
    pub project_id: Option<i64>,
    pub names: Vec<String>,
}

impl Scope {
    pub fn covers(&self, w: &Worker) -> bool {
        self.project_id.is_none_or(|id| id == w.project_id)
            && (self.names.is_empty() || self.names.contains(&w.name))
    }
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open() -> Result<Store> {
        let dir = home();
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        let conn = Connection::open(dir.join("trantor.db"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        let store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let version = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
        if version(&self.conn)? as usize >= MIGRATIONS.len() {
            return Ok(());
        }
        // Two processes can both see an old version; only the one that holds
        // the write lock may apply a step, so the version is read again inside it.
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let from = version(&self.conn)? as usize;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(from) {
            self.conn.execute_batch(sql)?;
            self.conn
                .execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        }
        self.conn.execute_batch("COMMIT")?;
        Ok(())
    }

    pub fn project_upsert(&self, root: &str, name: &str) -> Result<ProjectRow> {
        self.conn.execute(
            "INSERT OR IGNORE INTO projects (root, name) VALUES (?1, ?2)",
            params![root, name],
        )?;
        self.project_by_root(root)?
            .context("project row vanished after insert")
    }

    pub fn project_by_root(&self, root: &str) -> Result<Option<ProjectRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, root, name, session FROM projects WHERE root = ?1",
                params![root],
                |r| {
                    Ok(ProjectRow {
                        id: r.get(0)?,
                        root: r.get(1)?,
                        name: r.get(2)?,
                        session: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_project_session(&self, id: i64, session: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET session = ?1 WHERE id = ?2",
            params![session, id],
        )?;
        Ok(())
    }

    // Archived rows too; updated_at stays, since the board shows it as time in state.
    pub fn move_cwd(&self, project_id: i64, from: &str, to: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workers SET cwd = ?3 || substr(cwd, length(?2) + 1) WHERE project_id = ?1 \
             AND (cwd = ?2 OR substr(cwd, 1, length(?2) + 1) = ?2 || '/')",
            params![project_id, from, to],
        )?;
        Ok(())
    }

    pub fn env_defaults(&self, project_id: i64) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT key, value FROM project_env WHERE project_id = ?1 ORDER BY key",
        )?;
        let rows = stmt.query_map(params![project_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn env_set(&self, project_id: i64, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO project_env (project_id, key, value) VALUES (?1, ?2, ?3) \
             ON CONFLICT (project_id, key) DO UPDATE SET value = ?3",
            params![project_id, key, value],
        )?;
        Ok(())
    }

    pub fn env_unset(&self, project_id: i64, key: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM project_env WHERE project_id = ?1 AND key = ?2",
            params![project_id, key],
        )? > 0)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(value) => self.conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                 ON CONFLICT (key) DO UPDATE SET value = ?2",
                params![key, value],
            )?,
            None => self
                .conn
                .execute("DELETE FROM settings WHERE key = ?1", params![key])?,
        };
        Ok(())
    }

    pub fn project_setting(&self, project_id: i64, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM project_settings WHERE project_id = ?1 AND key = ?2",
                params![project_id, key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_project_setting(&self, project_id: i64, key: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(value) => self.conn.execute(
                "INSERT INTO project_settings (project_id, key, value) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (project_id, key) DO UPDATE SET value = ?3",
                params![project_id, key, value],
            )?,
            None => self.conn.execute(
                "DELETE FROM project_settings WHERE project_id = ?1 AND key = ?2",
                params![project_id, key],
            )?,
        };
        Ok(())
    }

    fn select_workers(&self, filter: &str, args: &[&dyn ToSql]) -> Result<Vec<Worker>> {
        let sql = format!(
            "SELECT {WORKER_COLS} FROM workers w JOIN projects p ON p.id = w.project_id \
             WHERE w.archived = 0 AND {filter} ORDER BY w.spawned_at, w.id"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(args, worker_from)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn worker(&self, project_id: i64, name: &str) -> Result<Option<Worker>> {
        Ok(self
            .select_workers("w.project_id = ?1 AND w.name = ?2", &[&project_id, &name])?
            .pop())
    }

    pub fn worker_at(&self, root: &str, name: &str) -> Result<Option<Worker>> {
        Ok(self
            .select_workers("p.root = ?1 AND w.name = ?2", &[&root, &name])?
            .pop())
    }

    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))?)
    }

    pub fn workers_named(&self, name: &str) -> Result<Vec<Worker>> {
        self.select_workers("w.name = ?1", &[&name])
    }

    pub fn workers(&self, project_id: Option<i64>) -> Result<Vec<Worker>> {
        match project_id {
            Some(id) => self.select_workers("w.project_id = ?1", &[&id]),
            None => self.select_workers("1 = 1", &[]),
        }
    }

    pub fn workers_with_status(&self, status: &str) -> Result<Vec<Worker>> {
        self.select_workers("w.status = ?1", &[&status])
    }

    pub fn insert_worker(&self, w: &NewWorker) -> Result<i64> {
        let t = now();
        self.conn.execute(
            "INSERT INTO workers (project_id, name, provider, model, effort, cwd, branch, backend, \
             session, window, pane, status, quiet_secs, screen_since, env, spawned_at, updated_at, \
             task, tracker_id, title) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'working', ?12, ?13, ?14, ?13, ?13, \
             ?15, ?16, ?17)",
            params![
                w.project_id,
                w.name,
                w.provider,
                w.model,
                w.effort,
                w.cwd,
                w.branch,
                w.backend,
                w.pane.session,
                w.pane.window,
                w.pane.pane,
                w.quiet_secs,
                t,
                w.env,
                w.task,
                w.tracker_id,
                w.title
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update(&self, id: i64, sets: &[(&str, &dyn ToSql)]) -> Result<()> {
        self.write(id, sets, now())
    }

    // Screen and pull request bookkeeping must not move updated_at, which the
    // board shows as the time a worker has spent in its current state.
    pub fn update_screen(&self, id: i64, sets: &[(&str, &dyn ToSql)]) -> Result<()> {
        self.write(id, sets, 0)
    }

    fn write(&self, id: i64, sets: &[(&str, &dyn ToSql)], t: i64) -> Result<()> {
        let mut sql = String::from("UPDATE workers SET ");
        let mut args: Vec<&dyn ToSql> = Vec::new();
        for (col, value) in sets {
            args.push(*value);
            sql.push_str(&format!("{col} = ?{}, ", args.len()));
        }
        args.push(&t);
        sql.push_str(&format!("updated_at = MAX(updated_at, ?{}) ", args.len()));
        args.push(&id);
        sql.push_str(&format!("WHERE id = ?{}", args.len()));
        self.conn.execute(&sql, &args[..])?;
        Ok(())
    }

    // Archived rows count too: a ticket started again reuses its branch and PR.
    pub fn pr_told(&self, tracker_id: i64, task: &str, number: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM workers WHERE tracker_id = ?1 AND task = ?2 AND pr_told = ?3 LIMIT 1",
                params![tracker_id, task, number],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn archive(&self, worker_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE workers SET archived = 1 WHERE id = ?1",
            params![worker_id],
        )?;
        Ok(())
    }

    pub fn tracker_upsert(&self, a: &Account) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO trackers (kind, site, account, secret) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (kind, site) DO UPDATE SET account = ?3, secret = ?4",
            params![a.kind, a.site, a.account, a.secret],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM trackers WHERE kind = ?1 AND site = ?2",
            params![a.kind, a.site],
            |r| r.get(0),
        )?)
    }

    pub fn trackers(&self) -> Result<Vec<TrackerRow>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, kind, site, account, secret FROM trackers ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(TrackerRow {
                id: r.get(0)?,
                account: Account {
                    kind: r.get(1)?,
                    site: r.get(2)?,
                    account: r.get(3)?,
                    secret: r.get(4)?,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn link_set(&self, tracker_id: i64, key: &str, project_id: i64, filter: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO links (tracker_id, key, project_id, filter) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (tracker_id, key) DO UPDATE SET project_id = ?3, filter = ?4",
            params![tracker_id, key, project_id, filter],
        )?;
        Ok(())
    }

    pub fn links(&self) -> Result<Vec<Link>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT l.tracker_id, l.key, l.project_id, p.name, p.root, l.filter FROM links l \
             JOIN projects p ON p.id = l.project_id ORDER BY l.tracker_id, l.key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Link {
                tracker_id: r.get(0)?,
                key: r.get(1)?,
                project_id: r.get(2)?,
                project: r.get(3)?,
                root: r.get(4)?,
                filter: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // With prune, issues the tracker no longer returns leave the cache.
    pub fn put_issues(
        &self,
        tracker_id: i64,
        project_key: &str,
        issues: &[Issue],
        prune: bool,
    ) -> Result<()> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let done = self.write_issues(tracker_id, project_key, issues, prune);
        self.conn
            .execute_batch(if done.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        done
    }

    fn write_issues(
        &self,
        tracker_id: i64,
        project_key: &str,
        issues: &[Issue],
        prune: bool,
    ) -> Result<()> {
        let t = now();
        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO issues (tracker_id, key, project_key, title, status, category, kind, \
             assignee, priority, url, position, seen_at, done_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, \
             CASE WHEN ?6 = 'done' THEN ?12 ELSE 0 END) \
             ON CONFLICT (tracker_id, key) DO UPDATE SET title = ?4, status = ?5, kind = ?7, \
             assignee = ?8, priority = ?9, url = ?10, seen_at = ?12, \
             position = CASE WHEN ?13 THEN ?11 ELSE position END, \
             done_at = CASE WHEN ?6 != 'done' THEN 0 WHEN category = 'done' THEN done_at ELSE ?12 END, \
             category = ?6",
        )?;
        for (i, issue) in issues.iter().enumerate() {
            stmt.execute(params![
                tracker_id,
                issue.key,
                issue.project_key,
                issue.title,
                issue.status,
                issue.category,
                issue.kind,
                issue.assignee,
                issue.priority,
                issue.url,
                i as i64,
                t,
                prune
            ])?;
        }
        if !prune {
            return Ok(());
        }
        self.conn.execute(
            "DELETE FROM issues WHERE tracker_id = ?1 AND project_key = ?2 AND seen_at < ?3",
            params![tracker_id, project_key, t],
        )?;
        Ok(())
    }

    pub fn issues(&self, project_id: Option<i64>) -> Result<Vec<IssueRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT i.tracker_id, i.key, i.project_key, i.title, i.status, i.category, i.kind, \
             i.assignee, i.priority, i.url, p.name, p.root, i.done_at, l.project_id FROM issues i \
             JOIN links l ON l.tracker_id = i.tracker_id AND l.key = i.project_key \
             JOIN projects p ON p.id = l.project_id ORDER BY p.name, i.position",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(13)?,
                IssueRow {
                    tracker_id: r.get(0)?,
                    issue: Issue {
                        key: r.get(1)?,
                        project_key: r.get(2)?,
                        title: r.get(3)?,
                        status: r.get(4)?,
                        category: r.get(5)?,
                        kind: r.get(6)?,
                        assignee: r.get(7)?,
                        priority: r.get(8)?,
                        url: r.get(9)?,
                    },
                    project: r.get(10)?,
                    root: r.get(11)?,
                    done_at: r.get(12)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (owner, issue) = row?;
            if project_id.is_none_or(|id| id == owner) {
                out.push(issue);
            }
        }
        Ok(out)
    }

    pub fn event(&self, worker_id: i64, kind: &str, detail: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO events (ts, worker_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
            params![now(), worker_id, kind, detail],
        )?;
        Ok(())
    }

    // The status change and its event land together, so a waiter never sees a
    // worker stop working without the event that says why.
    pub fn transition(
        &self,
        id: i64,
        sets: &[(&str, &dyn ToSql)],
        kind: &str,
        detail: &str,
    ) -> Result<()> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let done = self
            .update(id, sets)
            .and_then(|_| self.event(id, kind, detail));
        self.conn
            .execute_batch(if done.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        done
    }

    pub fn settle(&self, worker_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE events SET delivered = 1 WHERE worker_id = ?1 AND delivered = 0",
            params![worker_id],
        )?;
        Ok(())
    }

    pub fn take_wakes(&self, scope: &Scope) -> Result<Vec<Wake>> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let taken = self.pending_wakes(scope);
        self.conn
            .execute_batch(if taken.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        taken
    }

    fn pending_wakes(&self, scope: &Scope) -> Result<Vec<Wake>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.seq, w.project_id, p.name, w.name, e.detail FROM events e \
             JOIN workers w ON w.id = e.worker_id JOIN projects p ON p.id = w.project_id \
             WHERE e.delivered = 0 AND e.kind IN ('reported', 'dead', 'quiet', 'waiting', 'idle') ORDER BY e.seq",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                Wake {
                    project: r.get(2)?,
                    worker: r.get(3)?,
                    detail: r.get(4)?,
                },
            ))
        })?;
        let mut wakes = Vec::new();
        for row in rows {
            let (seq, project_id, wake) = row?;
            let in_scope = scope.project_id.is_none_or(|id| id == project_id)
                && (scope.names.is_empty() || scope.names.contains(&wake.worker));
            if in_scope {
                self.conn.execute(
                    "UPDATE events SET delivered = 1 WHERE seq = ?1",
                    params![seq],
                )?;
                wakes.push(wake);
            }
        }
        Ok(wakes)
    }
}

fn worker_from(r: &Row) -> rusqlite::Result<Worker> {
    Ok(Worker {
        id: r.get(0)?,
        project_id: r.get(1)?,
        project: r.get(2)?,
        root: r.get(3)?,
        name: r.get(4)?,
        provider: r.get(5)?,
        model: r.get(6)?,
        effort: r.get(7)?,
        cwd: r.get(8)?,
        branch: r.get(9)?,
        backend: r.get(10)?,
        session: r.get(11)?,
        window: r.get(12)?,
        pane: r.get(13)?,
        status: r.get(14)?,
        report_status: r.get(15)?,
        round: r.get(16)?,
        quiet_secs: r.get(17)?,
        screen_hash: r.get(18)?,
        screen_since: r.get(19)?,
        quiet_reported: r.get(20)?,
        env: r.get(21)?,
        spawned_at: r.get(22)?,
        updated_at: r.get(23)?,
        activity: r.get(24)?,
        note: r.get(25)?,
        task: r.get(26)?,
        tracker_id: r.get(27)?,
        pr_number: r.get(28)?,
        pr_url: r.get(29)?,
        pr_state: r.get(30)?,
        pr_draft: r.get(31)?,
        pr_head: r.get(32)?,
        pr_checks: r.get(33)?,
        pr_told: r.get(34)?,
        title: r.get(35)?,
    })
}
