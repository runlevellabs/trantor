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
use crate::store::{IssueRow, Store, Worker};
use crate::task::worker_for;
use crate::util::{age, now, which};
use crate::worker::report_path;

const WORKER_GROUPS: [&str; 4] = ["Needs you", "Working", "Done", "Closed"];
const ISSUE_GROUPS: [&str; 3] = ["In progress", "Up next", "Done"];
const CLOSED_FOR: i64 = 86400;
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
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Workers,
    Issues,
}

struct Board {
    store: Store,
    view: View,
    everyone: Vec<Worker>,
    workers: Vec<Worker>,
    issues: Vec<IssueRow>,
    worker_at: Option<i64>,
    issue_at: Option<String>,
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
        self.worker_at = keep(&self.workers, &workers, &self.worker_at, |w| w.id);
        self.workers = workers;

        let mut issues = self.store.issues(None)?;
        issues.sort_by_key(issue_group);
        self.issue_at = keep(&self.issues, &issues, &self.issue_at, issue_id);
        self.issues = issues;
        self.retarget();
        Ok(())
    }

    fn issue(&self) -> Option<&IssueRow> {
        let at = self.issue_at.as_ref()?;
        self.issues.iter().find(|i| issue_id(i) == *at)
    }

    fn subject(&self) -> Option<&Worker> {
        match self.view {
            View::Workers => self.workers.iter().find(|w| Some(w.id) == self.worker_at),
            View::Issues => worker_for(&self.everyone, self.issue()?),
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
        fn moved<T, K: PartialEq>(rows: &[T], at: &Option<K>, delta: isize, id: impl Fn(&T) -> K) -> Option<K> {
            let here = rows.iter().position(|x| Some(id(x)) == *at)?;
            let last = rows.len() as isize - 1;
            Some(id(&rows[(here as isize + delta).clamp(0, last) as usize]))
        }
        match self.view {
            View::Workers => {
                if let Some(next) = moved(&self.workers, &self.worker_at, delta, |w| w.id) {
                    self.worker_at = Some(next);
                }
            }
            View::Issues => {
                if let Some(next) = moved(&self.issues, &self.issue_at, delta, issue_id) {
                    self.issue_at = Some(next);
                }
            }
        }
        self.retarget();
    }

    fn run(&mut self, label: String, program: Option<String>, args: Vec<String>) {
        self.flash = format!("{label}…");
        let tx = self.tx.clone();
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
            let _ = tx.send(Msg::Flash(text));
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
        match (self.view, self.issue().map(|i| i.issue.key.clone())) {
            (View::Issues, Some(key)) => {
                self.run(format!("start {key}"), None, vec!["start".into(), key]);
            }
            _ => self.act("focus", None),
        }
    }

    fn open_ticket(&mut self) {
        let Some(url) = self.issue().map(|i| i.issue.url.clone()) else {
            return;
        };
        let opener = if which("open").is_some() { "open" } else { "xdg-open" };
        self.run("open ticket".into(), Some(opener.into()), vec![url]);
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
                KeyCode::Tab => {
                    self.view = match self.view {
                        View::Workers => View::Issues,
                        View::Issues => View::Workers,
                    }
                }
                KeyCode::Char('j') | KeyCode::Down => self.step(1),
                KeyCode::Char('k') | KeyCode::Up => self.step(-1),
                KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN / 2),
                KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX / 2),
                KeyCode::Enter => self.enter(),
                KeyCode::Char('o') if self.view == View::Issues => self.open_ticket(),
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
        }
        self.retarget();
        Ok(false)
    }

    fn worker_lines(&self, width: usize) -> (Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut at = 0;
        if self.workers.is_empty() {
            lines.push(Line::styled(
                "  no workers yet; start one with: cogitor spawn ID --spec FILE",
                DIM,
            ));
            return (lines, at);
        }
        let many = self
            .workers
            .iter()
            .any(|w| w.project_id != self.workers[0].project_id);
        let widest = |get: fn(&Worker) -> usize| self.workers.iter().map(get).max().unwrap_or(0);
        let name_w = widest(|w| w.name.chars().count());
        let project_w = widest(|w| w.project.chars().count());
        let model_w = widest(|w| w.model.chars().count());
        let pr_w = widest(|w| w.pr().chars().count());
        let t = now();
        for (i, w) in self.workers.iter().enumerate() {
            let g = worker_group(w);
            if i == 0 || worker_group(&self.workers[i - 1]) != g {
                let n = self.workers.iter().filter(|o| worker_group(o) == g).count();
                heading(&mut lines, WORKER_GROUPS[g], n);
            }
            let on = Some(w.id) == self.worker_at;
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
                format!("{state:<9} "),
                Style::new().fg(color(&state)),
            ));
            spans.push(Span::styled(
                format!(
                    "{:>4}  r{:<2} {:<model_w$}  ",
                    age(t - w.updated_at),
                    w.round,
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
        (lines, at)
    }

    fn issue_lines(&self, width: usize) -> (Option<Line<'static>>, Vec<Line<'static>>, usize) {
        let mut lines = Vec::new();
        let mut at = 0;
        if self.issues.is_empty() {
            lines.push(Line::styled(
                "  no issues yet; connect a tracker with: cogitor tracker add, then cogitor link KEY",
                DIM,
            ));
            return (None, lines, at);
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
        let pr_col = if pr_w > 0 { pr_w + 2 } else { 0 };
        let room = width.saturating_sub(key_w + 14 + pr_col + middle("", "").chars().count());
        let header = Line::styled(
            format!(
                "  {:<key_w$}  {:<room$}{}{:<9}{}",
                "KEY",
                "TITLE",
                middle("STATUS", "PROJECT"),
                "WORKER",
                if pr_w > 0 { "  PR" } else { "" }
            ),
            DIM,
        );
        for (n, i) in self.issues.iter().enumerate() {
            let g = issue_group(i);
            if n == 0 || issue_group(&self.issues[n - 1]) != g {
                let count = self.issues.iter().filter(|o| issue_group(o) == g).count();
                heading(&mut lines, ISSUE_GROUPS[g], count);
            }
            let on = Some(issue_id(i)) == self.issue_at;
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
                Span::styled(format!("{worker:<9}"), Style::new().fg(color(&worker))),
            ];
            if pr_w > 0 {
                spans.push(Span::styled(format!("  {pr}"), Style::new().fg(pr_color(&pr))));
            }
            lines.push(Line::from(spans));
        }
        (Some(header), lines, at)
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
                Span::styled(" cogitor   ", BOLD),
                tab(View::Workers, "1 Workers"),
                Span::raw("   "),
                tab(View::Issues, "2 Issues"),
            ])),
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
            View::Workers => {
                let (lines, at) = self.worker_lines(list.width as usize);
                (None, lines, at)
            }
            View::Issues => self.issue_lines(list.width as usize),
        };
        let list = match header {
            Some(header) => {
                let [top, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(list);
                f.render_widget(Paragraph::new(header), top);
                rest
            }
            None => list,
        };
        let scroll = (at + 2).saturating_sub(list.height as usize);
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), list);

        self.draw_preview(f, preview);

        let name = self.subject().map(|w| w.name.as_str()).unwrap_or_default();
        let footer = match (&self.mode, self.view) {
            (Mode::Normal, view) => Line::from(vec![
                Span::styled(
                    match view {
                        View::Workers => " enter focus · t tell · x close · a closed · tab issues · q quit",
                        View::Issues => " enter start/focus · o open · s sync · t tell · x close · tab workers · q quit",
                    },
                    DIM,
                ),
                Span::raw(format!("   {}", self.flash)),
            ]),
            (Mode::Tell(text), _) => Line::from(vec![
                Span::styled(format!(" tell {name} › "), BOLD),
                Span::raw(format!("{text}█")),
            ]),
            (Mode::Close, _) => Line::styled(
                format!(" close {name} and clean up? y to confirm"),
                Style::new().fg(Color::Yellow),
            ),
        };
        f.render_widget(Paragraph::new(footer), foot);
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let subject = self.subject();
        let title = match (subject, self.view, self.issue()) {
            (Some(w), _, _) if w.branch.is_empty() => format!(" {} · {} ", w.name, w.cwd),
            (Some(w), _, _) => format!(" {} · {} ", w.name, w.branch),
            (None, View::Issues, Some(i)) => format!(" {} · no worker; enter starts one ", i.issue.key),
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

fn heading(lines: &mut Vec<Line<'static>>, name: &'static str, count: usize) {
    if !lines.is_empty() {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(vec![
        Span::styled(format!("  {name}"), BOLD),
        Span::styled(format!(" {count}"), DIM),
    ]));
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
        worker_at: None,
        issue_at: None,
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
