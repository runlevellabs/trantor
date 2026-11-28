use std::env;
use std::fs;
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::mux;
use crate::store::{Store, Worker};
use crate::util::{age, now};
use crate::worker::report_path;

const GROUPS: [&str; 4] = ["Needs you", "Working", "Done", "Closed"];
const CLOSED_FOR: i64 = 86400;

enum Msg {
    Preview(i64, String),
    Flash(String),
}

enum Mode {
    Normal,
    Tell(String),
    Close,
}

enum Row {
    Head(usize, usize),
    Item(usize),
}

struct Board {
    store: Store,
    workers: Vec<Worker>,
    rows: Vec<Row>,
    selected: Option<i64>,
    show_closed: bool,
    version: i64,
    preview: (i64, String),
    mode: Mode,
    flash: String,
    target: Arc<Mutex<Option<Worker>>>,
    tx: Sender<Msg>,
}

fn group(w: &Worker) -> usize {
    match w.state().as_str() {
        "working" => 1,
        "done" => 2,
        "closed" => 3,
        _ => 0,
    }
}

fn color(state: &str) -> Color {
    match state {
        "working" => Color::Cyan,
        "done" => Color::Green,
        "dead" => Color::Red,
        "closed" => Color::DarkGray,
        _ => Color::Yellow,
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

impl Board {
    fn reload(&mut self) -> Result<()> {
        let t = now();
        let mut workers: Vec<Worker> = self
            .store
            .workers(None)?
            .into_iter()
            .filter(|w| {
                w.status != "closed" || (self.show_closed && t - w.updated_at < CLOSED_FOR)
            })
            .collect();
        workers.sort_by_key(|w| (group(w), -w.updated_at));
        self.rows.clear();
        for (i, w) in workers.iter().enumerate() {
            let g = group(w);
            if i == 0 || group(&workers[i - 1]) != g {
                let count = workers.iter().filter(|o| group(o) == g).count();
                self.rows.push(Row::Head(g, count));
            }
            self.rows.push(Row::Item(i));
        }
        if !workers.iter().any(|w| Some(w.id) == self.selected) {
            let was = self
                .workers
                .iter()
                .position(|w| Some(w.id) == self.selected)
                .unwrap_or(0);
            self.selected = workers
                .get(was.min(workers.len().saturating_sub(1)))
                .map(|w| w.id);
        }
        self.workers = workers;
        self.retarget();
        Ok(())
    }

    fn current(&self) -> Option<&Worker> {
        self.workers.iter().find(|w| Some(w.id) == self.selected)
    }

    // A live screen is worth watching only while the worker runs; once it has
    // reported, the report says more than the screen does.
    fn retarget(&mut self) {
        let current = self.current().cloned();
        let live = current
            .as_ref()
            .filter(|w| matches!(w.status.as_str(), "working" | "dead"))
            .cloned();
        if let Some(w) = current.as_ref().filter(|_| live.is_none()) {
            let text = fs::read_to_string(report_path(w)).unwrap_or_default();
            self.preview = (w.id, text);
        }
        *self.target.lock().unwrap() = live;
    }

    fn step(&mut self, delta: isize) {
        let Some(at) = self
            .workers
            .iter()
            .position(|w| Some(w.id) == self.selected)
        else {
            return;
        };
        let last = self.workers.len() as isize - 1;
        let next = (at as isize + delta).clamp(0, last) as usize;
        self.selected = Some(self.workers[next].id);
        self.retarget();
    }

    fn act(&mut self, verb: &str, extra: Option<String>) {
        let Some(w) = self.current() else {
            return;
        };
        let mut args = vec![
            "--project".to_string(),
            w.root.clone(),
            verb.to_string(),
            w.name.clone(),
        ];
        args.extend(extra);
        self.flash = format!("{verb} {}…", w.name);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let text = match env::current_exe().and_then(|exe| Command::new(exe).args(args).output()) {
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

    fn key(&mut self, k: KeyEvent) -> Result<bool> {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            return Ok(true);
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => match k.code {
                KeyCode::Char('q') => return Ok(true),
                KeyCode::Char('j') | KeyCode::Down => self.step(1),
                KeyCode::Char('k') | KeyCode::Up => self.step(-1),
                KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN / 2),
                KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX / 2),
                KeyCode::Enter => self.act("focus", None),
                KeyCode::Char('t') if self.current().is_some() => {
                    self.mode = Mode::Tell(String::new())
                }
                KeyCode::Char('x') if self.current().is_some() => self.mode = Mode::Close,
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
        Ok(false)
    }

    fn draw(&self, f: &mut Frame) {
        let dim = Style::new().fg(Color::DarkGray);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let [head, list, preview, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Percentage(45),
            Constraint::Length(1),
        ])
        .areas(f.area());

        let count = |g: usize| self.workers.iter().filter(|w| group(w) == g).count();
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
            Paragraph::new(Line::from(vec![
                Span::styled(" cogitor", bold),
                Span::styled("  Workers", dim),
            ])),
            head,
        );
        f.render_widget(
            Paragraph::new(Line::from(summary)).alignment(Alignment::Right),
            head,
        );

        let many = self
            .workers
            .iter()
            .any(|w| w.project_id != self.workers[0].project_id);
        let width = |get: fn(&Worker) -> usize| self.workers.iter().map(get).max().unwrap_or(0);
        let name_w = width(|w| w.name.chars().count());
        let project_w = width(|w| w.project.chars().count());
        let model_w = width(|w| w.model.chars().count());
        let t = now();
        let mut lines = Vec::new();
        let mut selected_line = 0;
        if self.workers.is_empty() {
            lines.push(Line::styled(
                "  no workers yet; start one with: cogitor spawn ID --spec FILE",
                dim,
            ));
        }
        for row in &self.rows {
            match row {
                Row::Head(g, n) => {
                    if !lines.is_empty() {
                        lines.push(Line::raw(""));
                    }
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {}", GROUPS[*g]), bold),
                        Span::styled(format!(" {n}"), dim),
                    ]));
                }
                Row::Item(i) => {
                    let w = &self.workers[*i];
                    let on = Some(w.id) == self.selected;
                    if on {
                        selected_line = lines.len();
                    }
                    let state = w.state();
                    let mut spans = vec![Span::raw(if on { "› " } else { "  " })];
                    if many {
                        spans.push(Span::styled(format!("{:<project_w$}  ", w.project), dim));
                    }
                    spans.push(Span::styled(
                        format!("{:<name_w$}  ", w.name),
                        if on { bold } else { Style::new() },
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
                        dim,
                    ));
                    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
                    let room = (list.width as usize).saturating_sub(used + 1);
                    spans.push(Span::raw(clip(&w.note, room)));
                    lines.push(Line::from(spans));
                }
            }
        }
        let scroll = (selected_line + 2).saturating_sub(list.height as usize);
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), list);

        let title = match self.current() {
            Some(w) if w.branch.is_empty() => format!(" {} · {} ", w.name, w.cwd),
            Some(w) => format!(" {} · {} ", w.name, w.branch),
            None => String::new(),
        };
        let block = Block::new()
            .borders(Borders::TOP)
            .border_style(dim)
            .title(title);
        let room = block.inner(preview).height as usize;
        let text = match self.current() {
            Some(w) if w.id == self.preview.0 => self.preview.1.trim_end(),
            _ => "",
        };
        let all: Vec<&str> = text.lines().collect();
        let tail: Vec<Line> = all[all.len().saturating_sub(room)..]
            .iter()
            .map(|l| Line::raw(*l))
            .collect();
        f.render_widget(Paragraph::new(tail).block(block), preview);

        let name = self.current().map(|w| w.name.as_str()).unwrap_or_default();
        let footer = match &self.mode {
            Mode::Normal => Line::from(vec![
                Span::styled(
                    " enter focus · t tell · x close · a closed · q quit",
                    dim,
                ),
                Span::raw(format!("   {}", self.flash)),
            ]),
            Mode::Tell(text) => Line::from(vec![
                Span::styled(format!(" tell {name} › "), bold),
                Span::raw(format!("{text}█")),
            ]),
            Mode::Close => Line::styled(
                format!(" close {name} and clean up? y to confirm"),
                Style::new().fg(Color::Yellow),
            ),
        };
        f.render_widget(Paragraph::new(footer), foot);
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
        }
    }
}

pub fn run() -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let target = Arc::new(Mutex::new(None));
    let mut board = Board {
        store: Store::open()?,
        workers: Vec::new(),
        rows: Vec::new(),
        selected: None,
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
