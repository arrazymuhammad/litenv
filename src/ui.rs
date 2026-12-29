//! `litenv ui`: a page in the browser for the everyday commands. A button runs the same code as the MCP
//! tool of that name (`mcp::call`), so there is no second implementation of anything.
//!
//! Any website the user visits can send requests to 127.0.0.1, and this server can start programs. So:
//! it listens on 127.0.0.1 only, every call needs a random token in a custom header, and the Host and
//! Origin headers must be ours (which also stops DNS rebinding). The token reaches the page in the URL
//! fragment, which a browser never sends anywhere.

use crate::proc::Supervisor;
use crate::{mcp, paths, projects};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::Read;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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

/// Takes the same time wherever the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

impl Ui {
    fn is_us(&self, host: &str) -> bool {
        [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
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
            (Method::Post, "/api/state" | "/api/tool") => {}
            _ => return Reply::error(404, "not found"),
        }
        if !ask.token.is_some_and(|t| same_secret(t, &self.token)) {
            return Reply::error(401, "wrong or missing token");
        }
        let done = if ask.path == "/api/state" {
            self.state()
        } else {
            self.tool(body)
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
            .filter(|(s, _)| !s.name.starts_with("php-") && !s.name.starts_with("proc-"))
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
        let reply = self.respond(&ask, request.as_reader());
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
    }
}

fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no random numbers from Windows: {e}"))?;
    Ok(crate::install::hex(&bytes))
}

#[cfg(windows)]
fn open_browser(url: &str) -> bool {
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

#[cfg(not(windows))]
fn open_browser(_url: &str) -> bool {
    false
}

/// Serves the page until the process is stopped. `port` 0 takes any free one.
pub fn run(port: u16, open: bool, json_out: bool) -> Result<()> {
    // Services started from the page must not keep our output open after we exit.
    crate::proc::keep_std_handles_private();
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("port {port} is not free; leave --port out to use any"))?;
    let port = listener.local_addr()?.port();
    let server = Server::from_listener(listener, None).map_err(|e| anyhow!("{e}"))?;
    let ui = Arc::new(Ui {
        port,
        token: new_token()?,
        trusted: Mutex::new(None),
    });
    let url = format!("http://127.0.0.1:{port}/#{}", ui.token);
    if json_out {
        println!("{}", json!({ "ok": true, "url": url, "port": port }));
    } else {
        println!("LitEnv is open at {url}");
        println!("Keep this address to yourself: it can start programs on this PC.");
        println!("Ctrl+C closes the page's server. Your sites keep running.");
    }
    if open && !open_browser(&url) {
        eprintln!("could not open a browser; open the address above yourself");
    }
    // One thread per request: `up` can take a while, and the page keeps refreshing meanwhile.
    for request in server.incoming_requests() {
        let ui = Arc::clone(&ui);
        std::thread::spawn(move || ui.serve(request));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> Ui {
        Ui {
            port: 7000,
            token: "secret".into(),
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
