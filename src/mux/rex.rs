use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Backend, Pane, PaneState, Place, Spawn, Tab, Tile};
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
        match &req.place {
            Place::Session { label, tab } => cmd.args(["new", label, "--window", tab]),
            Place::Tab(tab) => cmd.args(["window", "new", "-s", req.session, tab, "--focus=false"]),
            Place::Split { anchor, below, ratio } => cmd
                .args(["split", "-s", req.session, "-b", anchor])
                .arg(if *below { "--split=below" } else { "--split=right" })
                .args(["--ratio", &ratio.to_string(), "--label", req.label, "--focus=false"]),
        };
        if req.keep_open {
            cmd.arg("--keep-open");
        }
        cmd.args(["--json", "-c"]).arg(req.cwd).arg("--");
        if !req.env.is_empty() {
            cmd.arg("env");
            cmd.args(req.env.iter().map(|(k, v)| format!("{k}={v}")));
        }
        cmd.args(req.argv);
        let out = run(&mut cmd).context("rex could not open a pane")?;
        let mut created: Value =
            serde_json::from_str(&out).context("rex returned unreadable JSON")?;
        let session = created["session_id"]
            .as_str()
            .unwrap_or(req.session)
            .to_string();
        if let Some(first) = created.get("initial_windows").map(|w| w[0].clone()) {
            created = first;
        }
        let block = created["block_ids"][0]
            .as_str()
            .context("rex did not return a block ID")?
            .to_string();
        let window = match created["window_id"].as_str() {
            Some(w) => w.to_string(),
            None => window_of(&session, &block).unwrap_or_default(),
        };
        let _ = run(rex().args(["block", "rename", "-s", &session, &block, req.label]));
        Ok(Pane {
            session,
            window,
            pane: block,
        })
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

    // rex focus only moves the session's own focus; the app keeps showing
    // whatever it showed until a client action tells it to go there.
    fn focus(&self, pane: &Pane) -> Result<()> {
        let window = window_of(&pane.session, &pane.pane)?;
        run(rex().args(["focus", "-s", &pane.session, &pane.pane]))?;
        run(rex().args([
            "do",
            "session.select",
            &format!("session_id={}", pane.session),
            &format!("window_id={window}"),
        ]))
        .context("the Rex app did not switch to the worker")?;
        Ok(())
    }

    fn close(&self, pane: &Pane) -> Result<()> {
        run(rex().args(["block", "close", "-s", &pane.session, &pane.pane])).map(drop)
    }

    fn session_alive(&self, session: &str) -> bool {
        run(rex().args(["session", "inspect", session, "--json"])).is_ok()
    }

    fn tabs(&self, session: &str) -> Result<Vec<Tab>> {
        let out = run(rex().args(["session", "inspect", session, "--json"]))?;
        let found: Value = serde_json::from_str(&out).context("rex returned unreadable JSON")?;
        let windows = found["windows"].as_array().cloned().unwrap_or_default();
        Ok(windows
            .iter()
            .map(|w| {
                let mut tiles = Vec::new();
                for layer in w["layers"].as_array().into_iter().flatten() {
                    leaves(&layer["layout"], &mut tiles);
                }
                Tab {
                    label: w["label"].as_str().unwrap_or_default().to_string(),
                    tiles,
                }
            })
            .collect())
    }
}

fn leaves(node: &Value, tiles: &mut Vec<Tile>) {
    if let Some(pane) = node["block_id"].as_str() {
        let r = |i: usize| node["rect"][i].as_f64().unwrap_or(0.0);
        tiles.push(Tile {
            pane: pane.to_string(),
            rect: [r(0), r(1), r(2), r(3)],
        });
    }
    let split = &node["split"];
    if !split.is_null() {
        leaves(&split["before"], tiles);
        leaves(&split["after"], tiles);
    }
}

fn window_of(session: &str, pane: &str) -> Result<String> {
    let out = run(rex()
        .args(["block", "inspect", "-s", session, pane])
        .arg("--json"))?;
    let found: Value = serde_json::from_str(&out).context("rex returned unreadable JSON")?;
    found["block"]["window_id"]
        .as_str()
        .map(String::from)
        .context("the worker's pane is in no tab")
}
