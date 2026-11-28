use anyhow::{Result, bail};

use crate::project::Project;
use crate::store::Store;
use crate::util::table;

#[derive(Clone, Copy)]
pub enum Form {
    Choice,
    Word,
    List,
    Text,
}

pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    pub form: Form,
    pub choices: &'static [&'static str],
}

pub const ALL: &[Setting] = &[
    Setting {
        key: "worker.provider",
        label: "Worker provider",
        default: "claude",
        form: Form::Choice,
        choices: &["claude", "gpt", "gemini"],
    },
    Setting {
        key: "worker.model",
        label: "Worker model",
        default: "",
        form: Form::Word,
        choices: &[],
    },
    Setting {
        key: "worker.effort",
        label: "Worker effort",
        default: "high",
        form: Form::Choice,
        choices: &["medium", "high", "xhigh"],
    },
    Setting {
        key: "workers.per_tab",
        label: "Workers per tab",
        default: "4",
        form: Form::Choice,
        choices: &["1", "2", "3", "4", "5", "6", "7", "8"],
    },
    Setting {
        key: "open.target",
        label: "o opens",
        default: "pr",
        form: Form::Choice,
        choices: &["pr", "ticket"],
    },
];

pub const PROJECT: &[Setting] = &[
    Setting {
        key: "ticket.skills",
        label: "Ticket skills",
        default: "",
        form: Form::List,
        choices: &[],
    },
    Setting {
        key: "ticket.instructions",
        label: "Ticket instructions",
        default: "",
        form: Form::Text,
        choices: &[],
    },
    Setting {
        key: "ticket.delivery",
        label: "Ticket delivery",
        default: "branch",
        form: Form::Choice,
        choices: &["branch", "pr"],
    },
];

impl Setting {
    pub fn allowed(&self) -> String {
        match (self.form, self.choices) {
            (Form::Word, _) => "an exact model ID, or empty for the provider's default".into(),
            (Form::List, _) => "skill names separated by commas, or empty for none".into(),
            (Form::Text, _) => "any text, or empty for none".into(),
            (Form::Choice, ["1", .., last]) => format!("a whole number from 1 to {last}"),
            (Form::Choice, choices) => choices.join(", "),
        }
    }

    pub fn check(&self, value: &str) -> Result<()> {
        let fits = match self.form {
            Form::Choice => self.choices.contains(&value),
            Form::Word => !value.chars().any(char::is_whitespace),
            Form::List => skills(value).all(|s| !s.chars().any(char::is_whitespace)),
            Form::Text => true,
        };
        if !fits {
            bail!("{} cannot be {value:?}; use {}", self.key, self.allowed());
        }
        Ok(())
    }

    pub fn shown(&self, value: Option<&str>) -> String {
        match (value.unwrap_or(self.default), self.form) {
            ("", Form::Word) => "provider default".into(),
            ("", _) => "none".into(),
            (v, _) => v.into(),
        }
    }

    pub fn next(&self, value: Option<&str>, delta: isize) -> Option<&'static str> {
        let n = self.choices.len() as isize;
        let here = self
            .choices
            .iter()
            .position(|c| *c == value.unwrap_or(self.default))? as isize;
        Some(self.choices[(here + delta).rem_euclid(n) as usize])
    }

    pub fn per_project(&self) -> bool {
        PROJECT.iter().any(|s| s.key == self.key)
    }
}

pub fn skills(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim).filter(|s| !s.is_empty())
}

pub fn find(key: &str) -> Result<&'static Setting> {
    match ALL.iter().chain(PROJECT).find(|s| s.key == key) {
        Some(s) => Ok(s),
        None => bail!(
            "unknown setting: {key}; use {}",
            ALL.iter()
                .chain(PROJECT)
                .map(|s| s.key)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn owner(s: &Setting, project: Option<i64>) -> Result<Option<i64>> {
    match (s.per_project(), project) {
        (false, _) => Ok(None),
        (true, Some(id)) => Ok(Some(id)),
        (true, None) => bail!(
            "{} belongs to a project, and this directory is in none that trantor knows; \
             run it inside one or pass -p DIR",
            s.key
        ),
    }
}

fn stored(store: &Store, project: Option<i64>, s: &Setting) -> Result<Option<String>> {
    match owner(s, project)? {
        None => store.setting(s.key),
        Some(id) => store.project_setting(id, s.key),
    }
}

pub fn get(store: &Store, key: &str) -> Result<String> {
    get_in(store, None, key)
}

pub fn get_in(store: &Store, project: Option<i64>, key: &str) -> Result<String> {
    let s = find(key)?;
    Ok(stored(store, project, s)?.unwrap_or_else(|| s.default.into()))
}

pub fn set(store: &Store, project: Option<i64>, key: &str, value: Option<&str>) -> Result<()> {
    let s = find(key)?;
    let owner = owner(s, project)?;
    let value = value.map(|v| match s.form {
        Form::List => skills(v).collect::<Vec<_>>().join(", "),
        _ => v.trim().to_string(),
    });
    let value = value.as_deref().filter(|v| !v.is_empty());
    if let Some(v) = value {
        s.check(v)?;
    }
    match owner {
        Some(id) => store.set_project_setting(id, key, value),
        None => store.set_setting(key, value),
    }
}

fn rows(store: &Store, project: Option<i64>, all: &[Setting]) -> Result<()> {
    let mut rows = vec![vec!["KEY".into(), "VALUE".into(), String::new()]];
    for s in all {
        let value = stored(store, project, s)?;
        rows.push(vec![
            s.key.into(),
            value.clone().unwrap_or_else(|| s.default.into()),
            if value.is_none() {
                "(default)".into()
            } else {
                String::new()
            },
        ]);
    }
    table(&rows);
    Ok(())
}

pub fn config(
    store: &Store,
    project: Option<&Project>,
    key: Option<&str>,
    value: Option<&str>,
    unset: Option<&str>,
) -> Result<()> {
    let id = project.map(|p| p.id);
    if let Some(key) = unset {
        set(store, id, key, None)?;
        println!("{key} = {} (default)", find(key)?.shown(None));
        return Ok(());
    }
    match (key, value) {
        (None, _) => {
            rows(store, None, ALL)?;
            if let Some(p) = project {
                println!("\n{}", p.name);
                rows(store, id, PROJECT)?;
            }
        }
        (Some(key), None) => println!("{}", get_in(store, id, key)?),
        (Some(key), Some(value)) => {
            set(store, id, key, Some(value))?;
            println!("{key} = {}", get_in(store, id, key)?);
        }
    }
    Ok(())
}
