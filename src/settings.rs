use anyhow::{Result, bail};

use crate::store::Store;
use crate::util::table;

pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    pub choices: &'static [&'static str],
}

pub const ALL: &[Setting] = &[
    Setting {
        key: "worker.provider",
        label: "Worker provider",
        default: "claude",
        choices: &["claude", "gpt", "gemini"],
    },
    Setting {
        key: "worker.model",
        label: "Worker model",
        default: "",
        choices: &[],
    },
    Setting {
        key: "worker.effort",
        label: "Worker effort",
        default: "high",
        choices: &["medium", "high", "xhigh"],
    },
    Setting {
        key: "workers.per_tab",
        label: "Workers per tab",
        default: "4",
        choices: &["1", "2", "3", "4", "5", "6", "7", "8"],
    },
    Setting {
        key: "open.target",
        label: "o opens",
        default: "pr",
        choices: &["pr", "ticket"],
    },
];

impl Setting {
    pub fn allowed(&self) -> String {
        match self.choices {
            [] => "an exact model ID, or empty for the provider's default".into(),
            ["1", .., last] => format!("a whole number from 1 to {last}"),
            choices => choices.join(", "),
        }
    }

    pub fn check(&self, value: &str) -> Result<()> {
        let fits = match self.choices {
            [] => !value.chars().any(char::is_whitespace),
            choices => choices.contains(&value),
        };
        if !fits {
            bail!("{} cannot be {value:?}; use {}", self.key, self.allowed());
        }
        Ok(())
    }

    pub fn shown(&self, value: Option<&str>) -> String {
        match value.unwrap_or(self.default) {
            "" => "provider default".into(),
            v => v.into(),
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
}

pub fn find(key: &str) -> Result<&'static Setting> {
    match ALL.iter().find(|s| s.key == key) {
        Some(s) => Ok(s),
        None => bail!(
            "unknown setting: {key}; use {}",
            ALL.iter().map(|s| s.key).collect::<Vec<_>>().join(", ")
        ),
    }
}

pub fn get(store: &Store, key: &str) -> Result<String> {
    let s = find(key)?;
    Ok(store.setting(key)?.unwrap_or_else(|| s.default.into()))
}

pub fn set(store: &Store, key: &str, value: Option<&str>) -> Result<()> {
    let s = find(key)?;
    let value = value.filter(|v| !v.is_empty());
    if let Some(v) = value {
        s.check(v)?;
    }
    store.set_setting(key, value)
}

pub fn config(
    store: &Store,
    key: Option<&str>,
    value: Option<&str>,
    unset: Option<&str>,
) -> Result<()> {
    if let Some(key) = unset {
        set(store, key, None)?;
        println!("{key} = {} (default)", find(key)?.shown(None));
        return Ok(());
    }
    match (key, value) {
        (None, _) => {
            let mut rows = vec![vec!["KEY".into(), "VALUE".into(), String::new()]];
            for s in ALL {
                let value = store.setting(s.key)?;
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
        }
        (Some(key), None) => println!("{}", get(store, key)?),
        (Some(key), Some(value)) => {
            set(store, key, Some(value))?;
            println!("{key} = {}", get(store, key)?);
        }
    }
    Ok(())
}
