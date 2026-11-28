use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("could not run git")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn ok(dir: &Path, args: &[&str]) -> bool {
    git(dir, args).is_ok()
}

pub fn default_branch(root: &Path) -> Option<String> {
    let remote_head = git(
        root,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    )
    .ok()
    .map(|s| s.trim_start_matches("origin/").to_string());
    let configured = git(root, &["config", "init.defaultBranch"]).ok();
    [
        remote_head,
        configured,
        Some("main".into()),
        Some("master".into()),
    ]
    .into_iter()
    .flatten()
    .find(|b| {
        !b.is_empty()
            && ok(
                root,
                &["show-ref", "-q", "--verify", &format!("refs/heads/{b}")],
            )
    })
}
