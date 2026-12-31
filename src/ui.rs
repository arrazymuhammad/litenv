//! `litenv ui`: a page in the browser for the everyday commands. A button runs the same code as the MCP
//! tool of that name (`mcp::call`), so there is no second implementation of anything.
//!
//! Any website the user visits can send requests to 127.0.0.1, and this server can start programs. So:
//! it listens on 127.0.0.1 only, every call needs a random token in a custom header, and the Host and
//! Origin headers must be ours (which also stops DNS rebinding). The token reaches the page in the URL
//! fragment, which a browser never sends anywhere.

use crate::proc::Supervisor;
use crate::{config, mcp, paths, projects};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server};

const HTML: &str = include_str!("ui/index.html");
const JS: &str = include_str!("ui/app.js");
const CSS: &str = include_str!("ui/app.css");

const TOKEN_HEADER: &str = "X-LitEnv-Token";
const MAX_BODY: u64 = 64 * 1024;

/// What the page may run. Not here: anything that destroys data, and installing by name.
const ALLOWED: &[&str] = &[
    "doctor",
    "init",
    "up",
    "down",
    "restart",
    "logs",
    "db_list",
    "db_create",
    "db_backup",
    "project_add",
    "project_forget",
];

struct Ui {
    port: u16,
    token: String,
    build: String,
    /// Asking Windows whether the CA is trusted starts a program, so not on every refresh.
    trusted: Mutex<Option<(Instant, bool)>>,
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: String,
}

impl Reply {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            kind: "application/json",
            body: value.to_string(),
        }
    }

    fn error(status: u16, text: impl Into<String>) -> Self {
        Self::json(status, json!({ "error": text.into() }))
    }
}

/// The parts of a request that decide what happens.
struct Ask<'a> {
    method: &'a Method,
    path: &'a str,
    host: Option<&'a str>,
    origin: Option<&'a str>,
    token: Option<&'a str>,
}

/// Where the dashboard is unless it is taken. Unassigned at IANA.
const DEFAULT_PORT: u16 = 7390;

/// Takes the same time wherever the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

impl Ui {
    fn is_us(&self, host: &str) -> bool {
        [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
            format!("{}:{}", config::OWN_DOMAIN, self.port),
        ]
        .iter()
        .any(|h| h.eq_ignore_ascii_case(host))
    }

    fn respond(&self, ask: &Ask, body: &mut dyn Read) -> Reply {
        if !ask.host.is_some_and(|h| self.is_us(h)) {
            return Reply::error(403, "wrong Host header");
        }
        let foreign = |o: &str| !o.strip_prefix("http://").is_some_and(|h| self.is_us(h));
        if ask.origin.is_some_and(foreign) {
            return Reply::error(403, "requests from other sites are refused");
        }
        let file = |kind, text: &str| Reply {
            status: 200,
            kind,
            body: text.to_string(),
        };
        match (ask.method, ask.path) {
            (Method::Get, "/") => return file("text/html; charset=utf-8", HTML),
            (Method::Get, "/app.js") => return file("text/javascript; charset=utf-8", JS),
            (Method::Get, "/app.css") => return file("text/css; charset=utf-8", CSS),
            (Method::Post, "/api/state" | "/api/tool" | "/api/file") => {}
            (Method::Post, "/api/ping" | "/api/quit") => {}
            _ => return Reply::error(404, "not found"),
        }
        if !ask.token.is_some_and(|t| same_secret(t, &self.token)) {
            return Reply::error(401, "wrong or missing token");
        }
        let done = match ask.path {
            "/api/state" => self.state(),
            "/api/ping" | "/api/quit" => Ok(json!({ "build": self.build })),
            "/api/file" => file_of(body),
            _ => self.tool(body),
        };
        done.map_or_else(
            |e| Reply::error(400, format!("{e:#}")),
            |v| Reply::json(200, v),
        )
    }

