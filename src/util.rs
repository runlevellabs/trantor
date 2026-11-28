use std::env;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn parse_duration(s: &str) -> Result<i64> {
    let (digits, unit) = match s.as_bytes().last() {
        Some(b'h') => (&s[..s.len() - 1], 3600),
        Some(b'm') => (&s[..s.len() - 1], 60),
        Some(b's') => (&s[..s.len() - 1], 1),
        _ => (s, 1),
    };
    let n: i64 = digits
        .parse()
        .map_err(|_| anyhow!("bad duration: {s} (use seconds, Nm or Nh)"))?;
    Ok(n * unit)
}

pub fn age(secs: i64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

pub fn local_day(t: i64) -> (i64, String) {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    let day = format!(
        "{} {} {} {}",
        DAYS[tm.tm_wday.rem_euclid(7) as usize],
        tm.tm_mday,
        MONTHS[tm.tm_mon.rem_euclid(12) as usize],
        1900 + tm.tm_year
    );
    tm.tm_hour = 0;
    tm.tm_min = 0;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    (unsafe { libc::mktime(&mut tm) } as i64, day)
}

pub fn mtime(path: &Path) -> Option<i64> {
    let modified = path.metadata().ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
}

pub fn newest_mtime(dir: &Path) -> i64 {
    let mut newest = 0;
    let Ok(entries) = dir.read_dir() else {
        return newest;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let m = if path.is_dir() && !path.is_symlink() {
            newest_mtime(&path)
        } else {
            mtime(&path).unwrap_or(0)
        };
        newest = newest.max(m);
    }
    newest
}

pub fn which(cmd: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths)
        .map(|dir| dir.join(cmd))
        .find(|p| p.is_file())
}

pub fn need(cmd: &str) -> Result<()> {
    if which(cmd).is_none() {
        bail!("missing required command: {cmd}");
    }
    Ok(())
}

pub fn valid_id(s: &str) -> bool {
    let mut chars = s.chars();
    let head = chars.next();
    s.len() <= 40
        && head.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn run(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .with_context(|| format!("could not run {program}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{program}: {}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn read_secret(prompt: &str) -> Result<String> {
    let mut stdin = io::stdin();
    let mut bytes = Vec::new();
    if !stdin.is_terminal() {
        stdin.read_to_end(&mut bytes)?;
    } else {
        eprint!("{prompt}");
        let mut saved = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(0, &mut saved) } != 0 {
            bail!("could not read the terminal settings");
        }
        let mut quiet = saved;
        quiet.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG);
        quiet.c_cc[libc::VMIN] = 1;
        quiet.c_cc[libc::VTIME] = 0;
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &quiet) };
        let mut byte = [0u8];
        let read = loop {
            match stdin.read(&mut byte) {
                Ok(0) => break Ok(()),
                Ok(_) => match byte[0] {
                    b'\n' | b'\r' => break Ok(()),
                    3 | 4 => break Err(anyhow!("cancelled")),
                    8 | 127 => {
                        bytes.pop();
                    }
                    b => bytes.push(b),
                },
                Err(e) => break Err(e.into()),
            }
        };
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) };
        eprintln!();
        read?;
    }
    let token = String::from_utf8(bytes).context("the token is not UTF-8")?;
    let token = token.trim();
    if token.is_empty() {
        bail!("no token given");
    }
    Ok(token.to_string())
}

pub fn table(rows: &[Vec<String>]) {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in rows {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            if c + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}  ", width = widths[c]));
            }
        }
        println!("{}", line.trim_end());
    }
}
