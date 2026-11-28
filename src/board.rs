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

struct SettingRow {
    project: Option<(i64, String)>,
    setting: &'static Setting,
    value: Option<String>,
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
    settings: Vec<SettingRow>,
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
    if width == 0 {
        return String::new();
    }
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

fn label(w: &Worker) -> &str {
    if w.task.is_empty() { &w.name } else { &w.task }
}

fn mark(w: &Worker) -> Span<'static> {
    let glyph = match worker_group(w) {
        0 => "▲ ",
        1 => "● ",
        2 => "✓ ",
        _ => "○ ",
    };
    Span::styled(glyph, Style::new().fg(color(&w.state())))
}

fn no_mark() -> Span<'static> {
    Span::raw("  ")
}

fn reason(w: &Worker) -> Span<'static> {
    if worker_group(w) != 0 {
        return Span::raw("");
    }
    let state = w.state();
    let style = Style::new().fg(color(&state));
    Span::styled(state, style)
}

fn round(w: &Worker) -> String {
    if w.round >= 2 { format!("r{}", w.round) } else { String::new() }
}

fn detail(w: &Worker) -> Span<'static> {
    let note = w.note.lines().next().unwrap_or_default().trim().to_string();
    let pr = w.pr();
    if worker_group(w) == 0 && !note.is_empty() {
        return Span::raw(note);
    }
    if !pr.is_empty() {
        let style = Style::new().fg(pr_color(&pr));
        return Span::styled(pr, style);
    }
    Span::raw(note)
}

fn says_more(status: &str, category: &str) -> bool {
    let plain: String = status
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    let same: &[&str] = match category {
        "doing" => &["inprogress", "doing", "started", "active"],
        "done" => &["done", "closed", "resolved", "complete", "completed"],
        _ => &["todo", "open", "new", "unstarted", "upnext"],
    };
    !plain.is_empty() && !same.contains(&plain.as_str())
}

fn short_model(model: &str) -> String {
    let Some(rest) = model.strip_prefix("claude-") else {
        return model.to_string();
    };
    let parts: Vec<&str> = rest.split('-').collect();
    let number = |p: &&str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    let words = parts.iter().take_while(|p| !number(p)).count();
    let version: Vec<&str> = parts[words..]
        .iter()
        .take_while(|p| number(p) && p.len() <= 2)
        .copied()
        .collect();
    let tail = &parts[words + version.len()..];
    if words == 0 || version.is_empty() || !tail.iter().all(number) {
        return model.to_string();
    }
    format!("{} {}", parts[..words].join(" "), version.join("."))
}

fn today_label(r: &TodayRow) -> String {
    match (&r.issue, &r.worker) {
        (Some(i), _) => i.issue.key.clone(),
        (None, Some(w)) => label(w).to_string(),
        (None, None) => String::new(),
    }
}

fn today_project(r: &TodayRow) -> &str {
    match (&r.issue, &r.worker) {
        (Some(i), _) => &i.project,
        (None, Some(w)) => &w.project,
        (None, None) => "",
    }
}

const TAG_MAX: usize = 14;

struct Cells {
    on: bool,
    mark: Span<'static>,
    project: String,
    label: String,
    title: String,
    tag: Span<'static>,
    round: String,
    age: String,
    detail: Span<'static>,
}

enum Item {
    Gap,
    Head {
        on: bool,
        fold: Option<bool>,
        name: &'static str,
        count: usize,
    },
    Row(Cells),
}

