use std::env;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

const SKILL: &str = include_str!("../skills/cogitor/SKILL.md");

pub fn show() {
    print!("{SKILL}");
}

pub fn install(dir: Option<PathBuf>, force: bool) -> Result<u8> {
    let dir = dir.unwrap_or_else(|| {
        PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".claude/skills")
    });
    let path = dir.join("cogitor/SKILL.md");
    match fs::read(&path) {
        Ok(old) if old == SKILL.as_bytes() => {
            println!("{} is up to date", path.display());
            return Ok(0);
        }
        Ok(_) if !force => {
            eprintln!(
                "cogitor: {} differs from this version's skill; pass --force to replace it",
                path.display()
            );
            return Ok(1);
        }
        _ => {}
    }
    let parent = path.parent().expect("path has a parent");
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    fs::write(&path, SKILL).with_context(|| format!("could not write {}", path.display()))?;
    println!("{}", path.display());
    Ok(0)
}
