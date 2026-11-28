use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Backend, Pane, PaneState, Spawn};
use crate::util::run;

pub struct Rex;

fn rex() -> Command {
    let mut cmd = Command::new("rex");
    cmd.stdin(Stdio::null());
    cmd
}

fn on(pane: &Pane, verb: &[&str]) -> Command {
    let mut cmd = rex();
    cmd.args(verb)
        .args(["-s", &pane.session, "-b", &pane.pane]);
    cmd
}

impl Backend for Rex {
    fn spawn(&self, req: &Spawn) -> Result<Pane> {
        let mut cmd = rex();
        match req.beside {
            Some(anchor) => cmd
                .args(["split", "-s", req.session, "-b", anchor])
                .args(["--split=right", "--ratio", "45", "--label", req.label]),
            None => cmd.args(["window", "new", "-s", req.session, req.label]),
        };
        if req.keep_open {
            cmd.arg("--keep-open");
        }
        cmd.args(["--focus=false", "--json", "-c"])
            .arg(req.cwd)
            .arg("--");
        if !req.env.is_empty() {
            cmd.arg("env");
            cmd.args(req.env.iter().map(|(k, v)| format!("{k}={v}")));
        }
        cmd.args(req.argv);
        let out = run(&mut cmd).context("rex could not open a tab")?;
        let created: Value = serde_json::from_str(&out).context("rex returned unreadable JSON")?;
        let window = created["window_id"].as_str().unwrap_or_default();
        let block = created["block_ids"][0]
            .as_str()
            .context("rex did not return a block ID")?;
        let pane = Pane {
            session: req.session.to_string(),
            window: window.to_string(),
            pane: block.to_string(),
        };
        let _ = run(rex().args(["block", "rename", "-s", req.session, block, req.label]));
        Ok(pane)
    }

    fn state(&self, pane: &Pane) -> PaneState {
        let Ok(out) = run(&mut on(pane, &["block", "call"]).arg("process")) else {
            return PaneState::Gone;
        };
        match serde_json::from_str::<Value>(&out) {
            Ok(v) if !v["last_exit"].is_null() => PaneState::Exited,
            _ => PaneState::Live,
        }
    }

    fn capture(&self, pane: &Pane) -> Result<String> {
        run(&mut on(pane, &["capture"]).arg("--trim"))
    }

    fn send_text(&self, pane: &Pane, text: &str) -> Result<()> {
        run(&mut on(pane, &["send"]).arg("--").arg(text)).map(drop)
    }

    fn send_key(&self, pane: &Pane, key: &str) -> Result<()> {
        run(&mut on(pane, &["send-key"]).arg(key)).map(drop)
    }

    fn focus(&self, pane: &Pane) -> Result<()> {
        run(rex().args(["focus", "-s", &pane.session, &pane.pane])).map(drop)
    }

    fn close(&self, pane: &Pane) -> Result<()> {
        run(rex().args(["block", "close", "-s", &pane.session, &pane.pane])).map(drop)
    }

    fn session_alive(&self, session: &str) -> bool {
        run(rex().args(["session", "inspect", session, "--json"])).is_ok()
    }
}
