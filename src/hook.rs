use std::env;
use std::io::Read;

use anyhow::Result;
use serde_json::Value;

use crate::store::Store;
use crate::worker;

// Called by the agent CLI's own hooks inside a worker's pane. It must stay
// silent and fast: anything it prints lands in the agent's context.
pub fn run() -> Result<()> {
    let (Ok(root), Ok(name)) = (env::var("TRANTOR_PROJECT"), env::var("TRANTOR_WORKER")) else {
        return Ok(());
    };
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let event: Value = serde_json::from_str(&input).unwrap_or(Value::Null);

    let store = Store::open()?;
    let Some(w) = store.worker_at(&root, &name)? else {
        return Ok(());
    };
    if w.status != "working" {
        return Ok(());
    }

    match event["hook_event_name"].as_str().unwrap_or_default() {
        "UserPromptSubmit" | "PostToolUse" if w.activity != "working" => store.update(
            w.id,
            &[
                ("activity", &"working"),
                ("note", &""),
                ("quiet_reported", &false),
            ],
        ),
        "Notification" if w.activity != "waiting" => {
            let kind = event["notification_type"].as_str().unwrap_or_default();
            if !matches!(kind, "" | "permission_prompt" | "elicitation_dialog") {
                return Ok(());
            }
            let message = event["message"].as_str().unwrap_or("needs input").trim();
            store.transition(
                w.id,
                &[("activity", &"waiting"), ("note", &message)],
                "waiting",
                &format!("WAITING {message}; run: trantor peek {name}"),
            )
        }
        "Stop" => {
            if worker::mark_reported(&store, &w)? || w.activity == "idle" {
                return Ok(());
            }
            if let Some(task) = pending(&event) {
                return store.update(
                    w.id,
                    &[("activity", &"working"), ("note", &format!("waiting on {task}"))],
                );
            }
            store.transition(
                w.id,
                &[("activity", &"idle")],
                "idle",
                &format!("IDLE the worker stopped without a report; run: trantor peek {name}"),
            )
        }
        _ => Ok(()),
    }
}

// Claude Code lists what will wake the session again: background tasks still
// in flight and scheduled crons. A stop with either is a pause, not an end.
fn pending(event: &Value) -> Option<String> {
    let running = event["background_tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["status"].as_str().is_none_or(|s| s == "running" || s == "pending"));
    if let Some(t) = running {
        let what = ["description", "command", "id"]
            .iter()
            .find_map(|k| t[*k].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("a background task");
        return Some(what.to_string());
    }
    event["session_crons"]
        .as_array()
        .filter(|c| !c.is_empty())
        .map(|_| "a scheduled prompt".to_string())
}