    fn state(&self) -> Result<Value> {
        let home = paths::home()?;
        let trusted = {
            let mut cache = self.trusted.lock().map_err(|_| anyhow!("internal lock"))?;
            match *cache {
                Some((at, value)) if at.elapsed() < Duration::from_secs(30) => value,
                _ => {
                    let value = projects::ca_trusted(&home);
                    *cache = Some((Instant::now(), value));
                    value
                }
            }
        };
        let shared: Vec<Value> = Supervisor::new(&home)
            .list()?
            .into_iter()
            .filter(|(s, _)| {
                !["php-", "proc-", "app-"]
                    .iter()
                    .any(|own| s.name.starts_with(own))
            })
            .map(|(s, up)| json!({ "name": s.name, "port": s.port, "running": up }))
            .collect();
        Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "home": home,
            "ca_trusted": trusted,
            "projects": projects::collect(&home, trusted),
            "shared": shared,
        }))
    }

    /// `{"name", "args"}` -> `{"failed", "result"}`; the result is JSON where the command prints JSON.
    fn tool(&self, body: &mut dyn Read) -> Result<Value> {
        let mut text = String::new();
        body.take(MAX_BODY + 1).read_to_string(&mut text)?;
        if text.len() as u64 > MAX_BODY {
            bail!("the request is too large");
        }
        let ask: Value = serde_json::from_str(&text).context("the request is not JSON")?;
        let name = ask["name"].as_str().unwrap_or("");
        if !ALLOWED.contains(&name) {
            bail!("'{name}' is not available here");
        }
        let (text, failed) = mcp::call(name, &ask["args"])?;
        let result = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok(json!({ "failed": failed, "result": result }))
    }

    fn serve(&self, mut request: Request) {
        let header = |name: &str| {
            request
                .headers()
                .iter()
                .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
                .map(|h| h.value.as_str().to_string())
        };
        let (host, origin, token) = (header("Host"), header("Origin"), header(TOKEN_HEADER));
        let (method, url) = (request.method().clone(), request.url().to_string());
        let ask = Ask {
            method: &method,
            path: url.split('?').next().unwrap_or(""),
            host: host.as_deref(),
            origin: origin.as_deref(),
            token: token.as_deref(),
        };
        let quit_asked = ask.path == "/api/quit";
        let reply = self.respond(&ask, request.as_reader());
        // Only after the token was accepted.
        let quit = quit_asked && reply.status == 200;
        let mut response = Response::from_string(reply.body).with_status_code(reply.status);
        for (name, value) in [
            ("Content-Type", reply.kind),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            ("Referrer-Policy", "no-referrer"),
            (
                "Content-Security-Policy",
                "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            ),
        ] {
            if let Ok(h) = Header::from_bytes(name, value) {
                response.add_header(h);
            }
        }
        // The browser may have gone away; that is no reason to stop.
        let _ = request.respond(response);
        if quit {
            if let Ok(home) = paths::home() {
                let _ = fs::remove_file(record_file(&home));
            }
            std::process::exit(0);
        }
    }
}

/// `{"path"}` of a listed project -> `{"text"}`, its litenv.toml.
fn file_of(body: &mut dyn Read) -> Result<Value> {
    let ask: Value =
        serde_json::from_reader(body.take(MAX_BODY)).context("the request is not JSON")?;
    let dir = ask["path"].as_str().context("no path")?;
    let text = projects::file_text(&paths::home()?, dir.as_ref())?;
    Ok(json!({ "text": text }))
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no random numbers from Windows: {e}"))?;
    Ok(crate::install::hex(&bytes))
}

#[cfg(windows)]
pub(crate) fn open_browser(url: &str) -> bool {
    use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: an all-zero SHELLEXECUTEINFOW is valid; the fields we need are set below.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.nShow = 1; // SW_SHOWNORMAL
    // SAFETY: `info` is initialised and both strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) != 0 }
}

/// Through xdg-open, which every desktop has. False without a desktop, so the URL is printed instead.
#[cfg(not(windows))]
pub(crate) fn open_browser(url: &str) -> bool {
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    desktop
        && Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
}

// ---------- the server in the background ----------

/// Where the running server can be found again. It is in LitEnv's own folder, in the user's profile:
/// whoever can read it can already run `litenv`.
#[derive(Serialize, Deserialize)]
struct Record {
    port: u16,
    token: String,
    /// Both loopback addresses are ours, so the name is safe to use.
    #[serde(default)]
    named: bool,
}

impl Record {
    fn url(&self) -> String {
        // A browser may take the name to ::1. If another program has that one, it would get the key.
        let host = if self.named {
            config::OWN_DOMAIN
        } else {
            "127.0.0.1"
        };
        format!("http://{host}:{}/#{}", self.port, self.token)
    }

    fn call(&self, path: &str) -> Option<Value> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .ok()?;
        let reply = client
            .post(format!("http://127.0.0.1:{}{path}", self.port))
            .header(TOKEN_HEADER, &self.token)
            .send()
            .ok()?;
        reply.status().is_success().then(|| reply.json().ok())?
    }
}

fn record_file(home: &Path) -> PathBuf {
    home.join("conf").join("ui.json")
}

