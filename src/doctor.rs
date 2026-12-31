use crate::proc::Supervisor;
use crate::{config, install, paths, share, web};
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

/// Port, label, and the `[db] engine`s that need it (none: every site does). Only fixed ports are here:
/// php-cgi takes any free one.
const PORTS: &[(u16, &str, &[&str])] = &[
    (80, "http", &[]),
    (443, "https", &[]),
    (3306, "mysql/mariadb", &["mariadb", "mysql"]),
    (5432, "postgres", &["postgres"]),
];

/// Tools a project needs: nginx plus everything litenv.toml names that LitEnv installs.
pub(crate) fn needed(project: &config::Project) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let php = project.php.as_ref().filter(|_| project.app.is_none());
    if let Some(php) = php {
        out.push(("php".to_string(), Some(php.version.clone())));
    }
    if php.is_some() || project.app.is_some() {
        out.push(("nginx".to_string(), None));
        // Apache serves the site behind nginx.
        if project.server.as_deref() == Some("apache") {
            out.push(("apache".to_string(), None));
        }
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
    if crate::services::wants_redis(project) {
        out.push((crate::services::REDIS.to_string(), None));
    }
    if crate::services::wants_meili(project) {
        out.push((crate::services::MEILI.to_string(), None));
    }
    out
}

