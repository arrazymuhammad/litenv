//! `litenv tui`: the dashboard inside a terminal. It reads what `litenv projects` reads and runs
//! the same commands as the web page.

use crate::proc::Supervisor;
use crate::{mcp, paths, projects, stack, ui};
use anyhow::{Result, bail};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Row, Table, TableState, Wrap};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

const AMBER: Color = Color::Rgb(0xff, 0xb2, 0x24);
const RED: Color = Color::Rgb(0xff, 0x7b, 0x6e);
const DIM: Color = Color::DarkGray;
const LOG_LINES: usize = 200;

enum Message {
    /// Projects, and the shared services as (name, port, running).
    State(Vec<Value>, Vec<(String, Option<u16>, bool)>),
    /// A command ended: the project's folder, what to say, whether it is bad news.
    Done(String, String, bool),
}

#[derive(Default)]
struct App {
    projects: Vec<Value>,
    shared: Vec<(String, Option<u16>, bool)>,
    /// The folder of the highlighted project, so it stays highlighted when the order changes.
    selected: Option<String>,
    table: TableState,
    /// Which of the project's logs is shown; `None` picks the most useful one.
    log: Option<usize>,
    busy: BTreeMap<String, &'static str>,
    message: (String, bool),
    loaded: bool,
}

fn text<'a>(p: &'a Value, key: &str) -> &'a str {
    p[key].as_str().unwrap_or("")
}

fn is_up(p: &Value) -> bool {
    matches!(text(p, "state"), "running" | "partial")
}

fn services(p: &Value) -> impl Iterator<Item = (&str, Option<u64>, bool)> {
    p["services"].as_array().into_iter().flatten().map(|s| {
        (
            text(s, "name"),
            s["port"].as_u64(),
            s["running"].as_bool().unwrap_or(false),
        )
    })
}

/// "PHP 8.3 · mariadb 12.3" or "app :3100".
fn stack_of(p: &Value) -> String {
    if p["error"].is_string() {
        return String::new();
    }
    let what = if p["app"].as_bool() == Some(true) {
        let own = format!("app-{}", text(p, "domain"));
        match services(p).find(|(name, ..)| *name == own) {
            Some((_, Some(port), _)) => format!("app :{port}"),
            _ => "app".to_string(),
        }
    } else {
        format!("PHP {}", p["php"].as_str().unwrap_or("(newest)"))
    };
    match p["db"]["engine"].as_str() {
        Some(engine) => {
            let version = p["db"]["version"].as_str().unwrap_or("");
            format!("{what} · {engine} {version}")
                .trim_end()
                .to_string()
        }
        None => what,
    }
}

/// Running first, then what needs a look, then the rest; names stay in order within each.
fn ordered(mut all: Vec<Value>) -> Vec<Value> {
    all.sort_by_key(|p| match text(p, "state") {
        "running" => 0,
        "partial" => 1,
        "error" => 2,
        _ => 3,
    });
    all
}

/// The logs that belong to a project, and the one to show first: what stopped, else the project's
/// own output, else the web server's.
fn logs_of(p: &Value) -> (Vec<String>, usize) {
    let mut names: Vec<String> = services(p).map(|(n, ..)| n.to_string()).collect();
    names.extend(
        [
            "nginx-access",
            "nginx-error",
            "apache-access",
            "apache-error",
        ]
        .map(String::from),
    );
    if let Some(engine) = p["db"]["engine"].as_str() {
        names.push(engine.to_string());
    }
    let first = services(p)
        .find(|(_, _, up)| !up)
        .or_else(|| services(p).find(|(n, ..)| !n.starts_with("php-")))
        .map(|(n, ..)| n)
        .unwrap_or("nginx-access");
    let at = names.iter().position(|n| n == first).unwrap_or(0);
    (names, at)
}

/// Logs may carry terminal colour codes and other control characters, which would garble the screen.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                // Up to the letter that ends the sequence.
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

impl App {
    fn current(&self) -> Option<&Value> {
        let path = self.selected.as_deref()?;
        self.projects.iter().find(|p| text(p, "path") == path)
    }

