use crate::paths;
use anyhow::Result;
use serde::Serialize;
use std::net::TcpListener;
use std::process::Command;

#[derive(Serialize)]
struct Check {
    name: String,
    ok: bool,
    detail: String,
    /// What to do next, written so a human or an AI agent can act on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

const PORTS: &[(u16, &str)] = &[
    (80, "http"),
    (443, "https"),
    (3306, "mysql/mariadb"),
    (5432, "postgres"),
    (6379, "redis"),
    (9000, "php-fpm/cgi"),
];

pub fn run(json: bool) -> Result<()> {
    let mut checks: Vec<Check> = Vec::new();

    for (port, label) in PORTS {
        checks.push(check_port(*port, label));
    }
    checks.push(check_hosts());
    checks.push(check_https_ca());
    checks.push(check_home());

    let all_ok = checks.iter().all(|c| c.ok);
    if json {
        println!("{}", serde_json::json!({ "ok": all_ok, "checks": checks }));
    } else {
        for c in &checks {
            println!(
                "[{}] {}: {}",
                if c.ok { " ok " } else { "FAIL" },
                c.name,
                c.detail
            );
            if let Some(f) = &c.fix {
                println!("       fix: {f}");
            }
        }
    }
    if !all_ok {
        std::process::exit(2);
    }
    Ok(())
}

fn check_port(port: u16, label: &str) -> Check {
    let name = format!("port {port} ({label})");
    // Our own services are expected to hold their ports; that is not a conflict.
    if let Ok(list) = crate::proc::Supervisor::new(paths::home().unwrap_or_default()).list()
        && let Some((s, _)) = list.iter().find(|(s, up)| *up && s.port == Some(port))
    {
        return Check {
            name,
            ok: true,
            detail: format!("in use by LitEnv's {} (PID {})", s.name, s.pid),
            fix: None,
        };
    }
    // Bind and drop at once: a socket still open here would make `port_holder` report ourselves.
    let bindable = TcpListener::bind(("127.0.0.1", port)).is_ok();
    let holder = port_holder(port);
    // Same rule as `up`: on 443 only the bind counts, because a listener on 0.0.0.0 (Laragon's Apache)
    // does not stop us from taking 127.0.0.1. Elsewhere any listener is a conflict.
    let (ok, detail, fix) = match (bindable, holder) {
        (true, None) => (true, "free".to_string(), None),
        (true, Some((pid, proc))) if port == 443 => (
            true,
            format!("LitEnv can bind 127.0.0.1, but {proc} (PID {pid}) also listens on this port"),
            Some(format!(
                "nothing to do for LitEnv; stop {proc} if it confuses which site answers"
            )),
        ),
        (_, Some((pid, proc))) => (
            false,
            format!("in use by {proc} (PID {pid})"),
            Some(format!(
                "stop {proc} (e.g. `taskkill /PID {pid}`) or pick another port"
            )),
        ),
        (false, None) => (
            false,
            "in use or not bindable".to_string(),
            Some(format!(
                "run `netstat -ano | findstr :{port}` to find the owner"
            )),
        ),
    };
    Check {
        name,
        ok,
        detail,
        fix,
    }
}

/// Find the PID and image name listening on a port (Windows: netstat + tasklist).
pub fn port_holder(port: u16) -> Option<(u32, String)> {
    if !cfg!(windows) {
        return None;
    }
    let out = Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let needle = format!(":{port}");
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 && cols[3] == "LISTENING" && cols[1].ends_with(&needle) {
            let pid: u32 = cols[4].parse().ok()?;
            let t = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
                .output()
                .ok()?;
            let s = String::from_utf8_lossy(&t.stdout);
            let name = s
                .split(',')
                .next()
                .map(|x| x.trim().trim_matches('"').to_string())
                .filter(|x| !x.is_empty() && !x.starts_with("INFO"))
                .unwrap_or_else(|| "unknown".into());
            return Some((pid, name));
        }
    }
    None
}

fn check_hosts() -> Check {
    let path = paths::hosts_file();
    let name = "hosts file".to_string();
    // Open for append without writing anything: tests permission only.
    match std::fs::OpenOptions::new().append(true).open(&path) {
        Ok(_) => Check {
            name,
            ok: true,
            detail: format!("{} is writable", path.display()),
            fix: None,
        },
        // Not writable is the normal state for a standard user: `litenv link` asks for UAC itself.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Check {
            name,
            ok: true,
            detail: format!(
                "{} needs elevation (normal); `litenv link` will show a UAC prompt",
                path.display()
            ),
            fix: None,
        },
        Err(e) => Check {
            name,
            ok: false,
            detail: format!("cannot open {} ({e})", path.display()),
            fix: Some(
                "check that the hosts file exists and is not locked by another program".into(),
            ),
        },
    }
}

/// Not trusting the CA is a choice, not a broken setup, so it never fails the run.
fn check_https_ca() -> Check {
    let name = "https CA".to_string();
    let state = paths::home().and_then(|h| match crate::tls::load_ca(&h)? {
        None => Ok(None),
        Some(ca) => Ok(Some((crate::tls::is_trusted(&ca)?, ca.name))),
    });
    let (ok, detail, fix) = match state {
        Ok(Some((true, ca))) => (true, format!("'{ca}' is trusted"), None),
        Ok(Some((false, ca))) => (
            true,
            format!("'{ca}' is not trusted; browsers will warn on https://*.test"),
            Some("run `litenv trust`".to_string()),
        ),
        Ok(None) => (
            true,
            "not created yet".to_string(),
            Some("run `litenv trust` to use https://*.test".to_string()),
        ),
        Err(e) => (false, format!("{e:#}"), None),
    };
    Check {
        name,
        ok,
        detail,
        fix,
    }
}

fn check_home() -> Check {
    let name = "litenv home".to_string();
    match paths::home() {
        Ok(h) => Check {
            name,
            ok: true,
            detail: h.display().to_string(),
            fix: None,
        },
        Err(e) => Check {
            name,
            ok: false,
            detail: e.to_string(),
            fix: None,
        },
    }
}
