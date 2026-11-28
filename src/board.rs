use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::daemon;
use crate::mux;
use crate::settings::{self, Setting};
use crate::store::{IssueRow, Store, Worker};
use crate::task::worker_for;
use crate::util::{age, local_day, now, which};
use crate::worker::report_path;

const WORKER_GROUPS: [&str; 4] = ["Needs you", "Working", "Done", "Closed"];
const ISSUE_GROUPS: [&str; 3] = ["In progress", "Up next", "Done"];
const TODAY_GROUPS: [&str; 5] = [
    "Ready to merge",
    "Needs you",
    "In progress",
    "Up next",
    "Done since yesterday",
];
const READY: usize = 0;
const NEEDS_YOU: usize = 1;
const IN_PROGRESS: usize = 2;
const UP_NEXT: usize = 3;
const DONE_LATELY: usize = 4;
const UP_NEXT_PER_PROJECT: usize = 5;
const CLOSED_FOR: i64 = 86400;
const FOLD_OVER: usize = 3;
const LISTS: [View; 3] = [View::Workers, View::Issues, View::Today];
const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

enum Msg {
    Preview(i64, String),
    Flash(String),
}

enum Mode {
    Normal,
    Tell(String),
    Close,
    Edit(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum View {
    Workers,
    Issues,
    Today,
    Settings,
}

#[derive(Clone, PartialEq)]
enum At {
    Row(String),
    Group(usize),
}

#[derive(Clone)]
struct TodayRow {
    group: usize,
    worker: Option<Worker>,
    issue: Option<IssueRow>,
}

impl TodayRow {
    fn id(&self) -> String {
        match (&self.issue, &self.worker) {
            (Some(i), _) => issue_id(i),
            (None, Some(w)) => format!("worker:{}", w.id),
            (None, None) => String::new(),
        }
    }
}

struct Board {
    store: Store,
    view: View,
    everyone: Vec<Worker>,
    workers: Vec<Worker>,
    issues: Vec<IssueRow>,
    today: Vec<TodayRow>,
    day: String,
    at: HashMap<View, At>,
    open: HashSet<(View, usize)>,
    settings: Vec<Option<String>>,
    setting_at: usize,
    show_closed: bool,
    version: i64,
    preview: (i64, String),
    mode: Mode,
    flash: String,
    target: Arc<Mutex<Option<Worker>>>,
    tx: Sender<Msg>,
}

fn worker_group(w: &Worker) -> usize {
    match w.state().as_str() {
        "working" => 1,
        "done" => 2,
        "closed" => 3,
        _ => 0,
    }
}

fn issue_group(i: &IssueRow) -> usize {
    match i.issue.category.as_str() {
        "doing" => 0,
        "done" => 2,
        _ => 1,
    }
}

fn finished(view: View) -> &'static [usize] {
    match view {
        View::Workers => &[2, 3],
        View::Issues => &[2],
        View::Today => &[DONE_LATELY],
        View::Settings => &[],
    }
}

fn merge_url(w: &Worker) -> Option<&str> {
    let ready = w.pr_number > 0 && w.pr_state == "open" && !w.pr_draft && w.pr_checks == "passing";
    ready.then_some(w.pr_url.as_str()).filter(|u| !u.is_empty())
}

fn today_rows(everyone: &[Worker], issues: &[IssueRow], since: i64) -> Vec<TodayRow> {
    let mut rows = Vec::new();
    for w in everyone.iter().filter(|w| w.status != "closed") {
        let group = match worker_group(w) {
            _ if merge_url(w).is_some() => READY,
            0 => NEEDS_YOU,
            _ => IN_PROGRESS,
        };
        let issue = issues
            .iter()
            .find(|i| !w.task.is_empty() && i.tracker_id == w.tracker_id && i.issue.key == w.task)
            .cloned();
        rows.push(TodayRow {
            group,
            worker: Some(w.clone()),
            issue,
        });
    }
    let mut queued: HashMap<&str, usize> = HashMap::new();
    for i in issues {
        if worker_for(everyone, i).is_some_and(|w| w.status != "closed") {
            continue;
        }
        let group = match i.issue.category.as_str() {
            "doing" => IN_PROGRESS,
            "done" if i.done_at >= since => DONE_LATELY,
            "done" => continue,
            _ => {
                let n = queued.entry(&i.root).or_default();
                *n += 1;
                if *n > UP_NEXT_PER_PROJECT {
                    continue;
                }
                UP_NEXT
            }
        };
        rows.push(TodayRow {
            group,
            worker: None,
            issue: Some(i.clone()),
        });
    }
    rows.sort_by_key(|r| {
        let when = match (&r.worker, &r.issue) {
            (Some(w), _) => w.updated_at,
            (None, Some(i)) if r.group == DONE_LATELY => i.done_at,
            _ => 0,
        };
        (r.group, -when)
    });
    rows
}

fn color(state: &str) -> Color {
    match state {
        "working" => Color::Cyan,
        "done" => Color::Green,
        "dead" => Color::Red,
        "closed" | "" => Color::DarkGray,
        _ => Color::Yellow,
    }
}

fn pr_color(pr: &str) -> Color {
    match pr.rsplit(' ').next().unwrap_or_default() {
        "passing" => Color::Green,
        "failing" => Color::Red,
        "pending" => Color::Yellow,
        "merged" => Color::Magenta,
        "open" => Color::Reset,
        _ => Color::DarkGray,
    }
}

fn clip(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut out: String = s.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn rule(width: usize) -> Line<'static> {
    Line::styled(format!("  {}", "─".repeat(width.saturating_sub(2))), DIM)
}

fn issue_id(i: &IssueRow) -> String {
    format!("{}:{}", i.tracker_id, i.issue.key)
}

// Keeps the cursor where it was when the row under it goes away.
fn keep<T, K: PartialEq>(old: &[T], new: &[T], at: &Option<K>, id: impl Fn(&T) -> K) -> Option<K> {
    if let Some(at) = at
        && new.iter().any(|x| id(x) == *at)
    {
        return Some(id(new.iter().find(|x| id(x) == *at)?));
    }
    let was = at
        .as_ref()
        .and_then(|at| old.iter().position(|x| id(x) == *at))
        .unwrap_or(0);
    new.get(was.min(new.len().saturating_sub(1))).map(id)
}

impl Board {
    fn reload(&mut self) -> Result<()> {
        let t = now();
        let before = LISTS.map(|v| self.nav(v));
        self.everyone = self.store.workers(None)?;
        let mut workers: Vec<Worker> = self
            .everyone
            .iter()
            .filter(|w| {
                w.status != "closed" || (self.show_closed && t - w.updated_at < CLOSED_FOR)
            })
            .cloned()
            .collect();
        workers.sort_by_key(|w| (worker_group(w), -w.updated_at));
        self.workers = workers;

        let mut issues = self.store.issues(None)?;
        issues.sort_by_key(issue_group);
        self.issues = issues;

        let (midnight, day) = local_day(t);
        let (yesterday, _) = local_day(midnight - 1);
        self.today = today_rows(&self.everyone, &self.issues, yesterday);
        self.day = day;
        for (view, old) in LISTS.into_iter().zip(before) {
            let at = self.home(view, self.at.get(&view).cloned());
            match keep(&old, &self.nav(view), &at, At::clone) {
                Some(at) => self.at.insert(view, at),
                None => self.at.remove(&view),
            };
        }
        self.load_settings()?;
        self.retarget();
        Ok(())
    }

