use crate::proc::Supervisor;
use crate::{config, install, paths};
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

/// Tools a project needs: nginx plus everything litenv.toml names that LitEnv installs.
fn needed(project: &config::Project) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    if let Some(php) = &project.php {
        out.push(("php".to_string(), Some(php.version.clone())));
        out.push(("nginx".to_string(), None));
    }
    if let Some(db) = &project.db
        && crate::db::Engine::from_name(&db.engine).is_some()
    {
        out.push((db.engine.clone(), db.version.clone()));
    }
    for (tool, version) in &project.tools {
        out.push((tool.clone(), Some(version.clone())));
    }
    if crate::services::wants_mail(project) {
        out.push((crate::services::MAILPIT.to_string(), None));
    }
    out
}

fn spec(tool: &str, version: &Option<String>) -> String {
    match version {
        Some(v) => format!("{tool} {v}"),
        None => tool.to_string(),
    }
}

fn check_project() -> Option<Check> {
    let file = config::find_file()?;
    let name = "project".to_string();
    Some(match config::load(&file) {
        Err(e) => Check {
            name,
            ok: false,
            detail: format!("{e:#}"),
            fix: Some(format!("correct {}", file.display())),
        },
        Ok(project) => {
            let missing: Vec<String> = needed(&project)
                .iter()
                .filter(|(t, v)| matches!(install::installed_newest(t, v.as_deref()), Ok(None)))
                .map(|(t, v)| spec(t, v))
                .collect();
            if missing.is_empty() {
                Check {
                    name,
                    ok: true,
                    detail: format!("{}: every tool it needs is installed", project.name),
                    fix: None,
                }
            } else {
                Check {
                    name,
                    ok: false,
                    detail: format!("{} needs: {}", project.name, missing.join(", ")),
                    fix: Some("run `litenv doctor --fix` to install them".into()),
                }
            }
        }
    })
}

/// Services that are recorded but no longer running (crashed, or the PC restarted).
fn dead_services(sup: &Supervisor) -> Vec<String> {
    sup.list()
        .into_iter()
        .flatten()
        .filter(|(_, up)| !up)
        .map(|(s, _)| s.name)
        .collect()
}

fn check_services(sup: &Supervisor) -> Check {
    let name = "services".to_string();
    let dead = dead_services(sup);
    if dead.is_empty() {
        Check {
            name,
            ok: true,
            detail: "no stopped services left behind".into(),
            fix: None,
        }
    } else {
        Check {
            name,
            ok: false,
            detail: format!("not running any more: {}", dead.join(", ")),
            fix: Some(
                "see `litenv logs <name>`, then `litenv up`; `litenv doctor --fix` clears them"
                    .into(),
            ),
        }
    }
}

#[derive(Serialize)]
struct Fix {
    name: String,
    ok: bool,
    detail: String,
}

/// Only what cannot hurt: install missing tools (verified downloads) and forget dead services. It does
/// not stop other programs, edit the hosts file or touch certificates.
fn apply_fixes(sup: &Supervisor) -> Vec<Fix> {
    let mut done = Vec::new();
    for name in dead_services(sup) {
        let r = sup.stop(&name, None, std::time::Duration::ZERO);
        done.push(Fix {
            detail: match &r {
                Ok(_) => "removed the record of a stopped service".into(),
                Err(e) => format!("{e:#}"),
            },
            ok: r.is_ok(),
            name,
        });
    }
    let project = config::find_file().and_then(|f| config::load(&f).ok());
    for (tool, version) in project.as_ref().map(needed).unwrap_or_default() {
        match install::ensure(&tool, version.as_deref()) {
            Ok((_, false)) => {}
            Ok((v, true)) => done.push(Fix {
                name: spec(&tool, &version),
                ok: true,
                detail: format!("installed {tool} {v}"),
            }),
            Err(e) => done.push(Fix {
                name: spec(&tool, &version),
                ok: false,
                detail: format!("{e:#}"),
            }),
        }
    }
    done
}

pub fn run(json: bool, fix: bool) -> Result<()> {
    let sup = Supervisor::new(paths::home()?);
    let fixes = if fix { apply_fixes(&sup) } else { Vec::new() };
    let mut checks: Vec<Check> = Vec::new();

    for (port, label) in PORTS {
        checks.push(check_port(*port, label));
    }
    checks.push(check_hosts());
    checks.push(check_https_ca());
    checks.push(check_home());
    checks.push(check_services(&sup));
    checks.extend(check_project());

    let all_ok = checks.iter().all(|c| c.ok);
    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": all_ok, "checks": checks, "fixes": fixes })
        );
    } else {
        for f in &fixes {
            println!(
                "[{}] fix {}: {}",
                if f.ok { "done" } else { "FAIL" },
                f.name,
                f.detail
            );
        }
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
    if let Ok(list) = Supervisor::new(paths::home().unwrap_or_default()).list()
        && let Some((s, _)) = list.iter().find(|(s, up)| *up && s.port == Some(port))
    {
        return Check {
            name,
            ok: true,
            detail: format!("in use by LitEnv's {} (PID {})", s.name, s.pid),
            fix: None,
        };
    }
    // nginx listens on 443 too, but its saved state only names port 80.
    if let Some((pid, _)) = port_holder(port)
        && let Ok(home) = paths::home()
        && let Ok(Some(nginx)) = Supervisor::new(home).running("nginx")
        && crate::proc::runs(pid, &nginx.exe)
    {
        return Check {
            name,
            ok: true,
            detail: format!("in use by LitEnv's nginx (PID {pid})"),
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