    fn select(&mut self, index: usize) {
        let path = self
            .projects
            .get(index)
            .map(|p| text(p, "path").to_string());
        if path != self.selected {
            self.log = None;
        }
        self.selected = path;
        self.table.select(Some(index));
    }

    fn step(&mut self, by: isize) {
        if self.projects.is_empty() {
            return;
        }
        let at = self.table.selected().unwrap_or(0) as isize;
        let next = (at + by).rem_euclid(self.projects.len() as isize);
        self.select(next as usize);
    }

    fn take(&mut self, message: Message) {
        match message {
            Message::State(projects, shared) => {
                self.projects = ordered(projects);
                self.shared = shared;
                self.loaded = true;
                let at = self
                    .projects
                    .iter()
                    .position(|p| Some(text(p, "path")) == self.selected.as_deref())
                    .unwrap_or(0);
                self.select(at);
            }
            Message::Done(path, said, bad) => {
                self.busy.remove(&path);
                self.message = (said, bad);
            }
        }
    }

    /// The command a key asks for, if it makes sense for the highlighted project.
    fn command(&mut self, key: char) -> Option<(String, &'static str)> {
        let p = self.current()?;
        let path = text(p, "path").to_string();
        if self.busy.contains_key(&path) || p["error"].is_string() {
            return None;
        }
        let (tool, doing) = match key {
            's' if text(p, "state") != "running" => ("up", "starting"),
            'x' if is_up(p) => ("down", "stopping"),
            'r' if is_up(p) => ("restart", "restarting"),
            _ => return None,
        };
        self.busy.insert(path.clone(), doing);
        self.message = (String::new(), false);
        Some((path, tool))
    }
}

