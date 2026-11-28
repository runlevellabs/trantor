pub mod rex;

use std::env;
use std::path::Path;

use anyhow::{Result, bail};

#[derive(Clone, Debug)]
pub struct Pane {
    pub session: String,
    pub window: String,
    pub pane: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PaneState {
    Live,
    Exited,
    Gone,
}

impl PaneState {
    pub fn as_str(self) -> &'static str {
        match self {
            PaneState::Live => "live",
            PaneState::Exited => "exited",
            PaneState::Gone => "gone",
        }
    }
}

pub struct Spawn<'a> {
    pub session: &'a str,
    pub label: &'a str,
    pub cwd: &'a Path,
    pub argv: &'a [String],
    pub env: &'a [(String, String)],
    pub beside: Option<&'a str>,
    pub keep_open: bool,
}

pub trait Backend {
    fn spawn(&self, req: &Spawn) -> Result<Pane>;
    fn state(&self, pane: &Pane) -> PaneState;
    fn capture(&self, pane: &Pane) -> Result<String>;
    fn send_text(&self, pane: &Pane, text: &str) -> Result<()>;
    fn send_key(&self, pane: &Pane, key: &str) -> Result<()>;
    fn focus(&self, pane: &Pane) -> Result<()>;
    fn close(&self, pane: &Pane) -> Result<()>;
    fn session_alive(&self, session: &str) -> bool;
}

pub fn get(name: &str) -> Result<Box<dyn Backend>> {
    match name {
        "rex" => Ok(Box::new(rex::Rex)),
        other => bail!("unknown terminal backend: {other}"),
    }
}

pub fn current_pane() -> Result<String> {
    match env::var("REX_BLOCK") {
        Ok(pane) if !pane.is_empty() => Ok(pane),
        _ => bail!("cannot tell which pane this is: run cogitor inside a Rex pane"),
    }
}

pub fn current() -> Result<(&'static str, String)> {
    match env::var("REX_SESSION") {
        Ok(session) if !session.is_empty() => Ok(("rex", session)),
        _ => bail!("no terminal backend found: run cogitor inside a Rex pane or pass --session"),
    }
}