fn lit(mut spans: Vec<Span<'static>>, on: bool, width: usize) -> Line<'static> {
    if !on {
        return Line::from(spans);
    }
    for s in &mut spans {
        if s.style.fg == Some(Color::DarkGray) {
            s.style.fg = None;
        }
    }
    let used: usize = spans.iter().map(Span::width).sum();
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    Line::from(spans).style(Style::new().bg(Color::DarkGray))
}

fn table(
    items: Vec<Item>,
    width: usize,
    names: Option<[&str; 3]>,
) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
    let [label_h, tag_h, detail_h] = names.unwrap_or(["", "", ""]);
    let rows: Vec<&Cells> = items
        .iter()
        .filter_map(|i| match i {
            Item::Row(c) => Some(c),
            _ => None,
        })
        .collect();
    let widest = |get: fn(&Cells) -> usize, head: &str| match rows.iter().map(|c| get(c)).max() {
        Some(w) if w > 0 => w.max(head.chars().count()),
        _ => 0,
    };
    let label_w = widest(|c| c.label.chars().count(), label_h);
    let project_w = widest(|c| c.project.chars().count(), "PROJECT");
    let tag_w = widest(|c| c.tag.content.chars().count(), tag_h).min(TAG_MAX);
    let round_w = widest(|c| c.round.chars().count(), "");
    let age_w = widest(|c| c.age.chars().count(), "AGE");
    let title_n = rows.iter().map(|c| c.title.chars().count()).max().unwrap_or(0).max(5);
    let detail_n = rows.iter().map(|c| c.detail.content.chars().count()).max().unwrap_or(0);
    let col = |w: usize| if w > 0 { w + 2 } else { 0 };
    let room = width.saturating_sub(
        5 + col(label_w) + col(project_w) + col(tag_w) + col(round_w) + col(age_w),
    );
    let title_w = match detail_n {
        0 => title_n.min(room),
        d => title_n.min(room.saturating_sub(2 + d.min(room / 3))),
    };
    let detail_w = room.saturating_sub(title_w + 2);
    let cell = |s: &str, w: usize| match w {
        0 => String::new(),
        w => format!("{:<w$}  ", clip(s, w)),
    };
    let right = |s: &str, w: usize| match w {
        0 => String::new(),
        w => format!("{s:>w$}  "),
    };
    let header = match names {
        None => Vec::new(),
        Some(_) => {
            let mut h = String::from("    ");
            h += &cell("PROJECT", project_w);
            h += &cell(label_h, label_w);
            h += &format!("{:<title_w$}  ", clip("TITLE", title_w));
            h += &cell(tag_h, tag_w);
            h += &cell("", round_w);
            h += &right("AGE", age_w);
            if detail_w > 0 && detail_n > 0 {
                h += detail_h;
            }
            vec![Line::styled(h.trim_end().to_string(), DIM), rule(width)]
        }
    };
    let mut lines = Vec::new();
    let mut at = 0;
    for item in items {
        match item {
            Item::Gap => lines.push(Line::raw("")),
            Item::Head { on, fold, name, count } => {
                if on {
                    at = lines.len();
                }
                let mark = match fold {
                    Some(true) => "▾ ",
                    Some(false) => "▸ ",
                    None => "",
                };
                let spans = vec![
                    Span::raw(if on { "› " } else { "  " }),
                    Span::styled(mark, DIM),
                    Span::styled(name, BOLD),
                    Span::styled(format!(" {count}"), DIM),
                ];
                lines.push(lit(spans, on, width));
            }
            Item::Row(c) => {
                if c.on {
                    at = lines.len();
                }
                let strong = if c.on { BOLD } else { Style::new() };
                let spans = vec![
                    Span::raw(if c.on { "› " } else { "  " }),
                    c.mark,
                    Span::styled(cell(&c.project, project_w), DIM),
                    Span::styled(cell(&c.label, label_w), DIM),
                    Span::styled(format!("{:<title_w$}  ", clip(&c.title, title_w)), strong),
                    Span::styled(cell(&c.tag.content, tag_w), c.tag.style),
                    Span::styled(cell(&c.round, round_w), DIM),
                    Span::styled(right(&c.age, age_w), DIM),
                    Span::styled(clip(&c.detail.content, detail_w), c.detail.style),
                ];
                lines.push(lit(spans, c.on, width));
            }
        }
    }
    (header, lines, at)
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
        let mut rows = Vec::new();
        for s in settings::ALL {
            rows.push(SettingRow {
                project: None,
                setting: s,
                value: self.store.setting(s.key)?,
            });
        }
        let mut projects: Vec<(i64, String)> = Vec::new();
        for l in self.store.links()? {
            if !projects.iter().any(|(id, _)| *id == l.project_id) {
                projects.push((l.project_id, l.project));
            }
        }
        projects.sort_by(|a, b| a.1.cmp(&b.1));
        for (id, name) in projects {
            for s in settings::PROJECT {
                rows.push(SettingRow {
                    project: Some((id, name.clone())),
                    setting: s,
                    value: self.store.project_setting(id, s.key)?,
                });
            }
        }
        self.setting_at = self.setting_at.min(rows.len().saturating_sub(1));
        self.settings = rows;
        Ok(())
    }

    fn value(&self, key: &str) -> &str {
        match self.settings.iter().find(|r| r.project.is_none() && r.setting.key == key) {
            Some(r) => r.value.as_deref().unwrap_or(r.setting.default),
            None => "",
        }
    }

    fn change(&mut self, delta: isize, edit: bool) {
        let Some(row) = self.settings.get(self.setting_at) else {
            return;
        };
        match row.setting.next(row.value.as_deref(), delta) {
            Some(v) => self.save(Some(v)),
            None if edit => self.mode = Mode::Edit(row.value.clone().unwrap_or_default()),
            None => {}
        }
    }

    fn save(&mut self, value: Option<&str>) {
        let Some(row) = self.settings.get(self.setting_at) else {
            return;
        };
        let (s, project) = (row.setting, row.project.clone());
        let saved = settings::set(&self.store, project.as_ref().map(|p| p.0), s.key, value)
            .and_then(|_| self.load_settings());
        let whose = project.map(|p| format!("{}: ", p.1)).unwrap_or_default();
        self.flash = match saved {
            Ok(()) if value.is_none() => format!("{whose}{} = {} (default)", s.key, s.shown(None)),
            Ok(()) => format!("{whose}{} = {}", s.key, s.shown(value)),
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
            let last = self.settings.len() as isize - 1;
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
                    self.save((!value.is_empty()).then_some(value));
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
        if self.workers.is_empty() {
            let empty = "  no workers yet; start one with: trantor spawn ID --spec FILE";
            return (Vec::new(), vec![Line::styled(empty, DIM)], 0);
        }
        let many = self
            .workers
            .iter()
            .any(|w| w.project_id != self.workers[0].project_id);
        let here: Option<i64> = self.row_at().and_then(|id| id.parse().ok());
        let t = now();
        let mut items = Vec::new();
        let mut show = true;
        for (i, w) in self.workers.iter().enumerate() {
            let g = worker_group(w);
            if i == 0 || worker_group(&self.workers[i - 1]) != g {
                let n = self.workers.iter().filter(|o| worker_group(o) == g).count();
                show = self.heading(&mut items, g, WORKER_GROUPS[g], n, true);
            }
            if !show {
                continue;
            }
            items.push(Item::Row(Cells {
                on: here == Some(w.id),
                mark: mark(w),
                project: if many { w.project.clone() } else { String::new() },
                label: label(w).to_string(),
                title: self.title(w).to_string(),
                tag: reason(w),
                round: round(w),
                age: age(t - w.updated_at),
                detail: detail(w),
            }));
        }
        table(items, width, Some(["TASK", "", "LATEST"]))
    }

    fn title<'a>(&'a self, w: &'a Worker) -> &'a str {
        if !w.title.is_empty() || w.task.is_empty() {
            return &w.title;
        }
        self.issues
            .iter()
            .find(|i| i.tracker_id == w.tracker_id && i.issue.key == w.task)
            .map(|i| i.issue.title.as_str())
            .unwrap_or_default()
    }

    fn today_title<'a>(&'a self, r: &'a TodayRow) -> &'a str {
        match (&r.issue, &r.worker) {
            (Some(i), _) => &i.issue.title,
            (None, Some(w)) => self.title(w),
            (None, None) => "",
        }
    }

    fn issue_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        if self.issues.is_empty() {
            let empty = "  no issues yet; connect a tracker with: trantor tracker add, then trantor link KEY";
            return (Vec::new(), vec![Line::styled(empty, DIM)], 0);
        }
        let many = self.issues.iter().any(|i| i.project != self.issues[0].project);
        let open = |i: &IssueRow| worker_for(&self.everyone, i).filter(|w| w.status != "closed");
        let here = self.row_at();
        let mut items = Vec::new();
        let mut show = true;
        for (n, i) in self.issues.iter().enumerate() {
            let g = issue_group(i);
            if n == 0 || issue_group(&self.issues[n - 1]) != g {
                let count = self.issues.iter().filter(|o| issue_group(o) == g).count();
                show = self.heading(&mut items, g, ISSUE_GROUPS[g], count, true);
            }
            if !show {
                continue;
            }
            let w = open(i);
            items.push(Item::Row(Cells {
                on: here == Some(issue_id(i).as_str()),
                mark: w.map(mark).unwrap_or_else(no_mark),
                project: if many { i.project.clone() } else { String::new() },
                label: i.issue.key.clone(),
                title: i.issue.title.clone(),
                tag: self.tag(w, Some(i)),
                round: w.map(round).unwrap_or_default(),
                age: String::new(),
                detail: w.map(detail).unwrap_or_default(),
            }));
        }
        table(items, width, Some(["KEY", "STATUS", "LATEST"]))
    }

    fn tag(&self, w: Option<&Worker>, i: Option<&IssueRow>) -> Span<'static> {
        match (w, i) {
            (Some(w), _) if worker_group(w) == 0 => reason(w),
            (_, Some(i)) if says_more(&i.issue.status, &i.issue.category) => {
                Span::styled(i.issue.status.clone(), DIM)
            }
            _ => Span::raw(""),
        }
    }

    fn today_lines(&self, width: usize) -> (Vec<Line<'static>>, Vec<Line<'static>>, usize) {
        let count = |g: usize| self.today.iter().filter(|r| r.group == g).count();
        let mut header = Line::from(Span::styled(format!("  {}", self.day), BOLD));
        let fill = "─".repeat(width.saturating_sub(header.width() + 2));
        header.spans.push(Span::styled(format!(" {fill}"), DIM));
        let many = self
            .today
            .iter()
            .any(|r| today_project(r) != today_project(&self.today[0]));
        let t = now();
        let here = self.row_at();
        let mut items = Vec::new();
        for (g, name) in TODAY_GROUPS.iter().enumerate() {
            if !self.heading(&mut items, g, name, count(g), false) {
                continue;
            }
            for r in self.today.iter().filter(|r| r.group == g) {
                let w = r.worker.as_ref();
                let since = match (w, &r.issue) {
                    (Some(w), _) => age(t - w.updated_at),
                    (None, Some(i)) if g == DONE_LATELY => age(t - i.done_at),
                    _ => String::new(),
                };
                items.push(Item::Row(Cells {
                    on: here == Some(r.id().as_str()),
                    mark: w.map(mark).unwrap_or_else(no_mark),
                    project: if many { today_project(r).to_string() } else { String::new() },
                    label: today_label(r),
                    title: self.today_title(r).to_string(),
                    tag: self.tag(w, r.issue.as_ref()),
                    round: w.map(round).unwrap_or_default(),
                    age: since,
                    detail: w.map(detail).unwrap_or_default(),
                }));
            }
        }
        let (_, lines, at) = table(items, width, None);
        (vec![header], lines, at)
    }

    fn heading(&self, items: &mut Vec<Item>, group: usize, name: &'static str, count: usize, gap: bool) -> bool {
        let fold = self.fold(self.view, group, count);
        if gap && !items.is_empty() {
            items.push(Item::Gap);
        }
        items.push(Item::Head {
            on: self.group_at() == Some(group),
            fold,
            name,
            count,
        });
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
        let label_w = self.settings.iter().map(|r| r.setting.label.len()).max().unwrap_or(0);
        let shown: Vec<String> = self
            .settings
            .iter()
            .map(|r| r.setting.shown(r.value.as_deref()).replace('\n', " "))
            .collect();
        let key_w = self.settings.iter().map(|r| r.setting.key.len()).max().unwrap_or(0);
        let choices: Vec<String> = self
            .settings
            .iter()
            .map(|r| match r.setting.choices {
                [] => "enter to edit".to_string(),
                [first, .., last] if r.setting.choices.len() > 4 => format!("{first}–{last}"),
                choices => choices.join(" · "),
            })
            .collect();
        let choices_w = choices.iter().map(|c| c.chars().count()).max().unwrap_or(0).max(7);
        let value_w = shown.iter().map(|v| v.chars().count()).max().unwrap_or(0).max(5);
        let value_w = value_w.min(width.saturating_sub(label_w + choices_w + 18).max(16));
        let room = width.saturating_sub(label_w + value_w + 9 + 9);
        let show_key = choices_w + 2 + key_w <= room;
        let choices_w = choices_w.min(room);
        let mut head = format!(
            "  {:<label_w$}  {:<value_w$}  {:<9}  {:<choices_w$}",
            "SETTING", "VALUE", "", "CHOICES"
        );
        if show_key {
            head += "  KEY";
        }
        let mut lines = Vec::new();
        let mut at = 0;
        for (i, (r, value)) in self.settings.iter().zip(&shown).enumerate() {
            let s = r.setting;
            let on = i == self.setting_at;
            let unset = r.value.is_none();
            if let Some((_, name)) = &r.project
                && (i == 0 || self.settings[i - 1].project.as_ref().map(|p| &p.1) != Some(name))
            {
                lines.push(Line::raw(""));
                lines.push(Line::styled(format!("  {}", clip(name, width.saturating_sub(2))), BOLD));
            }
            if on {
                at = lines.len();
            }
            let mut spans = vec![
                Span::raw(if on { "› " } else { "  " }),
                Span::styled(format!("{:<label_w$}  ", s.label), if on { BOLD } else { Style::new() }),
                Span::raw(format!("{:<value_w$}  ", clip(value, value_w))),
                Span::styled(format!("{:<9}  ", if unset { "(default)" } else { "" }), DIM),
                Span::styled(format!("{:<choices_w$}", clip(&choices[i], choices_w)), DIM),
            ];
            if show_key {
                spans.push(Span::styled(format!("  {}", s.key), DIM));
            }
            lines.push(lit(spans, on, width));
        }
        (vec![Line::styled(head, DIM), rule(width)], lines, at)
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
        let tabs = Line::from(vec![
            Span::styled(" trantor   ", BOLD),
            tab(View::Workers, "Workers"),
            Span::raw("  "),
            tab(View::Issues, "Issues"),
            Span::raw("  "),
            tab(View::Today, "Today"),
            Span::raw("  "),
            tab(View::Settings, "Settings"),
        ]);
        let room = (head.width as usize).saturating_sub(tabs.width() + 2);
        f.render_widget(
            Paragraph::new(tabs).block(Block::new().borders(Borders::BOTTOM).border_style(DIM)),
            head,
        );
        let count = |g: usize| self.workers.iter().filter(|w| worker_group(w) == g).count();
        let summary = |long: bool| {
            let mut spans = vec![
                Span::styled("● ", Style::new().fg(Color::Cyan)),
                Span::raw(if long { format!("{} working", count(1)) } else { count(1).to_string() }),
            ];
            if count(0) > 0 {
                spans.push(Span::styled("  ▲ ", Style::new().fg(Color::Yellow)));
                spans.push(Span::styled(
                    if long { format!("{} needs you", count(0)) } else { count(0).to_string() },
                    Style::new().fg(Color::Yellow),
                ));
            }
            spans.push(Span::raw(" "));
            Line::from(spans)
        };
        if let Some(line) = [summary(true), summary(false)].into_iter().find(|l| l.width() <= room) {
            f.render_widget(Paragraph::new(line).alignment(Alignment::Right), head);
        }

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
                        View::Workers => " enter focus · t tell · x close · a closed · 1-4 views · q quit",
                        View::Issues => " enter start/focus · o open · s sync · t tell · x close · 1-4 views · q quit",
                        View::Today => " enter focus/start · o open · t tell · x close · 1-4 views · q quit",
                        View::Settings => " ←/→ change · enter next/edit · 1-4 views · q quit",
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
            (Mode::Edit(text), _) => {
                let key = self.settings.get(self.setting_at).map(|r| r.setting.key).unwrap_or_default();
                let hint = "   enter saves · empty restores the default · esc cancels";
                let room = (foot.width as usize).saturating_sub(key.chars().count() + 5);
                let n = text.chars().count();
                let mut spans = vec![Span::styled(format!(" {key} › "), BOLD)];
                if n + hint.chars().count() < room {
                    spans.push(Span::raw(format!("{text}█")));
                    spans.push(Span::styled(hint, DIM));
                } else {
                    let tail: String = text.chars().skip((n + 1).saturating_sub(room)).collect();
                    spans.push(Span::raw(format!("{tail}█")));
                }
                Line::from(spans)
            }
        };
        f.render_widget(Paragraph::new(footer), foot);
    }

    fn group_preview(&self, g: usize) -> (String, Vec<Line<'static>>) {
        let (names, rows): (&[&str], Vec<(String, String, Span<'static>)>) = match self.view {
            View::Workers => (
                &WORKER_GROUPS,
                self.workers
                    .iter()
                    .filter(|w| worker_group(w) == g)
                    .map(|w| (label(w).to_string(), self.title(w).to_string(), detail(w)))
                    .collect(),
            ),
            View::Issues => (
                &ISSUE_GROUPS,
                self.issues
                    .iter()
                    .filter(|i| issue_group(i) == g)
                    .map(|i| (i.issue.key.clone(), i.issue.title.clone(), Span::raw("")))
                    .collect(),
            ),
            View::Today => (
                &TODAY_GROUPS,
                self.today
                    .iter()
                    .filter(|r| r.group == g)
                    .map(|r| {
                        let detail = r.worker.as_ref().map(detail).unwrap_or_default();
                        (today_label(r), self.today_title(r).to_string(), detail)
                    })
                    .collect(),
            ),
            View::Settings => return (String::new(), Vec::new()),
        };
        let title = match self.fold(self.view, g, rows.len()) {
            Some(true) => format!(" {} · enter folds ", names[g]),
            Some(false) => format!(" {} · enter opens ", names[g]),
            None => format!(" {} ", names[g]),
        };
        let label_w = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        let title_w = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0).min(48);
        let lines = rows
            .into_iter()
            .map(|(label, title, detail)| {
                Line::from(vec![
                    Span::styled(format!("  {label:<label_w$}  "), DIM),
                    Span::raw(format!("{:<title_w$}  ", clip(&title, title_w))),
                    Span::styled(detail.content, DIM),
                ])
            })
            .collect();
        (title, lines)
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let edge = |title: String| Block::new().borders(Borders::TOP).border_style(DIM).title(title);
        if let Some(g) = self.group_at() {
            let (title, lines) = self.group_preview(g);
            f.render_widget(Paragraph::new(lines).block(edge(title)), area);
            return;
        }
        let subject = self.subject();
        let title = match (subject, self.issue()) {
            (Some(w), _) => {
                let model = format!("{} {}", short_model(&w.model), w.effort);
                let mut parts = vec![label(w).to_string()];
                if !w.branch.is_empty() {
                    parts.push(w.branch.clone());
                }
                if !model.trim().is_empty() {
                    parts.push(model.trim().to_string());
                }
                parts.push(format!("round {}", w.round));
                if w.branch.is_empty() && w.cwd != w.root {
                    let home = env::var("HOME").unwrap_or_default();
                    match w.cwd.strip_prefix(&home).filter(|_| !home.is_empty()) {
                        Some(rest) => parts.push(format!("~{rest}")),
                        None => parts.push(w.cwd.clone()),
                    }
                }
                format!(" {} ", parts.join(" · "))
            }
            (None, Some(i)) if i.issue.category == "done" => format!(" {} · done ", i.issue.key),
            (None, Some(i)) => format!(" {} · no worker; enter starts one ", i.issue.key),
            _ => String::new(),
        };
        let block = edge(title);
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