/// What to tell after `up`, `down` or `restart`.
fn outcome(tool: &str, result: &str, failed: bool) -> (String, bool) {
    let v: Value = serde_json::from_str(result).unwrap_or(Value::Null);
    if failed {
        let why = v["error"].as_str().unwrap_or(result);
        return (why.to_string(), true);
    }
    if tool == "down" {
        return ("stopped".to_string(), false);
    }
    let domain = v["domain"].as_str().unwrap_or("");
    let hosts = v["hosts"].as_str().unwrap_or("");
    if hosts.starts_with("not linked") {
        return (format!("{domain} will not open yet: {hosts}"), true);
    }
    let dead: Vec<&str> = v["processes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["running"] == false)
        .filter_map(|p| p["name"].as_str())
        .collect();
    if !dead.is_empty() {
        return (format!("stopped at once: {}", dead.join(", ")), true);
    }
    (format!("running at {}", text(&v, "url")), false)
}

/// VS Code's own launcher on `path` (PATH). Relative entries are skipped: they would mean whatever
/// folder the dashboard was started in.
fn find_code(path: &OsStr) -> Option<PathBuf> {
    let name = if cfg!(windows) { "code.cmd" } else { "code" };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// `f` shows the project's folder, `v` opens it in VS Code. Says what happened.
fn open_folder(dir: &str, in_code: bool) -> (String, bool) {
    if !Path::new(dir).is_dir() {
        return (format!("{dir} is not there any more"), true);
    }
    if !in_code {
        // With the separator, Windows cannot take `C:\code\app` for an `app.bat` next to it.
        return if ui::open_browser(&format!("{dir}{MAIN_SEPARATOR}")) {
            (format!("opened {dir}"), false)
        } else {
            (
                format!("could not open a file manager; the folder is {dir}"),
                true,
            )
        };
    }
    let Some(code) = std::env::var_os("PATH").and_then(|p| find_code(&p)) else {
        return (
            "VS Code was not found: `code` is not on your PATH".to_string(),
            true,
        );
    };
    let mut command = Command::new(code);
    command
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(_) => (format!("opening {dir} in VS Code"), false),
        Err(e) => (format!("could not start VS Code: {e}"), true),
    }
}

fn run_command(path: String, tool: &'static str, back: Sender<Message>) {
    thread::spawn(move || {
        let (said, bad) = match mcp::call(tool, &json!({ "dir": path })) {
            Ok((result, failed)) => outcome(tool, &result, failed),
            Err(e) => (format!("{e:#}"), true),
        };
        let _ = back.send(Message::Done(path, said, bad));
    });
}

/// Looks every second, on its own thread so the keys never wait for it.
fn watch(back: Sender<Message>) -> Result<()> {
    let home = paths::home()?;
    thread::spawn(move || {
        let trusted = projects::ca_trusted(&home);
        loop {
            let shared = Supervisor::new(&home)
                .list()
                .unwrap_or_default()
                .into_iter()
                // What belongs to one project, and LitEnv's own helper, are not shared services.
                .filter(|(s, _)| {
                    s.name != "watcher"
                        && !["php-", "proc-", "app-"]
                            .iter()
                            .any(|own| s.name.starts_with(own))
                })
                .map(|(s, up)| (s.name, s.port, up))
                .collect();
            let state = Message::State(projects::collect(&home, trusted), shared);
            if back.send(state).is_err() {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
    Ok(())
}

fn draw(frame: &mut Frame, app: &mut App, log_name: &str, log: &str) {
    let [top, middle, bottom, status, keys] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Percentage(50),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let count = |state: &str| {
        app.projects
            .iter()
            .filter(|p| text(p, "state") == state)
            .count()
    };
    let failed = count("partial") + count("error");
    let mut head = vec![
        Span::styled(
            "▙▘ litenv ",
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            concat!(env!("CARGO_PKG_VERSION"), "  "),
            Style::new().fg(DIM),
        ),
        Span::raw(format!("{} up · ", count("running"))),
        Span::styled(
            format!("{failed} failed"),
            Style::new().fg(if failed > 0 { RED } else { DIM }),
        ),
        Span::styled(
            format!(" · {} off    ", count("stopped")),
            Style::new().fg(DIM),
        ),
    ];
    for (name, port, up) in &app.shared {
        head.push(Span::styled(
            "● ",
            Style::new().fg(if *up { AMBER } else { DIM }),
        ));
        let port = port.map_or_else(String::new, |p| format!(" {p}"));
        head.push(Span::raw(format!("{name}{port}   ")));
    }
    let rule = Block::new()
        .borders(Borders::BOTTOM)
        .border_style(Style::new().fg(DIM));
    frame.render_widget(Paragraph::new(Line::from(head)).block(rule), top);

    let [list, detail] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Percentage(38)]).areas(middle);
    if app.projects.is_empty() {
        let why = if app.loaded {
            "No projects yet. Run `litenv up` in a project folder, or `litenv projects add`."
        } else {
            "Looking…"
        };
        frame.render_widget(Paragraph::new(why).wrap(Wrap { trim: false }), list);
    }
    let rows = app.projects.iter().map(|p| {
        let working = app.busy.get(text(p, "path"));
        let (mark, colour) = match (working, text(p, "state")) {
            (Some(_), _) => ("◌", AMBER),
            (None, "running") => ("●", AMBER),
            (None, "partial" | "error") => ("✕", RED),
            _ => ("○", DIM),
        };
        let style = match colour {
            AMBER => Style::new(),
            other => Style::new().fg(other),
        };
        Row::new([
            Span::styled(mark, Style::new().fg(colour)),
            Span::styled(text(p, "name").to_string(), style),
            Span::styled(
                working.map_or_else(|| stack_of(p), |w| format!("{w}…")),
                style,
            ),
            Span::styled(text(p, "domain").to_string(), style),
        ])
    });
    let widths = [
        Constraint::Length(1),
        Constraint::Fill(2),
        Constraint::Fill(3),
        Constraint::Fill(2),
    ];
    let table = Table::new(rows, widths)
        .column_spacing(2)
        .row_highlight_style(Style::new().bg(AMBER).fg(Color::Black));
    frame.render_stateful_widget(table, list, &mut app.table);

    let side = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::new().fg(DIM));
    let mut lines = Vec::new();
    if let Some(p) = app.current() {
        let row = |key: &str, value: String| {
            Line::from(vec![
                Span::styled(format!(" {key:<6}"), Style::new().fg(DIM)),
                Span::raw(value),
            ])
        };
        lines.push(Line::styled(
            format!(" {}", text(p, "name")),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        if let Some(error) = p["error"].as_str() {
            lines.push(Line::styled(format!(" {error}"), Style::new().fg(RED)));
        } else {
            lines.push(row("url", text(p, "url").to_string()));
            lines.push(row("runs", stack_of(p)));
            for (name, port, up) in services(p) {
                let port = port.map_or_else(String::new, |p| format!(" :{p}"));
                let style = Style::new().fg(if up { AMBER } else { RED });
                let dot = Span::styled(if up { " ● " } else { " ✕ " }, style);
                lines.push(Line::from(vec![dot, Span::raw(format!("{name}{port}"))]));
            }
        }
        lines.push(row("root", text(p, "path").to_string()));
        let same = match text(p, "state") {
            "running" => "litenv down",
            "partial" => "litenv restart",
            _ => "litenv up",
        };
        lines.push(Line::from(""));
        lines.push(Line::styled(format!(" $ {same}"), Style::new().fg(AMBER)));
    }
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(side),
        detail,
    );

    let title = format!(" log: {log_name} ");
    let frame_of_log = Block::new()
        .borders(Borders::TOP)
        .border_style(Style::new().fg(DIM))
        .title(title);
    let height = usize::from(bottom.height.saturating_sub(1));
    let all: Vec<&str> = log.lines().collect();
    let tail: Vec<Line> = all[all.len().saturating_sub(height)..]
        .iter()
        .map(|l| Line::raw(plain(l)))
        .collect();
    frame.render_widget(Paragraph::new(tail).block(frame_of_log), bottom);

    let (said, bad) = &app.message;
    let colour = Style::new().fg(if *bad { RED } else { AMBER });
    let said = said.lines().next().unwrap_or("").to_string();
    frame.render_widget(Paragraph::new(Line::styled(said, colour)), status);
    frame.render_widget(
        Paragraph::new(
            "↑↓ select  s start  x stop  r restart  o open  f folder  v code  l log  q quit",
        )
        .style(Style::new().fg(DIM)),
        keys,
    );
}

fn serve(
    terminal: &mut ratatui::DefaultTerminal,
    from: Receiver<Message>,
    back: Sender<Message>,
) -> Result<()> {
    let home = paths::home()?;
    let sup = Supervisor::new(&home);
    let mut app = App::default();
    let (mut log_name, mut log) = (String::new(), String::new());
    let mut read_at = Instant::now();
    loop {
        while let Ok(message) = from.try_recv() {
            app.take(message);
        }
        let name = app.current().map_or_else(String::new, |p| {
            let (names, first) = logs_of(p);
            names[app.log.unwrap_or(first) % names.len()].clone()
        });
        if name != log_name || read_at.elapsed() > Duration::from_secs(1) {
            log = if name.is_empty() {
                String::new()
            } else {
                stack::tail_lines(&sup.log_path(&name), LOG_LINES)
            };
            log_name = name;
            read_at = Instant::now();
        }
        terminal.draw(|frame| draw(frame, &mut app, &log_name, &log))?;
        if !event::poll(Duration::from_millis(150))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Up | KeyCode::Char('k') => app.step(-1),
            KeyCode::Down | KeyCode::Char('j') => app.step(1),
            KeyCode::Char('l') => {
                if let Some((names, first)) = app.current().map(logs_of) {
                    app.log = Some((app.log.unwrap_or(first) + 1) % names.len());
                }
            }
            KeyCode::Char('o') => {
                if let Some(p) = app.current().filter(|p| is_up(p)) {
                    ui::open_browser(text(p, "url"));
                }
            }
            KeyCode::Char(c @ ('f' | 'v')) => {
                if let Some(p) = app.current() {
                    app.message = open_folder(text(p, "path"), c == 'v');
                }
            }
            KeyCode::Char(c) => {
                if let Some((path, tool)) = app.command(c) {
                    run_command(path, tool, back.clone());
                }
            }
            _ => {}
        }
    }
}

pub fn run() -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(
            "`litenv tui` needs an interactive terminal; from a script use `litenv projects --json`"
        );
    }
    // Services started from here must not keep our output open after we exit.
    crate::proc::keep_std_handles_private();
    let (back, from) = channel();
    watch(back.clone())?;
    let mut terminal = ratatui::init();
    let result = serve(&mut terminal, from, back);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn project(name: &str, state: &str, up: bool) -> Value {
        json!({
            "path": format!("C:\\code\\{name}"), "name": name, "domain": format!("{name}.test"),
            "url": format!("http://{name}.test"), "state": state, "app": true, "php": null, "db": null,
            "services": [{ "name": format!("app-{name}.test"), "port": 3100, "running": up }],
        })
    }

    fn loaded() -> App {
        let mut app = App::default();
        app.take(Message::State(
            vec![
                project("aaa", "stopped", false),
                project("bad", "partial", false),
                project("run", "running", true),
            ],
            vec![("nginx".into(), Some(80), true)],
        ));
        app
    }

    #[test]
    fn running_projects_come_first_and_the_highlight_follows_its_project() {
        let mut app = loaded();
        let names: Vec<&str> = app.projects.iter().map(|p| text(p, "name")).collect();
        assert_eq!(names, ["run", "bad", "aaa"]);
        app.step(1);
        app.take(Message::State(
            vec![
                project("bad", "running", true),
                project("run", "running", true),
            ],
            Vec::new(),
        ));
        assert_eq!(text(app.current().unwrap(), "name"), "bad");
        app.step(-1);
        assert_eq!(text(app.current().unwrap(), "name"), "run");
    }

    #[test]
    fn keys_only_ask_for_what_makes_sense_and_one_thing_at_a_time() {
        let mut app = loaded();
        assert_eq!(app.command('s'), None, "it is running already");
        assert_eq!(app.command('x').unwrap().1, "down");
        assert_eq!(app.command('r'), None, "still stopping");
        app.step(-1);
        assert_eq!(app.command('x'), None, "it is off");
        assert_eq!(app.command('s').unwrap().1, "up");
    }

    #[test]
    fn the_log_shown_first_is_the_one_that_stopped() {
        let (names, at) = logs_of(&project("bad", "partial", false));
        assert_eq!(names[at], "app-bad.test");
    }

    #[test]
    fn vs_code_is_only_taken_from_an_absolute_path_entry() {
        let d = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "code.cmd" } else { "code" };
        std::fs::write(d.path().join(name), "").unwrap();
        let path = std::env::join_paths([Path::new("."), d.path()]).unwrap();
        assert_eq!(find_code(&path), Some(d.path().join(name)));
        assert_eq!(find_code(OsStr::new(".")), None);
        let (said, bad) = open_folder(&d.path().join("gone").to_string_lossy(), true);
        assert!(bad && said.contains("not there"), "{said}");
    }

    #[test]
    fn colour_codes_do_not_reach_the_screen() {
        assert_eq!(
            plain("\u{1b}[2m12:00\u{1b}[0m \u{1b}[32mok\u{7}\tx"),
            "12:00 ok    x"
        );
    }

    #[test]
    fn a_failed_command_says_why() {
        let (said, bad) = outcome("up", r#"{"ok":false,"error":"port 80 is in use"}"#, true);
        assert_eq!((said.as_str(), bad), ("port 80 is in use", true));
        let ok = r#"{"url":"http://a.test","hosts":"linked","processes":[]}"#;
        assert_eq!(
            outcome("up", ok, false),
            ("running at http://a.test".to_string(), false)
        );
    }

    #[test]
    fn the_screen_holds_the_list_the_details_and_the_log() {
        let mut app = loaded();
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal
            .draw(|f| draw(f, &mut app, "app-run.test", "listening on 3100\n"))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen: Vec<String> = buffer
            .content
            .chunks(110)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect();
        let screen = screen.join("\n");
        println!("{screen}");
        for part in [
            "1 up",
            "1 failed",
            "nginx 80",
            "run.test",
            "log: app-run.test",
            "listening on 3100",
            "q quit",
        ] {
            assert!(screen.contains(part), "{part} is missing");
        }
    }
}