/// Changes when litenv.exe is replaced, so an old server is not mistaken for this build's.
fn build_stamp() -> String {
    let of_exe = || -> Option<String> {
        let meta = crate::paths::this_exe().ok()?.metadata().ok()?;
        let changed = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(format!("{}-{}", meta.len(), changed.as_secs()))
    };
    of_exe().unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// The server that answers now, with the build it runs.
fn running(home: &Path) -> Option<(Record, String)> {
    let record: Record = serde_json::from_str(&fs::read_to_string(record_file(home)).ok()?).ok()?;
    let build = record.call("/api/ping")?["build"].as_str()?.to_string();
    Some((record, build))
}

/// Where the dashboard answers, without the key; None when it is not running.
pub(crate) fn address(home: &Path) -> Option<String> {
    let url = running(home)?.0.url();
    Some(url.split('#').next()?.to_string())
}

/// Ends the server. False when there was none.
pub fn stop(home: &Path) -> bool {
    let Some((record, _)) = running(home) else {
        return false;
    };
    record.call("/api/quit");
    let gone = Instant::now() + Duration::from_secs(3);
    while running(home).is_some() && Instant::now() < gone {
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Starts the server as a process of its own, so closing the terminal leaves it running.
fn start(home: &Path, port: u16) -> Result<Record> {
    // Neither the server nor what it starts may keep our caller's pipe open.
    crate::proc::keep_std_handles_private();
    let _ = fs::remove_file(record_file(home));
    fs::create_dir_all(home.join("conf"))?;
    let home_full = std::path::absolute(home)?;
    let mut cmd = Command::new(crate::paths::this_exe()?);
    cmd.args([
        "ui",
        "--foreground",
        "--no-open",
        "--port",
        &port.to_string(),
    ])
    // Not the current folder: that would lock the project folder.
    .current_dir(&home_full)
    .env("LITENV_HOME", &home_full)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // A session of its own, or closing the terminal would end it.
    #[cfg(unix)]
    crate::proc::detach(&mut cmd);
    let mut child = cmd.spawn().context("starting the dashboard")?;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Some((record, _)) = running(home) {
            return Ok(record);
        }
        if let Some(status) = child.try_wait()? {
            if port != 0 {
                bail!("port {port} is not free; leave --port out to use any");
            }
            bail!("the dashboard ended at once ({status})");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    bail!("the dashboard did not start")
}

/// The listener on 127.0.0.1 and, on the same port, on ::1 when that is free too. `port` 0 means the usual
/// one, or any free one when that is taken.
fn listen(port: u16) -> Result<(TcpListener, Option<TcpListener>)> {
    let wanted = if port == 0 { DEFAULT_PORT } else { port };
    let both = |p: u16| {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, p))?;
        let p = v4.local_addr()?.port();
        Ok::<_, std::io::Error>((v4, TcpListener::bind((Ipv6Addr::LOCALHOST, p)).ok()))
    };
    match both(wanted) {
        Ok((v4, Some(v6))) => Ok((v4, Some(v6))),
        // Someone else has part of the usual port: better another one with the name than this without.
        _ if port == 0 => both(0).context("no free port"),
        Ok(only_v4) => Ok(only_v4),
        Err(e) => {
            Err(e).with_context(|| format!("port {port} is not free; leave --port out to use any"))
        }
    }
}

/// Serves the page until it is told to stop. `port` 0: see `listen`.
fn serve_forever(home: &Path, port: u16) -> Result<()> {
    // Services started from the page must not keep our output open after we exit.
    crate::proc::keep_std_handles_private();
    let (v4, v6) = listen(port)?;
    let port = v4.local_addr()?.port();
    let server_on = |l| Server::from_listener(l, None).map_err(|e| anyhow!("{e}"));
    let server = server_on(v4)?;
    let server6 = v6.map(server_on).transpose()?;
    let ui = Arc::new(Ui {
        port,
        token: new_token()?,
        build: build_stamp(),
        trusted: Mutex::new(None),
    });
    let record = Record {
        port,
        token: ui.token.clone(),
        named: server6.is_some(),
    };
    fs::create_dir_all(home.join("conf"))?;
    fs::write(record_file(home), serde_json::to_string(&record)?)?;
    if let Some(server6) = server6 {
        let ui = Arc::clone(&ui);
        std::thread::spawn(move || accept(&server6, &ui));
    }
    accept(&server, &ui);
    Ok(())
}

/// One thread per request: `up` can take a while, and the page keeps refreshing meanwhile.
fn accept(server: &Server, ui: &Arc<Ui>) {
    for request in server.incoming_requests() {
        let ui = Arc::clone(ui);
        std::thread::spawn(move || ui.serve(request));
    }
}

pub fn run(port: u16, open: bool, end: bool, foreground: bool, json_out: bool) -> Result<()> {
    let home = paths::home()?;
    if foreground {
        return serve_forever(&home, port);
    }
    if end {
        let stopped = stop(&home);
        if json_out {
            println!("{}", json!({ "ok": true, "stopped": stopped }));
        } else if stopped {
            println!("the dashboard is closed; your sites keep running");
        } else {
            println!("the dashboard was not running");
        }
        return Ok(());
    }
    let record = match running(&home) {
        Some((record, build)) if build == build_stamp() && (port == 0 || port == record.port) => {
            record
        }
        other => {
            if other.is_some() {
                stop(&home);
            }
            start(&home, port)?
        }
    };
    let url = record.url();
    if json_out {
        println!("{}", json!({ "ok": true, "url": url, "port": record.port }));
    } else {
        println!("LitEnv is open at {url}");
        println!("Keep this address to yourself: it can start programs on this PC.");
        println!("It stays on after you close this terminal; `litenv ui --stop` closes it.");
    }
    if open && !open_browser(&url) {
        eprintln!("could not open a browser; open the address above yourself");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quitting_needs_the_key() {
        let status = |token| {
            let mut a = ask(&Method::Post, "/api/quit");
            a.token = token;
            ui().respond(&a, &mut std::io::empty()).status
        };
        assert_eq!(status(None), 401);
        assert_eq!(status(Some("guess!")), 401);
        assert_eq!(status(Some("secret")), 200);
    }

    #[test]
    fn the_dashboard_answers_to_its_own_name() {
        assert!(ui().is_us("litenv.localhost:7000"));
        assert!(!ui().is_us("other.localhost:7000"));
        assert!(config::check_domain("LitEnv.localhost").is_err());
        assert!(config::check_domain("litenv.test").is_ok());
    }

    fn ui() -> Ui {
        Ui {
            port: 7000,
            token: "secret".into(),
            build: "test".into(),
            trusted: Mutex::new(Some((Instant::now(), false))),
        }
    }

    fn ask<'a>(method: &'a Method, path: &'a str) -> Ask<'a> {
        Ask {
            method,
            path,
            host: Some("127.0.0.1:7000"),
            origin: Some("http://127.0.0.1:7000"),
            token: Some("secret"),
        }
    }

    fn status(a: &Ask, body: &str) -> u16 {
        ui().respond(a, &mut body.as_bytes()).status
    }

    #[test]
    fn the_page_loads_without_a_token_but_nothing_else_does() {
        for path in ["/", "/app.js", "/app.css"] {
            let mut a = ask(&Method::Get, path);
            (a.token, a.origin) = (None, None);
            assert_eq!(status(&a, ""), 200, "{path}");
        }
        for token in [None, Some(""), Some("secreT"), Some("secret1")] {
            let mut a = ask(&Method::Post, "/api/tool");
            a.token = token;
            assert_eq!(status(&a, r#"{"name":"up"}"#), 401);
        }
        assert_eq!(status(&ask(&Method::Get, "/api/state"), ""), 404);
        assert_eq!(status(&ask(&Method::Get, "/../Cargo.toml"), ""), 404);
    }

    #[test]
    fn other_sites_are_refused_even_with_the_token() {
        for host in [None, Some("evil.test:7000"), Some("127.0.0.1:7001")] {
            let mut a = ask(&Method::Post, "/api/state");
            a.host = host;
            assert_eq!(status(&a, ""), 403);
        }
        for origin in [
            "https://evil.example",
            "null",
            "http://127.0.0.1:7001",
            "https://127.0.0.1:7000",
        ] {
            let mut a = ask(&Method::Post, "/api/state");
            a.origin = Some(origin);
            assert_eq!(status(&a, ""), 403, "{origin}");
        }
    }

    #[test]
    fn only_listed_tools_run() {
        let a = ask(&Method::Post, "/api/tool");
        for body in [
            r#"{"name":"db_drop","args":{}}"#,
            r#"{"name":"install"}"#,
            "{}",
            "not json",
        ] {
            assert_eq!(status(&a, body), 400, "{body}");
        }
        assert_eq!(status(&a, &"x".repeat(MAX_BODY as usize + 1)), 400);
        for name in ALLOWED {
            assert!(mcp::has_tool(name), "{name}");
        }
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert!(a.len() == 64 && a != b);
    }
}