pub(crate) fn spec(tool: &str, version: &Option<String>) -> String {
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

/// The project's PHP starts on this PC. Nothing to say while it is not installed.
fn check_php() -> Option<Check> {
    let project = config::load(&config::find_file()?).ok()?;
    let version = project.php.as_ref().map(|p| p.version.as_str());
    let found = install::installed_newest("php", version).ok()??;
    let problem = install::install_dir("php", &found).map_or_else(
        |e| Some(format!("{e:#}")),
        |dir| crate::webconf::php_problem(&dir, &crate::tls::system32("")),
    );
    Some(match problem {
        None => Check {
            name: "php".into(),
            ok: true,
            detail: format!("PHP {found} runs"),
            fix: None,
        },
        Some(why) => {
            let (detail, fix) = why
                .rsplit_once("; ")
                .unwrap_or((&why, "reinstall that PHP"));
            Check {
                name: "php".into(),
                ok: false,
                detail: detail.into(),
                fix: Some(fix.into()),
            }
        }
    })
}

/// A distribution's PHP loads only the extensions whose packages are installed.
#[cfg(unix)]
fn check_extensions() -> Option<Check> {
    let file = config::find_file()?;
    let project = config::load(&file).ok()?;
    let php = project.php.as_ref().map(|p| p.version.as_str());
    let found = install::installed_newest("php", php).ok()??;
    let dir = install::install_dir("php", &found).ok()?;
    let name = "php extensions".to_string();
    Some(
        match crate::system_tools::project_missing(&project, file.parent()?, &dir, &found) {
            None => Check {
                name,
                ok: true,
                detail: "the common ones are there".into(),
                fix: None,
            },
            Some(m) => Check {
                name,
                ok: false,
                detail: format!("not loaded: {}", m.extensions.join(", ")),
                fix: Some(m.fix),
            },
        },
    )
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

/// The sites whose config still sends requests to `port`.
fn sites_using(home: &std::path::Path, port: u16) -> Vec<String> {
    let needles = [format!("127.0.0.1:{port}"), format!("[::1]:{port}")];
    let sends = |file: &std::path::Path| {
        std::fs::read_to_string(file).is_ok_and(|text| {
            text.lines()
                .filter(|l| !l.trim_start().starts_with("listen "))
                .any(|l| {
                    needles.iter().any(|n| {
                        l.match_indices(n.as_str()).any(|(i, _)| {
                            !l[i + n.len()..].starts_with(|c: char| c.is_ascii_digit())
                        })
                    })
                })
        })
    };
    web::site_files(home)
        .iter()
        .filter_map(|f| f.file_stem()?.to_str().map(String::from))
        .filter(|d| sends(&web::vhost(home, d)) || sends(&web::backend_file(home, d)))
        .collect()
}

/// Forgets the services that ended. A port that a served site still sends requests to must not look free:
/// another project would get it, and with it those requests.
fn clear_dead(home: &std::path::Path, sup: &Supervisor) -> Vec<Fix> {
    let mut done = Vec::new();
    let serving = web::running(sup).ok().flatten().is_some();
    for name in dead_services(sup) {
        let port = sup.load(&name).ok().flatten().and_then(|s| s.port);
        let sites = port.map_or_else(Vec::new, |p| sites_using(home, p));
        let (ok, detail) = if serving && !sites.is_empty() {
            match sup.restart(&name) {
                Ok(_) => (true, "started it again; a site sends to its port".into()),
                Err(e) => (
                    false,
                    format!(
                        "kept, because {} still sends to its port. Run `litenv down` and `litenv up` there ({e:#})",
                        sites.join(", ")
                    ),
                ),
            }
        } else {
            // With no web server running the site's config is left over, and goes too.
            for domain in &sites {
                let _ = share::stop_tunnel(home, sup, domain);
                web::remove_site(home, domain);
            }
            match sup.stop(&name, None, std::time::Duration::ZERO) {
                Ok(_) => (true, "removed the record of a stopped service".into()),
                Err(e) => (false, format!("{e:#}")),
            }
        };
        done.push(Fix { name, ok, detail });
    }
    done
}

/// Only what cannot hurt: install missing tools (verified downloads) and forget dead services. It does
/// not stop other programs, edit the hosts file or touch certificates.
fn apply_fixes(sup: &Supervisor) -> Vec<Fix> {
    let mut done = Vec::new();
    // An `up` running at the same time may be starting a service again that looked dead a moment ago.
    let lock = paths::home().and_then(|h| crate::proc::lock(&h));
    if let Ok(home) = paths::home() {
        done.extend(clear_dead(&home, sup));
    }
    drop(lock);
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

    let project = config::find_file().and_then(|f| config::load(&f).ok());
    let engine = project.and_then(|p| p.db).map(|d| d.engine);
    for (port, label, needs) in PORTS {
        let used = needs.is_empty() || engine.as_deref().is_some_and(|e| needs.contains(&e));
        checks.push(check_port(*port, label, used));
    }
    checks.push(check_hosts());
    checks.push(check_https_ca());
    checks.push(check_home());
    checks.push(check_services(&sup));
    checks.extend(check_project());
    checks.extend(check_php());
    #[cfg(unix)]
    checks.extend(check_extensions());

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

/// `used`: this project cannot start while another program holds the port.
fn check_port(port: u16, label: &str, used: bool) -> Check {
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
        && let Ok(Some((server, svc))) = crate::web::running(&Supervisor::new(home))
        && crate::proc::runs(pid, &svc.exe)
    {
        return Check {
            name,
            ok: true,
            detail: format!("in use by LitEnv's {} (PID {pid})", server.name()),
            fix: None,
        };
    }
    // nginx listens on 443 too, and here there is no way to name a port's owner.
    #[cfg(unix)]
    if port == 443
        && let Ok(home) = paths::home()
        && let Ok(Some((server, svc))) = crate::web::running(&Supervisor::new(home))
    {
        return Check {
            name,
            ok: true,
            detail: format!("in use by LitEnv's {} (PID {})", server.name(), svc.pid),
            fix: None,
        };
    }
    #[cfg(unix)]
    if used && let Some((what, fix)) = crate::stack::linux_port_problem(port) {
        return Check {
            name,
            ok: false,
            detail: what,
            fix: Some(fix),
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
        (_, holder) if !used => {
            let who = holder.map_or("another program".into(), |(pid, proc)| {
                format!("{proc} (PID {pid})")
            });
            (
                true,
                format!("in use by {who}; only a project with this database needs it"),
                None,
            )
        }
        (_, Some((pid, proc))) => (
            false,
            format!("in use by {proc} (PID {pid})"),
            Some(format!(
                "stop {proc} from the program that started it (Laragon, XAMPP, IIS, a Windows service)"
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
    let pid = listener(&String::from_utf8_lossy(&out.stdout), port)?;
    let t = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&t.stdout);
    let name = s
        .trim()
        .strip_prefix('"')
        .and_then(|x| x.split('"').next())
        .map_or("unknown".to_string(), String::from);
    Some((pid, name))
}

/// The PID listening on `port` in `netstat -ano` output. The state column is translated on a non-English
/// Windows ("ABHÖREN"), but only a listener has a remote port of 0.
fn listener(netstat: &str, port: u16) -> Option<u32> {
    let needle = format!(":{port}");
    netstat.lines().find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let found = cols.len() >= 5 && cols[1].ends_with(&needle) && cols[2].ends_with(":0");
        found.then(|| cols.last()?.parse().ok()).flatten()
    })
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
        // Not writable is the normal state for a standard user: `litenv link` elevates by itself.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Check {
            name,
            ok: true,
            detail: format!(
                "{} needs elevation (normal); `litenv link` will {}",
                path.display(),
                if cfg!(windows) {
                    "show a UAC prompt"
                } else {
                    "use sudo"
                }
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
        Some(ca) => Ok(Some((crate::tls::is_trusted(&ca.name)?, ca.name))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listeners_are_found_in_any_windows_language() {
        let t = "\n  Proto  Lokale Adresse  Remoteadresse  Status  PID\n  \
                 TCP    127.0.0.1:49200  127.0.0.1:80  HERGESTELLT  11\n  \
                 TCP    127.0.0.1:80  127.0.0.1:49200  HERGESTELLT  4\n  \
                 TCP    0.0.0.0:80  0.0.0.0:0  ABHÖREN  42\n  \
                 TCP    0.0.0.0:8080  0.0.0.0:0  LISTENING  43\n";
        assert_eq!(listener(t, 80), Some(42));
        assert_eq!(listener(t, 8080), Some(43));
        assert_eq!(listener(t, 49200), None);
    }

    #[test]
    fn a_port_nobody_needs_is_not_a_failure() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(check_port(port, "x", false).ok);
        let c = check_port(port, "x", true);
        assert!(!c.ok && !c.fix.unwrap().contains("taskkill"));
    }

    fn dead_worker(home: &std::path::Path) -> Supervisor {
        let sup = Supervisor::new(home);
        std::fs::create_dir_all(home.join("run")).unwrap();
        let record = serde_json::json!({ "name": "php-w.test-1", "pid": u32::MAX - 1,
            "exe": "x", "port": 19000, "started": 1 });
        std::fs::write(sup.state_path("php-w.test-1"), record.to_string()).unwrap();
        let vhost = crate::web::vhost(home, "w.test");
        std::fs::create_dir_all(vhost.parent().unwrap()).unwrap();
        std::fs::write(&vhost, "upstream u {\n    server 127.0.0.1:19000;\n}\n").unwrap();
        sup
    }

    #[test]
    fn a_port_a_site_still_sends_to_is_not_given_away() {
        let d = tempfile::tempdir().unwrap();
        let sup = dead_worker(d.path());
        let me = std::process::id();
        let server = serde_json::json!({ "name": "nginx", "pid": me,
            "exe": std::env::current_exe().unwrap(), "port": 80,
            "started": crate::proc::created(me).unwrap() });
        std::fs::write(sup.state_path("nginx"), server.to_string()).unwrap();
        clear_dead(d.path(), &sup);
        assert!(sup.load("php-w.test-1").unwrap().is_some(), "port freed");
    }

    #[test]
    fn a_stale_site_goes_together_with_its_record() {
        let d = tempfile::tempdir().unwrap();
        let sup = dead_worker(d.path());
        clear_dead(d.path(), &sup);
        assert!(sup.load("php-w.test-1").unwrap().is_none());
        assert!(!crate::web::vhost(d.path(), "w.test").exists());
    }
}
