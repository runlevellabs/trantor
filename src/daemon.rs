use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::mux::{self, PaneState};
use crate::project::Project;
use crate::store::{self, Store, Worker};
use crate::util::{age, mtime, now};

const TICK: Duration = Duration::from_millis(500);
const SLOW_EVERY: u64 = 10;

fn lock_path() -> PathBuf {
    store::home().join("daemon.lock")
}

fn open_lock() -> Result<File> {
    let dir = store::home();
    fs::create_dir_all(&dir)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path())
        .context("could not open the daemon lock")
}

pub fn pid() -> Option<i32> {
    let mut lock = open_lock().ok()?;
    if lock.try_lock().is_ok() {
        return None;
    }
    let mut text = String::new();
    lock.read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

pub fn ensure() -> Result<()> {
    let lock = open_lock()?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    drop(lock);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(store::home().join("daemon.log"))?;
    let mut cmd = Command::new(env::current_exe()?);
    cmd.args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // The daemon must outlive the pane that happened to start it.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("could not start the daemon")?;
    Ok(())
}

pub fn stop() -> Result<()> {
    match pid() {
        Some(pid) => {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            println!("stopped daemon {pid}");
        }
        None => println!("daemon not running"),
    }
    Ok(())
}

pub fn status() {
    match pid() {
        Some(pid) => println!("daemon running (pid {pid})"),
        None => println!("daemon not running"),
    }
}

pub fn run() -> Result<()> {
    let mut lock = open_lock()?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    lock.set_len(0)?;
    write!(lock, "{}", std::process::id())?;
    lock.flush()?;

    let store = Store::open()?;
    let exe = env::current_exe().ok();
    let built = exe.as_deref().and_then(mtime);
    let mut n: u64 = 0;
    loop {
        // A rebuilt binary means this process runs old code; exit and let the
        // next command start the new one.
        if n % 20 == 0 && exe.as_deref().and_then(mtime) != built {
            return Ok(());
        }
        match store.workers_with_status("working") {
            Ok(workers) => {
                for w in workers {
                    if let Err(e) = check(&store, &w, n % SLOW_EVERY == 0) {
                        eprintln!("{} {}/{}: {e:#}", now(), w.project, w.name);
                    }
                }
            }
            Err(e) => eprintln!("{} store: {e:#}", now()),
        }
        n += 1;
        sleep(TICK);
    }
}

fn check(store: &Store, w: &Worker, slow: bool) -> Result<()> {
    let report = Project::of(w).worker_dir(&w.name).join("report.md");
    // A report younger than two seconds may still be mid-write.
    if mtime(&report).is_some_and(|m| now() - m >= 2)
        && let Some(status) = report_status(&report)
    {
        return store.transition(
            w.id,
            &[("status", &"reported"), ("report_status", &status)],
            "reported",
            &format!("{status} {}", report.display()),
        );
    }
    if !slow {
        return Ok(());
    }

    let backend = mux::get(&w.backend)?;
    let pane = w.pane();
    let dead = match backend.state(&pane) {
        PaneState::Live => None,
        PaneState::Exited => Some(format!(
            "DEAD the worker process exited without a report; run: cogitor peek {}",
            w.name
        )),
        PaneState::Gone => Some("DEAD the pane is gone and no report was written".to_string()),
    };
    if let Some(detail) = dead {
        return store.transition(w.id, &[("status", &"dead")], "dead", &detail);
    }

    // An agent redraws a timer while it works, so an unchanged screen means it
    // stopped, usually at a prompt.
    let screen = backend.capture(&pane).unwrap_or_default();
    let lines: Vec<&str> = screen.lines().collect();
    let mut hasher = DefaultHasher::new();
    lines[lines.len().saturating_sub(30)..].hash(&mut hasher);
    let hash = format!("{:016x}", hasher.finish());
    let t = now();
    if hash != w.screen_hash {
        store.update(
            w.id,
            &[
                ("screen_hash", &hash),
                ("screen_since", &t),
                ("quiet_reported", &false),
            ],
        )?;
    } else if !w.quiet_reported && t - w.screen_since >= w.quiet_secs {
        store.transition(
            w.id,
            &[("quiet_reported", &true)],
            "quiet",
            &format!(
                "QUIET screen unchanged for {} and no report; run: cogitor peek {}",
                age(t - w.screen_since),
                w.name
            ),
        )?;
    }
    Ok(())
}

fn report_status(path: &std::path::Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let status = text.lines().next()?.strip_prefix("STATUS:")?.trim();
    (!status.is_empty()).then(|| status.to_string())
}