    fn rows(&self, view: View) -> Vec<(usize, String)> {
        match view {
            View::Workers => self.workers.iter().map(|w| (worker_group(w), w.id.to_string())).collect(),
            View::Issues => self.issues.iter().map(|i| (issue_group(i), issue_id(i))).collect(),
            View::Today => self.today.iter().map(|r| (r.group, r.id())).collect(),
            View::Settings => Vec::new(),
        }
    }

    // None for a group that never folds, else whether it is open.
    fn fold(&self, view: View, group: usize, size: usize) -> Option<bool> {
        (size > FOLD_OVER && finished(view).contains(&group))
            .then(|| self.open.contains(&(view, group)))
    }

    fn nav(&self, view: View) -> Vec<At> {
        let rows = self.rows(view);
        let mut out = Vec::new();
        let mut fold = None;
        for (n, (g, id)) in rows.iter().enumerate() {
            if n == 0 || rows[n - 1].0 != *g {
                fold = self.fold(view, *g, rows.iter().filter(|r| r.0 == *g).count());
                if fold.is_some() {
                    out.push(At::Group(*g));
                }
            }
            if fold != Some(false) {
                out.push(At::Row(id.clone()));
            }
        }
        out
    }

    fn home(&self, view: View, at: Option<At>) -> Option<At> {
        let Some(At::Row(id)) = &at else {
            return at;
        };
        let rows = self.rows(view);
        let Some(&(g, _)) = rows.iter().find(|r| r.1 == *id) else {
            return at;
        };
        let size = rows.iter().filter(|r| r.0 == g).count();
        match self.fold(view, g, size) {
            Some(false) => Some(At::Group(g)),
            _ => at,
        }
    }

    fn row_at(&self) -> Option<&str> {
        match self.at.get(&self.view)? {
            At::Row(id) => Some(id),
            At::Group(_) => None,
        }
    }

    fn group_at(&self) -> Option<usize> {
        match self.at.get(&self.view)? {
            At::Group(g) => Some(*g),
            At::Row(_) => None,
        }
    }

