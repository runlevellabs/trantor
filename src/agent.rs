use std::env;
use std::path::Path;

use anyhow::{Result, bail};

use crate::util::{need, which};

const CLAUDE_MODEL: &str = "claude-opus-5-5";
const CLAUDE_EFFORT: &str = "high";

pub struct Request<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub permission: Option<&'a str>,
    pub command: Option<&'a str>,
    pub name: &'a str,
    pub cwd: &'a Path,
    pub worker_dir: &'a Path,
    pub worktree: bool,
    pub hooks: &'a Path,
}

pub struct Launch {
    pub provider: &'static str,
    pub argv: Vec<String>,
    pub model: String,
    pub effort: String,
}

pub fn canonical(provider: &str) -> &str {
    match provider {
        "codex" | "openai" => "gpt",
        p => p,
    }
}

pub fn launch(r: &Request) -> Result<Launch> {
    let provider = match (r.provider.map(canonical), r.command) {
        (None | Some("custom"), Some(_)) => "custom",
        (Some("custom"), None) => bail!("the custom provider needs --command"),
        (Some(p), Some(_)) => bail!("--command cannot be combined with --provider {p}"),
        (None | Some("claude"), None) => "claude",
        (Some("gpt"), None) => "gpt",
        (Some("gemini"), None) => "gemini",
        (Some(p), None) => bail!("unknown provider: {p} (use claude, gpt, gemini or --command)"),
    };
    if let Some(model) = r.model {
        let family = ["claude", "gpt", "gemini"]
            .into_iter()
            .find(|f| model.starts_with(&format!("{f}-")));
        if provider != "custom" && family.is_some_and(|f| f != provider) {
            bail!("model {model} does not belong to provider {provider}");
        }
    }

    let spec = r.worker_dir.join("spec.md");
    let prompt = format!(
        "You are worker {} for an orchestrator agent. Read {} in full and carry it out. \
         It ends with the reporting protocol you must follow. This pane sits in a terminal \
         session that belongs to the user: do not rename the session, its tabs or its panes, \
         whatever your start-up instructions suggest.",
        r.name,
        spec.display()
    );
    let worker_dir = r.worker_dir.to_string_lossy().into_owned();
    let mut model = r.model.map(str::to_string);
    let mut effort = r.effort.map(str::to_string);
    let mut argv: Vec<String> = Vec::new();
    let mut push = |args: &[&str]| argv.extend(args.iter().map(|s| s.to_string()));

    match provider {
        "custom" => push(&["sh", "-c", r.command.unwrap_or_default()]),
        "claude" => {
            need("claude")?;
            let m = model
                .get_or_insert_with(|| env::var("TRANTOR_CLAUDE_MODEL").unwrap_or(CLAUDE_MODEL.into()));
            let e = effort.get_or_insert_with(|| CLAUDE_EFFORT.into());
            let permission = permission(r, "TRANTOR_CLAUDE_PERMISSION", "auto");
            push(&["claude", "--model", m, "--effort", e]);
            push(&["--permission-mode", &permission, "-n", r.name]);
            push(&["--settings", &r.hooks.to_string_lossy()]);
            if r.worktree {
                push(&["--add-dir", &worker_dir]);
            }
            // --add-dir takes several values and would swallow the prompt.
            push(&["--", &prompt]);
        }
        "gpt" => {
            need("codex")?;
            push(&["codex"]);
            if let Some(m) = &model {
                push(&["-m", m]);
            }
            if let Some(e) = &effort {
                push(&["-c", &format!("model_reasoning_effort=\"{e}\"")]);
            }
            push(&["-C", &r.cwd.to_string_lossy()]);
            if r.worktree {
                push(&["--add-dir", &worker_dir]);
            }
            push(&[&prompt]);
        }
        _ if which("agy").is_some() => {
            let permission = permission(r, "TRANTOR_GEMINI_PERMISSION", "auto");
            push(&["agy"]);
            if let Some(m) = &model {
                push(&["--model", m]);
            }
            if let Some(e) = &effort {
                push(&["--effort", e]);
            }
            push(&["--mode", &permission]);
            if r.worktree {
                push(&["--add-dir", &worker_dir]);
            }
            push(&["-i", &prompt]);
        }
        _ => {
            need("gemini")?;
            let permission = permission(r, "TRANTOR_GEMINI_PERMISSION", "auto_edit");
            if let Some(e) = effort.take() {
                eprintln!("note: the gemini CLI has no effort flag; ignoring effort {e}");
            }
            push(&["gemini"]);
            if let Some(m) = &model {
                push(&["-m", m]);
            }
            push(&["--approval-mode", &permission]);
            if r.worktree {
                push(&["--include-directories", &worker_dir]);
            }
            push(&["-i", &prompt]);
        }
    }

    Ok(Launch {
        provider,
        argv,
        model: model.unwrap_or_else(|| "cli-default".into()),
        effort: effort.unwrap_or_else(|| "cli-default".into()),
    })
}

fn permission(r: &Request, var: &str, fallback: &str) -> String {
    r.permission
        .map(str::to_string)
        .or_else(|| env::var(var).ok())
        .unwrap_or_else(|| fallback.into())
}
