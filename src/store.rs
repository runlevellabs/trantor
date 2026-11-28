use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params};
use serde::Serialize;

use crate::mux::Pane;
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
"];

const WORKER_COLS: &str = "w.id, w.project_id, p.name, p.root, w.name, w.provider, w.model, \
    w.effort, w.cwd, w.branch, w.backend, w.session, w.window, w.pane, w.status, \
    w.report_status, w.round, w.quiet_secs, w.screen_hash, w.screen_since, w.quiet_reported, \
    w.env, w.spawned_at, w.updated_at, w.activity, w.note";

pub fn home() -> PathBuf {
    if let Some(dir) = env::var_os("COGITOR_HOME") {
        return dir.into();
    }
    if let Some(dir) = env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("cogitor");
    }
    PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/state/cogitor")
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
}

impl Worker {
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
        let conn = Connection::open(dir.join("cogitor.db"))?;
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
             session, window, pane, status, quiet_secs, screen_since, env, spawned_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'working', ?12, ?13, ?14, ?13, ?13)",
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
                w.env
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update(&self, id: i64, sets: &[(&str, &dyn ToSql)]) -> Result<()> {
        self.write(id, sets, now())
    }

    // Screen bookkeeping must not move updated_at, which the board shows as
    // the time a worker has spent in its current state.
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
    })
}
