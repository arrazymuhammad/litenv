//! `litenv up | down | restart | ps | logs`: wires the supervisor (`proc`) and the generated
//! config (`webconf`) into commands.
//!
//! Services: one shared `nginx`, and per project a pool of `php-<domain>-<n>` php-cgi processes.

use crate::error::coded;
use crate::proc::{self, Supervisor, Svc};
use crate::{config, db, hosts, install, paths, services, tls, webconf};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const NGINX: &str = "nginx";
const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;
const PORT_FROM: u16 = 9000;
const PORT_TO: u16 = 9199;

fn worker_name(domain: &str, n: usize) -> String {
    format!("php-{domain}-{n}")
}

/// Saved php-cgi workers of one project (running or not), by name.
fn project_workers(sup: &Supervisor, domain: &str) -> Result<Vec<(Svc, bool)>> {
    let prefix = format!("php-{domain}-");
    Ok(sup
        .list()?
        .into_iter()
        .filter(|(s, _)| {
            s.name
                .strip_prefix(&prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect())
}

/// Something is listening on, or has bound, 127.0.0.1:`port`.
pub(crate) fn port_busy(port: u16) -> bool {
    proc::wait_port(port, Duration::from_millis(250))
        || TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// `n` ports from the php range that nobody uses and no other LitEnv service has claimed.
fn free_ports(n: usize, claimed: &HashSet<u16>) -> Result<Vec<u16>> {
    let ports: Vec<u16> = (PORT_FROM..=PORT_TO)
        .filter(|p| !claimed.contains(p) && !port_busy(*p))
        .take(n)
        .collect();
    if ports.len() < n {
        bail!("not enough free ports between {PORT_FROM} and {PORT_TO} for {n} php workers");
    }
    Ok(ports)
}

fn tool(name: &str, req: Option<&str>) -> Result<(String, PathBuf)> {
    match install::installed_newest(name, req)? {
        Some(v) => {
            let dir = install::install_dir(name, &v)?;
            Ok((v, dir))
        }
        None => {
            let r = req.map(|r| format!(" {r}")).unwrap_or_default();
            coded!(
                NOT_INSTALLED,
                "{name}{r} is not installed. Fix: litenv install {name}{r}"
            )
        }
    }
}

/// `nginx -p <prefix> -c <conf> [-s signal]` for the generated config.
fn nginx_cmd(exe: &Path, home: &Path, signal: Option<&str>) -> Command {
    let prefix = webconf::nginx_prefix(home);
    let mut c = Command::new(exe);
    c.arg("-p")
        .arg(&prefix)
        .arg("-c")
        .arg(prefix.join("nginx.conf"));
    if let Some(s) = signal {
        c.arg("-s").arg(s);
    }
    c
}

fn nginx_signal(exe: &Path, home: &Path, signal: &str) -> Result<()> {
    let out = nginx_cmd(exe, home, Some(signal))
        .output()
        .with_context(|| format!("running {}", exe.display()))?;
    if !out.status.success() {
        bail!(
            "nginx -s {signal} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// True once nginx on 127.0.0.1:80 answers for `domain` from the config we just wrote. `nginx -s reload`
/// returns before the new workers take over, and until then a request for a new domain is served by the
/// old config's default site (seen in testing: beta.test answered by alpha's PHP).
fn wait_site_live(domain: &str, stamp: &str, limit: Duration) -> bool {
    use std::io::Write;
    let want = format!("litenv-site {domain} {stamp}");
    let end = std::time::Instant::now() + limit;
    loop {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], HTTP_PORT));
        if let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let req = format!(
                "GET /__litenv/ping HTTP/1.0\r\nHost: {domain}\r\nConnection: close\r\n\r\n"
            );
            let mut body = Vec::new();
            if s.write_all(req.as_bytes()).is_ok()
                && s.read_to_end(&mut body).is_ok()
                && String::from_utf8_lossy(&body).contains(&want)
            {
                return true;
            }
        }
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Last `n` lines of a file (reads at most the final 256 KB).
pub(crate) fn tail_lines(path: &Path, n: usize) -> String {
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let start = len.saturating_sub(256 * 1024);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn svc_json(s: &Svc) -> Value {
    json!({ "name": s.name, "pid": s.pid, "port": s.port })
}

/// Certificate for `domain`, or the reason this site stays on HTTP. HTTPS never stops `up`.
fn https_leaf(home: &Path, sup: &Supervisor, domain: &str) -> Result<tls::Leaf, String> {
    if !domain.ends_with(".test") {
        return Err("the LitEnv CA only covers .test domains".into());
    }
    // Our running nginx already holds 443 if any site listens on it. Otherwise only a bind test counts:
    // a program on 0.0.0.0:443 does not stop us from taking 127.0.0.1:443.
    let listen = format!("listen 127.0.0.1:{HTTPS_PORT} ssl;");
    let ours = sup.running(NGINX).ok().flatten().is_some()
        && site_files(&webconf::nginx_prefix(home).join("sites"))
            .iter()
            .any(|f| fs::read_to_string(f).is_ok_and(|s| s.contains(&listen)));
    if !ours && TcpListener::bind(("127.0.0.1", HTTPS_PORT)).is_err() {
        let who = crate::doctor::port_holder(HTTPS_PORT)
            .map_or("another program".to_string(), |(pid, name)| {
                format!("{name} (PID {pid})")
            });
        return Err(format!("port {HTTPS_PORT} is already in use by {who}"));
    }
    tls::ensure_ca(home)
        .and_then(|ca| tls::issue(home, ca, domain))
        .map_err(|e| format!("{e:#}"))
}

// ---------- up ----------

fn up_impl(link: bool) -> Result<(Value, String)> {
    let path = config::find_file().ok_or_else(|| {
        crate::error::Coded::new(
            crate::error::NO_PROJECT,
            format!("no {} found; run `litenv init` first", config::FILE_NAME),
        )
    })?;
    let project = config::load(&path)?;
    let dir = path.parent().context("project folder")?.to_path_buf();
    let domain = project.domain.clone();
    let home = paths::home()?;
    let sup = Supervisor::new(&home);

    let docroot = webconf::docroot(&dir, &project.root)?;
    if !docroot.is_dir() {
        bail!(
            "web root {} does not exist; fix `root` in litenv.toml (current: \"{}\")",
            docroot.display(),
            project.root
        );
    }
    // nginx only needs port 80 when we have to start it; checked first so the message is ours, not nginx's.
    if sup.running(NGINX)?.is_none() && port_busy(HTTP_PORT) {
        let who = crate::doctor::port_holder(HTTP_PORT)
            .map_or("another program".to_string(), |(pid, name)| {
                format!("{name} (PID {pid})")
            });
        coded!(
            PORT_IN_USE,
            "port {HTTP_PORT} is already in use by {who}, so nginx cannot start. \
             Stop it (Laragon, IIS, Apache?) and run `litenv up` again; `litenv doctor` lists every port"
        );
    }

    let workers = project.php.as_ref().map_or(Ok(4), |p| p.worker_count())?;
    let (php_ver, php_dir) = tool("php", project.php.as_ref().map(|p| p.version.as_str()))?;
    let (nginx_ver, nginx_dir) = tool("nginx", None)?;
    let (php_cgi, nginx_exe) = (php_dir.join("php-cgi.exe"), nginx_dir.join("nginx.exe"));
    for exe in [&php_cgi, &nginx_exe] {
        if !exe.is_file() {
            bail!("{} is missing; reinstall that tool", exe.display());
        }
    }

    if let Err(e) = webconf::ensure_ca_bundle(&home) {
        eprintln!("warning: no CA bundle ({e:#}); HTTPS calls made by PHP will fail");
    }
    let processes = services::parse(&project.processes)?;
    // The database goes first: if it cannot start, nothing of this site has been started yet.
    let database = match &project.db {
        Some(d) => db::Engine::from_name(&d.engine)
            .map(|e| db::start(&home, &sup, e, d.version.as_deref()))
            .transpose()?,
        None => None,
    };
    let (db_json, db_line) = match (&database, &project.db) {
        (Some(d), _) => (
            json!({
                "engine": d.engine.name(), "version": d.version, "host": "127.0.0.1",
                "port": d.engine.port(), "user": d.engine.user(), "password": "", "pid": d.svc.pid,
                "action": if d.fresh { "started" } else { "running" },
            }),
            format!(
                "{} {} on 127.0.0.1:{} (user {}, no password)",
                d.engine.name(),
                d.version,
                d.engine.port(),
                d.engine.user()
            ),
        ),
        (None, Some(d)) => {
            let why = format!("litenv does not run '{}' yet", d.engine);
            (json!({ "engine": d.engine, "reason": why }), why)
        }
        (None, None) => (Value::Null, "none".to_string()),
    };
    let mail = if services::wants_mail(&project) {
        Some(services::start_mail(&home, &sup)?)
    } else {
        None
    };
    // Before php.ini: it lists the CA, which this creates on first use.
    let leaf = https_leaf(&home, &sup, &domain);
    let ini = webconf::write_php_ini(&home, &php_dir, &php_ver, Some(&project))?;

    // Reuse the pool only if every worker is running and the count is right; otherwise rebuild it.
    let existing = project_workers(&sup, &domain)?;
    // A pool of another PHP version must not survive `litenv use php`.
    let reuse = !ini.changed
        && existing.len() == workers
        && existing
            .iter()
            .all(|(s, up)| *up && Path::new(&s.exe) == php_cgi);
    let ports: Vec<u16> = if reuse {
        let p: Vec<u16> = existing.iter().filter_map(|(s, _)| s.port).collect();
        if p.len() != workers {
            bail!("saved state of the php workers has no port; run `litenv down` first");
        }
        p
    } else {
        let claimed: HashSet<u16> = sup
            .list()?
            .iter()
            .filter(|(_, up)| *up)
            .filter_map(|(s, _)| s.port)
            .collect();
        free_ports(workers, &claimed)?
    };

    // Config first, validated before anything is started or reloaded.
    let site = webconf::Site {
        domain: &domain,
        docroot: &docroot,
        php_ports: &ports,
        listen_port: HTTP_PORT,
        nginx_dir: &nginx_dir,
        tls: leaf.as_ref().ok().map(|l| (HTTPS_PORT, l)),
    };
    let (_, vhost) = webconf::write_nginx(&home, &nginx_dir, &site)?;
    if let Err(e) = webconf::nginx_test(&nginx_exe, &home) {
        // A bad vhost left in sites/ would break nginx for every other project.
        let _ = fs::remove_file(vhost);
        return Err(e);
    }

    let mut started: Vec<Svc> = Vec::new();
    if reuse {
        started.extend(existing.into_iter().map(|(s, _)| s));
    } else {
        for (s, _) in &existing {
            sup.stop(&s.name, None, Duration::from_secs(1))?;
        }
        let args_for = |port: u16| {
            vec![
                "-b".to_string(),
                format!("127.0.0.1:{port}"),
                "-c".to_string(),
                ini.path.to_string_lossy().into_owned(),
            ]
        };
        for (i, port) in ports.iter().enumerate() {
            // php-cgi exits after PHP_FCGI_MAX_REQUESTS requests (500 by default is widely reported) and there
            // is no manager on Windows to respawn it; 0 turns the limit off.
            let r = sup.start_with_env(
                &worker_name(&domain, i + 1),
                &php_cgi,
                &args_for(*port),
                &dir,
                Some(*port),
                &[("PHP_FCGI_MAX_REQUESTS", "0")],
            );
            match r {
                Ok(s) => started.push(s),
                Err(e) => {
                    stop_all(&sup, &started);
                    return Err(e);
                }
            }
        }
        for s in &started {
            let port = s.port.unwrap_or_default();
            if !proc::wait_port(port, Duration::from_secs(10)) {
                let log = tail_lines(&sup.log_path(&s.name), 10);
                stop_all(&sup, &started);
                bail!(
                    "{} did not start listening on port {port}. Log {}:\n{log}",
                    s.name,
                    sup.log_path(&s.name).display()
                );
            }
        }
    }

    let (nginx_svc, nginx_action) = match sup.running(NGINX)? {
        Some(svc) => {
            nginx_signal(Path::new(&svc.exe), &home, "reload")?;
            (svc, "reloaded")
        }
        None => {
            let prefix = webconf::nginx_prefix(&home);
            let args = vec![
                "-p".to_string(),
                prefix.to_string_lossy().into_owned(),
                "-c".to_string(),
                prefix.join("nginx.conf").to_string_lossy().into_owned(),
            ];
            let svc = sup.start(NGINX, &nginx_exe, &args, &prefix, Some(HTTP_PORT))?;
            if !proc::wait_port(HTTP_PORT, Duration::from_secs(10)) {
                let log = tail_lines(&home.join("logs").join("nginx-error.log"), 10);
                stop_all(&sup, &started);
                let _ = sup.stop(NGINX, None, Duration::from_secs(1));
                bail!("nginx did not start listening on port {HTTP_PORT}. nginx-error.log:\n{log}");
            }
            (svc, "started")
        }
    };

    if !wait_site_live(&domain, &webconf::stamp(&ports), Duration::from_secs(8)) {
        let log = tail_lines(&home.join("logs").join("nginx-error.log"), 10);
        bail!("nginx is running but does not serve {domain} yet. nginx-error.log:\n{log}");
    }

    let hosts_state = if !link {
        "skipped (--no-hosts)".to_string()
    } else {
        match hosts::ensure(true, &domain) {
            Ok(true) => "linked".to_string(),
            Ok(false) => "already linked".to_string(),
            Err(e) => format!(
                "not linked ({e:#}); run `litenv link` as admin or use the IP with a Host header"
            ),
        }
    };

    let running = services::start_processes(&sup, &dir, &domain, &processes)?;
    let trusted = leaf.is_ok()
        && tls::load_ca(&home)
            .and_then(|ca| ca.map_or(Ok(false), |ca| tls::is_trusted(&ca)))
            .unwrap_or(false);
    // The https URL is only offered when a browser will accept it.
    let url = format!("{}://{domain}", if trusted { "https" } else { "http" });
    let (https, https_line) = match &leaf {
        Ok(_) if trusted => (
            json!({ "enabled": true, "trusted": true }),
            "on".to_string(),
        ),
        Ok(_) => (
            json!({ "enabled": true, "trusted": false, "fix": "litenv trust" }),
            "on, but not trusted yet; run `litenv trust` once".to_string(),
        ),
        Err(why) => (
            json!({ "enabled": false, "trusted": false, "reason": why }),
            format!("off ({why})"),
        ),
    };
    let value = json!({
        "ok": true,
        "project": project.name,
        "domain": domain,
        "url": url,
        "php": { "version": php_ver, "workers": started.iter().map(svc_json).collect::<Vec<_>>() },
        "nginx": { "version": nginx_ver, "action": nginx_action, "pid": nginx_svc.pid },
        "https": https,
        "db": db_json,
        "mail": mail.as_ref().map(|(svc, _)| json!({
            "smtp": format!("127.0.0.1:{}", services::SMTP_PORT),
            "ui": format!("http://127.0.0.1:{}", services::MAIL_UI_PORT),
            "pid": svc.pid,
        })),
        "processes": running.iter().map(|p| json!({
            "name": p.svc.name, "pid": p.svc.pid, "command": p.command, "running": p.running,
            "log": p.log_tail,
        })).collect::<Vec<_>>(),
        "hosts": hosts_state,
        "reused_php_pool": reuse,
    });
    let human = format!(
        "up: {url}\n  php {php_ver}: {workers} workers on ports {}\n  nginx {nginx_ver} {nginx_action} (pid {})\n  https: {https_line}\n  db: {db_line}\n  hosts: {hosts_state}",
        ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        nginx_svc.pid
    );
    let mut human = human;
    if mail.is_some() {
        human.push_str(&format!(
            "\n  mail: smtp 127.0.0.1:{}, inbox http://127.0.0.1:{}",
            services::SMTP_PORT,
            services::MAIL_UI_PORT
        ));
    }
    for p in &running {
        if p.running {
            human.push_str(&format!(
                "\n  {}: {} (pid {})",
                p.svc.name, p.command, p.svc.pid
            ));
        } else {
            human.push_str(&format!(
                "\n  {}: exited at once; `litenv logs {}`\n{}",
                p.svc.name, p.svc.name, p.log_tail
            ));
        }
    }
    Ok((value, human))
}

fn stop_all(sup: &Supervisor, svcs: &[Svc]) {
    for s in svcs {
        let _ = sup.stop(&s.name, None, Duration::from_secs(1));
    }
}

pub fn up(link: bool, json: bool) -> Result<()> {
    let (v, human) = up_impl(link)?;
    println!("{}", if json { v.to_string() } else { human });
    Ok(())
}

// ---------- down ----------

fn site_files(sites: &Path) -> Vec<PathBuf> {
    fs::read_dir(sites)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "conf"))
        .collect()
}

/// Stops this project's workers and removes its vhost (or everything with `all`). nginx is reloaded, or
/// stopped when no site is left. The hosts entry stays unless `unlink` (removing it needs UAC again).
fn down_impl(all: bool, unlink: bool) -> Result<(Value, String)> {
    let home = paths::home()?;
    let sup = Supervisor::new(&home);
    let sites = webconf::nginx_prefix(&home).join("sites");
    let grace = Duration::from_secs(3);
    let mut stopped: Vec<String> = Vec::new();
    let mut domain = None;

    if all {
        stopped.extend(services::stop_processes(&sup, None)?);
        for (s, _) in sup.list()? {
            if s.name.starts_with("php-") && sup.stop(&s.name, None, grace)? {
                stopped.push(s.name);
            }
        }
        for f in site_files(&sites) {
            let _ = fs::remove_file(f);
        }
    } else {
        let project = config::load_current()?;
        stopped.extend(services::stop_processes(&sup, Some(&project.domain))?);
        for (s, _) in project_workers(&sup, &project.domain)? {
            if sup.stop(&s.name, None, grace)? {
                stopped.push(s.name);
            }
        }
        let _ = fs::remove_file(sites.join(format!("{}.conf", project.domain)));
        domain = Some(project.domain);
    }

    let nginx = match sup.running(NGINX)? {
        None => "not running",
        Some(svc) => {
            let exe = PathBuf::from(&svc.exe);
            if site_files(&sites).is_empty() {
                sup.stop(
                    NGINX,
                    Some(nginx_cmd(&exe, &home, Some("quit"))),
                    Duration::from_secs(5),
                )?;
                stopped.push(NGINX.to_string());
                "stopped (no sites left)"
            } else {
                nginx_signal(&exe, &home, "reload")?;
                "reloaded (other sites still up)"
            }
        }
    };
    // The database is shared like nginx: it goes down with the last site.
    if site_files(&sites).is_empty() {
        if sup.stop(services::MAILPIT, None, grace)? {
            stopped.push(services::MAILPIT.to_string());
        }
        for engine in db::Engine::ALL {
            if db::stop(&home, &sup, engine)? {
                stopped.push(engine.name().to_string());
            }
        }
    }

    let mut unlinked = false;
    if unlink && let Some(d) = &domain {
        unlinked = hosts::ensure(false, d)?;
    }
    let value = json!({ "ok": true, "stopped": stopped, "nginx": nginx, "unlinked": unlinked });
    let human = if stopped.is_empty() {
        format!("nothing was running; nginx: {nginx}")
    } else {
        format!("down: stopped {}; nginx {nginx}", stopped.join(", "))
    };
    Ok((value, human))
}

/// `down --all` without printing, for `purge`.
pub fn stop_everything() -> Result<()> {
    down_impl(true, false).map(|_| ())
}

pub fn down(all: bool, unlink: bool, json: bool) -> Result<()> {
    let (v, human) = down_impl(all, unlink)?;
    println!("{}", if json { v.to_string() } else { human });
    Ok(())
}

pub fn restart(link: bool, json: bool) -> Result<()> {
    down_impl(false, false)?;
    up(link, json)
}

// ---------- ps ----------

pub fn ps(json: bool) -> Result<()> {
    let sup = Supervisor::new(paths::home()?);
    let list = sup.list()?;
    if json {
        let items: Vec<Value> = list
            .iter()
            .map(|(s, up)| {
                json!({ "name": s.name, "pid": s.pid, "port": s.port, "running": up,
                        "started": s.started, "exe": s.exe })
            })
            .collect();
        println!("{}", json!({ "ok": true, "services": items }));
    } else if list.is_empty() {
        println!("no services (run `litenv up`)");
    } else {
        for (s, up) in &list {
            println!(
                "{:<28} {:<8} pid {:<7} port {}",
                s.name,
                if *up { "running" } else { "dead" },
                s.pid,
                s.port.map_or("-".into(), |p| p.to_string())
            );
        }
    }
    Ok(())
}

// ---------- logs ----------

pub fn logs(name: Option<&str>, lines: usize, follow: bool) -> Result<()> {
    let dir = paths::home()?.join("logs");
    let name = name.unwrap_or("nginx-error");
    proc::check_name(name)?;
    let path = dir.join(format!("{name}.log"));
    if !path.is_file() {
        let mut have: Vec<String> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|n| n.strip_suffix(".log"))
                    .map(String::from)
            })
            .collect();
        have.sort();
        bail!(
            "no log named '{name}'. Available: {}",
            if have.is_empty() {
                "none yet (run `litenv up`)".to_string()
            } else {
                have.join(", ")
            }
        );
    }
    let t = tail_lines(&path, lines);
    if !t.is_empty() {
        println!("{t}");
    }
    if !follow {
        return Ok(());
    }
    let mut pos = fs::metadata(&path)?.len();
    loop {
        std::thread::sleep(Duration::from_millis(400));
        let Ok(mut f) = fs::File::open(&path) else {
            continue;
        };
        let len = f.metadata().map_or(0, |m| m.len());
        if len < pos {
            pos = 0; // the log was truncated or rotated
        }
        if len > pos {
            let mut buf = Vec::new();
            f.seek(SeekFrom::Start(pos))?;
            f.read_to_end(&mut buf)?;
            pos += buf.len() as u64;
            print!("{}", String::from_utf8_lossy(&buf));
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_returns_the_last_lines_only() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.log");
        fs::write(&p, "1\n2\n3\n4\n").unwrap();
        assert_eq!(tail_lines(&p, 2), "3\n4");
        assert_eq!(tail_lines(&p, 99), "1\n2\n3\n4");
        assert_eq!(tail_lines(&d.path().join("missing.log"), 3), "");
    }

    #[test]
    fn only_numbered_workers_of_that_exact_domain_are_matched() {
        let d = tempfile::tempdir().unwrap();
        let sup = Supervisor::new(d.path());
        fs::create_dir_all(d.path().join("run")).unwrap();
        for name in [
            "php-a.test-1",
            "php-a.test-2",
            "php-a.test-x",
            "php-b.test-1",
        ] {
            let s = Svc {
                name: name.into(),
                pid: 1,
                exe: "x".into(),
                port: Some(9000),
                started: 0,
            };
            fs::write(sup.state_path(name), serde_json::to_string(&s).unwrap()).unwrap();
        }
        let got: Vec<String> = project_workers(&sup, "a.test")
            .unwrap()
            .into_iter()
            .map(|(s, _)| s.name)
            .collect();
        assert_eq!(got, ["php-a.test-1", "php-a.test-2"]);
    }

    #[test]
    fn free_ports_skip_claimed_ones() {
        let claimed: HashSet<u16> = [9000, 9001].into();
        let p = free_ports(2, &claimed).unwrap();
        assert!(p.iter().all(|x| !claimed.contains(x)));
        assert_eq!(p.len(), 2);
    }
}