    fn load_settings(&mut self) -> Result<()> {
        self.settings = settings::ALL
            .iter()
            .map(|s| self.store.setting(s.key))
            .collect::<Result<_>>()?;
        Ok(())
    }

    fn value(&self, key: &str) -> &str {
        let Some(i) = settings::ALL.iter().position(|s| s.key == key) else {
            return "";
        };
        match self.settings.get(i) {
            Some(Some(v)) => v,
            _ => settings::ALL[i].default,
        }
    }

    fn change(&mut self, delta: isize, edit: bool) {
        let i = self.setting_at;
        let s = &settings::ALL[i];
        match s.next(self.settings[i].as_deref(), delta) {
            Some(v) => self.save(s, Some(v)),
            None if edit => self.mode = Mode::Edit(self.settings[i].clone().unwrap_or_default()),
            None => {}
        }
    }

    fn save(&mut self, s: &Setting, value: Option<&str>) {
        let saved = settings::set(&self.store, s.key, value).and_then(|_| self.load_settings());
        self.flash = match saved {
            Ok(()) if value.is_none() => format!("{} = {} (default)", s.key, s.shown(None)),
            Ok(()) => format!("{} = {}", s.key, s.shown(value)),
            Err(e) => e.to_string(),
        };
    }

    fn issue(&self) -> Option<&IssueRow> {
        match self.view {
            View::Workers | View::Settings => None,
            View::Issues => {
                let at = self.row_at()?;
                self.issues.iter().find(|i| issue_id(i) == at)
            }
            View::Today => self.today_row()?.issue.as_ref(),
        }
    }

    fn today_row(&self) -> Option<&TodayRow> {
        let at = self.row_at()?;
        self.today.iter().find(|r| r.id() == at)
    }

    fn subject(&self) -> Option<&Worker> {
        match self.view {
            View::Workers => {
                let id: i64 = self.row_at()?.parse().ok()?;
                self.workers.iter().find(|w| w.id == id)
            }
            View::Issues => worker_for(&self.everyone, self.issue()?),
            View::Today => self.today_row()?.worker.as_ref(),
            View::Settings => None,
        }
    }

    // A live screen is worth watching only while the worker runs; once it has
    // reported, the report says more than the screen does.
    fn retarget(&mut self) {
        let subject = self.subject().cloned();
        let live = subject
            .as_ref()
            .filter(|w| matches!(w.status.as_str(), "working" | "dead"))
            .cloned();
        if let Some(w) = subject.as_ref().filter(|_| live.is_none()) {
            let text = fs::read_to_string(report_path(w)).unwrap_or_default();
            self.preview = (w.id, text);
        }
        *self.target.lock().unwrap() = live;
    }

    fn step(&mut self, delta: isize) {
        if self.view == View::Settings {
            let last = settings::ALL.len() as isize - 1;
            self.setting_at = (self.setting_at as isize).saturating_add(delta).clamp(0, last) as usize;
        }
        let nav = self.nav(self.view);
        let at = self.at.get(&self.view);
        if let Some(here) = nav.iter().position(|x| Some(x) == at) {
            let last = nav.len() as isize - 1;
            let next = nav[(here as isize + delta).clamp(0, last) as usize].clone();
            self.at.insert(self.view, next);
        }
        self.retarget();
    }

    fn toggle(&mut self, group: usize) {
        if !self.open.remove(&(self.view, group)) {
            self.open.insert((self.view, group));
        }
    }

    fn run(&mut self, label: String, program: Option<String>, args: Vec<String>) {
        self.flash = format!("{label}…");
        let tx = self.tx.clone();
        let done = label;
        thread::spawn(move || {
            let program = match program {
                Some(p) => Ok(p.into()),
                None => env::current_exe(),
            };
            let text = match program.and_then(|p| Command::new(p).args(args).output()) {
                Ok(out) => {
                    let all = [out.stdout, out.stderr].concat();
                    String::from_utf8_lossy(&all)
                        .lines()
                        .rfind(|l| !l.trim().is_empty())
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                }
                Err(e) => e.to_string(),
            };
            let _ = tx.send(Msg::Flash(if text.is_empty() { done } else { text }));
        });
    }

    fn act(&mut self, verb: &str, extra: Option<String>) {
        let Some(w) = self.subject() else {
            return;
        };
        let mut args = vec![
            "--project".to_string(),
            w.root.clone(),
            verb.to_string(),
            w.name.clone(),
        ];
        args.extend(extra);
        self.run(format!("{verb} {}", w.name), None, args);
    }

    fn enter(&mut self) {
        if let Some(g) = self.group_at() {
            self.toggle(g);
            return;
        }
        let key = self.issue().map(|i| i.issue.key.clone());
        match (self.view, key) {
            (View::Issues, Some(key)) => {
                self.run(format!("start {key}"), None, vec!["start".into(), key]);
            }
            (View::Today, Some(key)) if self.subject().is_none() => {
                if self.today_row().is_some_and(|r| r.group == DONE_LATELY) {
                    self.flash = format!("{key} is done");
                    return;
                }
                self.run(format!("start {key}"), None, vec!["start".into(), key]);
            }
            _ => self.act("focus", None),
        }
    }

    fn open(&mut self) {
        let pr = self
            .subject()
            .filter(|w| !w.pr_url.is_empty())
            .map(|w| (format!("pull request #{}", w.pr_number), w.pr_url.clone()));
        let ticket = self
            .issue()
            .map(|i| (format!("ticket {}", i.issue.key), i.issue.url.clone()));
        let pick = match self.value("open.target") {
            "ticket" => ticket.or(pr),
            _ => pr.or(ticket),
        };
        let Some((what, url)) = pick else {
            return;
        };
        let opener = env::var("TRANTOR_OPENER").unwrap_or_else(|_| {
            if which("open").is_some() { "open" } else { "xdg-open" }.into()
        });
        self.run(format!("opened {what}"), Some(opener), vec![url]);
    }

    fn key(&mut self, k: KeyEvent) -> Result<bool> {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(true);
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => match k.code {
                KeyCode::Char('q') => return Ok(true),
                KeyCode::Char('1') => self.view = View::Workers,
                KeyCode::Char('2') => self.view = View::Issues,
                KeyCode::Char('3') => self.view = View::Today,
                KeyCode::Char('4') => self.view = View::Settings,
                KeyCode::Tab => {
                    self.view = match self.view {
                        View::Workers => View::Issues,
                        View::Issues => View::Today,
                        View::Today => View::Settings,
                        View::Settings => View::Workers,
                    }
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') if self.view == View::Settings => {
                    self.change(1, k.code == KeyCode::Enter)
                }
                KeyCode::Left | KeyCode::Char('h') if self.view == View::Settings => {
                    self.change(-1, false)
                }
                KeyCode::Char('j') | KeyCode::Down => self.step(1),
                KeyCode::Char('k') | KeyCode::Up => self.step(-1),
                KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN / 2),
                KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX / 2),
                KeyCode::Enter => self.enter(),
                KeyCode::Char('o') if self.view != View::Workers => self.open(),
                KeyCode::Char('s') if self.view == View::Issues => {
                    self.run("sync".into(), None, vec!["sync".into()])
                }
                KeyCode::Char('t') if self.subject().is_some() => {
                    self.mode = Mode::Tell(String::new())
                }
                KeyCode::Char('x') if self.subject().is_some() => self.mode = Mode::Close,
                KeyCode::Char('a') => {
                    self.show_closed = !self.show_closed;
                    self.reload()?;
                }
                KeyCode::Char('r') => self.reload()?,
                _ => {}
            },
            Mode::Tell(mut text) => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter if !text.trim().is_empty() => self.act("tell", Some(text)),
                KeyCode::Backspace => {
                    text.pop();
                    self.mode = Mode::Tell(text);
                }
                KeyCode::Char(c) => {
                    text.push(c);
                    self.mode = Mode::Tell(text);
                }
                _ => self.mode = Mode::Tell(text),
            },
            Mode::Close => {
                if k.code == KeyCode::Char('y') {
                    self.act("close", None);
                }
            }
            Mode::Edit(mut text) => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let value = text.trim();
                    self.save(&settings::ALL[self.setting_at], (!value.is_empty()).then_some(value));
                }
                KeyCode::Backspace => {
                    text.pop();
                    self.mode = Mode::Edit(text);
                }
                KeyCode::Char(c) => {
                    text.push(c);
                    self.mode = Mode::Edit(text);
                }
                _ => self.mode = Mode::Edit(text),
            },
        }
        self.retarget();
        Ok(false)
    }

    fn worker_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut at = 0;
        if self.workers.is_empty() {
            lines.push(Line::styled(
                "  no workers yet; start one with: trantor spawn ID --spec FILE",
                DIM,
            ));
            return (Vec::new(), lines, at);
        }
        let many = self
            .workers
            .iter()
            .any(|w| w.project_id != self.workers[0].project_id);
        let widest = |get: fn(&Worker) -> usize| self.workers.iter().map(get).max().unwrap_or(0);
        let name_w = widest(|w| w.name.chars().count()).max(4);
        let project_w = widest(|w| w.project.chars().count()).max(7);
        let state_w = widest(|w| w.state().chars().count()).max(5);
        let model_w = widest(|w| w.model.chars().count()).max(5);
        let pr_w = widest(|w| w.pr().chars().count());
        let pr_w = if pr_w > 0 { pr_w.max(2) } else { 0 };
        let mut header = String::from("  ");
        if many {
            header += &format!("{:<project_w$}  ", "PROJECT");
        }
        header += &format!(
            "{:<name_w$}  {:<state_w$}  {:>4}  {:<5}  {:<model_w$}  ",
            "NAME", "STATE", "AGE", "ROUND", "MODEL"
        );
        if pr_w > 0 {
            header += &format!("{:<pr_w$}  ", "PR");
        }
        header += "NOTE";
        let here: Option<i64> = self.row_at().and_then(|id| id.parse().ok());
        let t = now();
        let mut show = true;
        for (i, w) in self.workers.iter().enumerate() {
            let g = worker_group(w);
            if i == 0 || worker_group(&self.workers[i - 1]) != g {
                let n = self.workers.iter().filter(|o| worker_group(o) == g).count();
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                show = self.heading(&mut lines, &mut at, g, WORKER_GROUPS[g], n);
            }
            if !show {
                continue;
            }
            let on = here == Some(w.id);
            if on {
                at = lines.len();
            }
            let state = w.state();
            let mut spans = vec![Span::raw(if on { "› " } else { "  " })];
            if many {
                spans.push(Span::styled(format!("{:<project_w$}  ", w.project), DIM));
            }
            spans.push(Span::styled(
                format!("{:<name_w$}  ", w.name),
                if on { BOLD } else { Style::new() },
            ));
            spans.push(Span::styled(
                format!("{state:<state_w$}  "),
                Style::new().fg(color(&state)),
            ));
            spans.push(Span::styled(
                format!(
                    "{:>4}  {:<5}  {:<model_w$}  ",
                    age(t - w.updated_at),
                    format!("r{}", w.round),
                    w.model
                ),
                DIM,
            ));
            if pr_w > 0 {
                let pr = w.pr();
                spans.push(Span::styled(
                    format!("{pr:<pr_w$}  "),
                    Style::new().fg(pr_color(&pr)),
                ));
            }
            let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            spans.push(Span::raw(clip(&w.note, width.saturating_sub(used + 1))));
            lines.push(Line::from(spans));
        }
        (vec![Line::styled(header, DIM), rule(width)], lines, at)
    }

    fn issue_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut at = 0;
        if self.issues.is_empty() {
            lines.push(Line::styled(
                "  no issues yet; connect a tracker with: trantor tracker add, then trantor link KEY",
                DIM,
            ));
            return (Vec::new(), lines, at);
        }
        let widest = |get: fn(&IssueRow) -> usize| self.issues.iter().map(get).max().unwrap_or(0);
        let key_w = widest(|i| i.issue.key.chars().count()).max(3);
        let status_w = widest(|i| i.issue.status.chars().count()).max(6);
        let project_w = widest(|i| i.project.chars().count()).max(7);
        let many = self.issues.iter().any(|i| i.project != self.issues[0].project);
        let middle = |status: &str, project: &str| {
            if many {
                format!("  {status:<status_w$}  {project:<project_w$}  ")
            } else {
                format!("  {status:<status_w$}  ")
            }
        };
        // The ticket's own status already says where it stands; a worker
        // that has closed adds nothing, so only an open one is shown.
        let open = |i: &IssueRow| worker_for(&self.everyone, i).filter(|w| w.status != "closed");
        let pr_w = self
            .issues
            .iter()
            .filter_map(|i| open(i).map(|w| w.pr().chars().count()))
            .max()
            .unwrap_or(0);
        let pr_col = if pr_w > 0 { pr_w.max(2) + 2 } else { 0 };
        let worker_w = self
            .issues
            .iter()
            .filter_map(|i| open(i).map(|w| w.state().chars().count()))
            .max()
            .unwrap_or(0)
            .max(6);
        let room = width.saturating_sub(key_w + worker_w + pr_col + 5 + middle("", "").chars().count());
        let header = Line::styled(
            format!(
                "  {:<key_w$}  {:<room$}{}{:<worker_w$}{}",
                "KEY",
                "TITLE",
                middle("STATUS", "PROJECT"),
                "WORKER",
                if pr_w > 0 { "  PR" } else { "" }
            ),
            DIM,
        );
        let here = self.row_at();
        let mut show = true;
        for (n, i) in self.issues.iter().enumerate() {
            let g = issue_group(i);
            if n == 0 || issue_group(&self.issues[n - 1]) != g {
                let count = self.issues.iter().filter(|o| issue_group(o) == g).count();
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                show = self.heading(&mut lines, &mut at, g, ISSUE_GROUPS[g], count);
            }
            if !show {
                continue;
            }
            let on = here == Some(issue_id(i).as_str());
            if on {
                at = lines.len();
            }
            let worker = open(i).map(|w| w.state()).unwrap_or_default();
            let pr = open(i).map(|w| w.pr()).unwrap_or_default();
            let mut spans = vec![
                Span::raw(if on { "› " } else { "  " }),
                Span::styled(format!("{:<key_w$}  ", i.issue.key), DIM),
                Span::styled(
                    format!("{:<room$}", clip(&i.issue.title, room)),
                    if on { BOLD } else { Style::new() },
                ),
                Span::styled(middle(&i.issue.status, &i.project), DIM),
                Span::styled(format!("{worker:<worker_w$}"), Style::new().fg(color(&worker))),
            ];
            if pr_w > 0 {
                spans.push(Span::styled(format!("  {pr}"), Style::new().fg(pr_color(&pr))));
            }
            lines.push(Line::from(spans));
        }
        (vec![header, rule(width)], lines, at)
    }

    fn today_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        let count = |g: usize| self.today.iter().filter(|r| r.group == g).count();
        let mut header = Line::from(vec![
            Span::styled(format!("  {}   ", self.day), BOLD),
            Span::styled(
                format!(
                    "{} ready · {} need you · {} in progress · {} up next · {} done",
                    count(READY),
                    count(NEEDS_YOU),
                    count(IN_PROGRESS),
                    count(UP_NEXT),
                    count(DONE_LATELY)
                ),
                DIM,
            ),
        ]);
        let fill = "─".repeat(width.saturating_sub(header.width() + 1));
        header.spans.push(Span::styled(format!(" {fill}"), DIM));
        let label = |r: &TodayRow| match (&r.issue, &r.worker) {
            (Some(i), _) => i.issue.key.clone(),
            (None, Some(w)) => w.name.clone(),
            (None, None) => String::new(),
        };
        let project = |r: &TodayRow| match (&r.issue, &r.worker) {
            (Some(i), _) => i.project.clone(),
            (None, Some(w)) => w.project.clone(),
            (None, None) => String::new(),
        };
        let label_w = self.today.iter().map(|r| label(r).chars().count()).max().unwrap_or(0);
        let project_w = self.today.iter().map(|r| project(r).chars().count()).max().unwrap_or(0);
        let many = self.today.iter().any(|r| project(r) != project(&self.today[0]));
        let project_w = if many { project_w + 2 } else { 0 };
        let pr = |r: &TodayRow| r.worker.as_ref().map(Worker::pr).unwrap_or_default();
        let pr_w = self.today.iter().map(|r| pr(r).chars().count()).max().unwrap_or(0);
        let pr_col = if pr_w > 0 { pr_w + 2 } else { 0 };
        let state = |r: &TodayRow| match &r.worker {
            Some(w) => w.state(),
            None => r.issue.as_ref().map(|i| i.issue.status.clone()).unwrap_or_default(),
        };
        let state_w = self.today.iter().map(|r| state(r).chars().count().min(12)).max().unwrap_or(0);
        let room = width.saturating_sub(label_w + project_w + pr_col + state_w + 13);
        let t = now();
        let here = self.row_at();
        let mut lines = Vec::new();
        let mut at = 0;
        for (g, name) in TODAY_GROUPS.iter().enumerate() {
            if !self.heading(&mut lines, &mut at, g, name, count(g)) {
                continue;
            }
            for r in self.today.iter().filter(|r| r.group == g) {
                let on = here == Some(r.id().as_str());
                if on {
                    at = lines.len();
                }
                let title = match (&r.issue, &r.worker) {
                    (Some(i), _) => i.issue.title.as_str(),
                    (None, Some(w)) => w.note.as_str(),
                    (None, None) => "",
                };
                let state = state(r);
                let style = match &r.worker {
                    Some(_) => Style::new().fg(color(&state)),
                    None => DIM,
                };
                let since = match (&r.worker, &r.issue) {
                    (Some(w), _) => age(t - w.updated_at),
                    (None, Some(i)) if g == DONE_LATELY => age(t - i.done_at),
                    _ => String::new(),
                };
                let mut spans = vec![
                    Span::raw(if on { "› " } else { "  " }),
                    Span::styled(format!("{:<label_w$}  ", label(r)), DIM),
                    Span::styled(
                        format!("{:<room$}", clip(title, room)),
                        if on { BOLD } else { Style::new() },
                    ),
                    Span::styled(format!("  {:<state_w$}  ", clip(&state, 12)), style),
                    Span::styled(format!("{since:>4}"), DIM),
                ];
                if pr_w > 0 {
                    let pr = pr(r);
                    spans.push(Span::styled(
                        format!("  {pr:<pr_w$}"),
                        Style::new().fg(pr_color(&pr)),
                    ));
                }
                if many {
                    spans.push(Span::styled(format!("  {}", project(r)), DIM));
                }
                lines.push(Line::from(spans));
            }
        }
        (vec![header], lines, at)
    }

    fn heading(&self, lines: &mut Vec<Line<'static>>, at: &mut usize, group: usize, name: &str, count: usize) -> bool {
        let fold = self.fold(self.view, group, count);
        let on = self.group_at() == Some(group);
        if on {
            *at = lines.len();
        }
        let mark = match fold {
            Some(true) => "▾ ",
            Some(false) => "▸ ",
            None => "",
        };
        lines.push(Line::from(vec![
            Span::raw(if on { "› " } else { "  " }),
            Span::styled(mark, DIM),
            Span::styled(name.to_string(), BOLD),
            Span::styled(format!(" {count}"), DIM),
        ]));
        fold != Some(false)
    }

    fn hints(&self, text: &'static str) -> Vec<Span<'static>> {
        let fold = self.group_at().map(|g| self.open.contains(&(self.view, g)));
        let mut spans = vec![Span::raw(" ")];
        for (n, hint) in text.trim().split(" · ").enumerate() {
            let (key, what) = hint.split_once(' ').unwrap_or((hint, ""));
            let what = match (key, fold) {
                ("enter", Some(true)) => "fold",
                ("enter", Some(false)) => "open",
                _ => what,
            };
            if n > 0 {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::raw(key));
            spans.push(Span::styled(format!(" {what}"), DIM));
        }
        spans
    }

    fn settings_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        let label_w = settings::ALL.iter().map(|s| s.label.len()).max().unwrap_or(0);
        let shown: Vec<String> = settings::ALL
            .iter()
            .zip(&self.settings)
            .map(|(s, v)| s.shown(v.as_deref()))
            .collect();
        let value_w = shown.iter().map(|v| v.chars().count()).max().unwrap_or(0).max(5);
        let header = Line::styled(
            format!("  {:<label_w$}  {:<value_w$}  {:<9}  CHOICES", "SETTING", "VALUE", ""),
            DIM,
        );
        let choices: Vec<String> = settings::ALL
            .iter()
            .map(|s| match s.choices {
                [] => "enter to edit".to_string(),
                [first, .., last] if s.choices.len() > 4 => format!("{first}–{last}"),
                choices => choices.join(" · "),
            })
            .collect();
        let choices_w = choices.iter().map(|c| c.chars().count()).max().unwrap_or(0);
        let mut lines = Vec::new();
        for (i, (s, value)) in settings::ALL.iter().zip(&shown).enumerate() {
            let on = i == self.setting_at;
            let choices = &choices[i];
            let unset = self.settings.get(i).is_none_or(Option::is_none);
            lines.push(Line::from(vec![
                Span::raw(if on { "› " } else { "  " }),
                Span::styled(format!("{:<label_w$}  ", s.label), if on { BOLD } else { Style::new() }),
                Span::raw(format!("{value:<value_w$}  ")),
                Span::styled(format!("{:<9}  ", if unset { "(default)" } else { "" }), DIM),
                Span::styled(format!("{choices:<choices_w$}  {}", s.key), DIM),
            ]));
        }
        (vec![header, rule(width)], lines, self.setting_at)
    }

    fn draw(&self, f: &mut Frame) {
        let [head, list, preview, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Percentage(45),
            Constraint::Length(1),
        ])
        .areas(f.area());

        let tab = |view: View, label: &'static str| {
            Span::styled(label, if self.view == view { BOLD } else { DIM })
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" trantor   ", BOLD),
                tab(View::Workers, "1 Workers"),
                Span::raw("   "),
                tab(View::Issues, "2 Issues"),
                Span::raw("   "),
                tab(View::Today, "3 Today"),
                Span::raw("   "),
                tab(View::Settings, "4 Settings"),
            ]))
            .block(Block::new().borders(Borders::BOTTOM).border_style(DIM)),
            head,
        );
        let count = |g: usize| self.workers.iter().filter(|w| worker_group(w) == g).count();
        let mut summary = vec![
            Span::styled("● ", Style::new().fg(Color::Cyan)),
            Span::raw(format!("{} working", count(1))),
        ];
        if count(0) > 0 {
            summary.push(Span::styled(
                format!(
                    " · {} need{} you",
                    count(0),
                    if count(0) == 1 { "s" } else { "" }
                ),
                Style::new().fg(Color::Yellow),
            ));
        }
        summary.push(Span::raw(" "));
        f.render_widget(
            Paragraph::new(Line::from(summary)).alignment(Alignment::Right),
            head,
        );

        let (header, lines, at) = match self.view {
            View::Workers => self.worker_lines(list.width as usize),
            View::Issues => self.issue_lines(list.width as usize),
            View::Today => self.today_lines(list.width as usize),
            View::Settings => self.settings_lines(list.width as usize),
        };
        let [top, list] = Layout::vertical([
            Constraint::Length(header.len() as u16),
            Constraint::Min(1),
        ])
        .areas(list);
        f.render_widget(Paragraph::new(header), top);
        let scroll = (at + 2).saturating_sub(list.height as usize);
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), list);

        self.draw_preview(f, preview);

        let name = self.subject().map(|w| w.name.as_str()).unwrap_or_default();
        let footer = match (&self.mode, self.view) {
            (Mode::Normal, view) => {
                let mut spans = vec![Span::raw(if self.flash.is_empty() { String::new() } else { format!(" {} ·", self.flash) })];
                spans.extend(self.hints(
                    match view {
                        View::Workers => " enter focus · t tell · x close · a closed · tab issues · q quit",
                        View::Issues => " enter start/focus · o open · s sync · t tell · x close · tab today · q quit",
                        View::Today => " enter focus/start · o open · t tell · x close · tab settings · q quit",
                        View::Settings => " ←/→ change · enter next/edit · tab workers · q quit",
                    },
                ));
                Line::from(spans)
            }
            (Mode::Tell(text), _) => Line::from(vec![
                Span::styled(format!(" tell {name} › "), BOLD),
                Span::raw(format!("{text}█")),
            ]),
            (Mode::Close, _) => Line::styled(
                format!(" close {name} and clean up? y to confirm"),
                Style::new().fg(Color::Yellow),
            ),
            (Mode::Edit(text), _) => Line::from(vec![
                Span::styled(format!(" {} › ", settings::ALL[self.setting_at].key), BOLD),
                Span::raw(format!("{text}█")),
                Span::styled("   enter saves · empty restores the default · esc cancels", DIM),
            ]),
        };
        f.render_widget(Paragraph::new(footer), foot);
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let subject = self.subject();
        let title = match (subject, self.issue()) {
            (Some(w), _) if w.branch.is_empty() => format!(" {} · {} ", w.name, w.cwd),
            (Some(w), _) => format!(" {} · {} ", w.name, w.branch),
            (None, Some(i)) if i.issue.category == "done" => format!(" {} · done ", i.issue.key),
            (None, Some(i)) => format!(" {} · no worker; enter starts one ", i.issue.key),
            _ => String::new(),
        };
        let block = Block::new()
            .borders(Borders::TOP)
            .border_style(DIM)
            .title(title);
        let room = block.inner(area).height as usize;
        let text = match subject {
            Some(w) if w.id == self.preview.0 => self.preview.1.trim_end(),
            _ => "",
        };
        let all: Vec<&str> = text.lines().collect();
        let tail: Vec<Line> = all[all.len().saturating_sub(room)..]
            .iter()
            .map(|l| Line::raw(*l))
            .collect();
        f.render_widget(Paragraph::new(tail).block(block), area);
    }
}

fn watch(target: Arc<Mutex<Option<Worker>>>, tx: Sender<Msg>) {
    loop {
        let w = target.lock().unwrap().clone();
        if let Some(w) = &w
            && let Ok(backend) = mux::get(&w.backend)
            && let Ok(screen) = backend.capture(&w.pane())
            && tx.send(Msg::Preview(w.id, screen)).is_err()
        {
            return;
        }
        let last = w.map(|w| w.id).unwrap_or(0);
        for _ in 0..8 {
            sleep(Duration::from_millis(100));
            let now_id = target.lock().unwrap().as_ref().map(|w| w.id).unwrap_or(0);
            if now_id != last {
                break;
            }
        }
    }
}

fn pump(board: &mut Board, term: &mut DefaultTerminal, rx: mpsc::Receiver<Msg>) -> Result<()> {
    let mut dirty = true;
    let mut ticked = Instant::now();
    loop {
        if dirty {
            term.draw(|f| board.draw(f))?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    if board.key(k)? {
                        return Ok(());
                    }
                    dirty = true;
                }
                Event::Resize(..) => dirty = true,
                _ => {}
            }
        }
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Msg::Preview(id, text) => {
                    if board.preview != (id, text.clone()) {
                        board.preview = (id, text);
                        dirty = true;
                    }
                }
                Msg::Flash(text) => {
                    board.flash = text;
                    dirty = true;
                }
            }
        }
        let version = board.store.data_version()?;
        if version != board.version {
            board.version = version;
            board.reload()?;
            dirty = true;
        }
        if ticked.elapsed() >= Duration::from_secs(1) {
            ticked = Instant::now();
            dirty = true;
            let _ = daemon::ensure();
        }
    }
}

pub fn run() -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let target = Arc::new(Mutex::new(None));
    let mut board = Board {
        store: Store::open()?,
        view: View::Workers,
        everyone: Vec::new(),
        workers: Vec::new(),
        issues: Vec::new(),
        today: Vec::new(),
        day: String::new(),
        at: HashMap::new(),
        open: HashSet::new(),
        settings: Vec::new(),
        setting_at: 0,
        show_closed: false,
        version: -1,
        preview: (0, String::new()),
        mode: Mode::Normal,
        flash: String::new(),
        target: target.clone(),
        tx: tx.clone(),
    };
    thread::spawn(move || watch(target, tx));
    let mut term = ratatui::init();
    let result = pump(&mut board, &mut term, rx);
    ratatui::restore();
    result
}
