//! `litenv up | down | restart | ps | logs`: wires the supervisor (`proc`) and the generated
//! config (`webconf`) into commands.
//!
//! Services: one shared `nginx`, and per project a pool of `php-<domain>-<n>` php-cgi processes.

use crate::error::coded;
use crate::proc::{self, Supervisor, Svc};
use crate::{config, db, hosts, install, paths, services, share, tls, webconf};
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

/// `nginx -s <signal>` for the generated config.
fn signal_cmd(exe: &Path, home: &Path, signal: &str) -> Command {
    let mut c = webconf::nginx_cmd(exe, home);
    c.args(["-s", signal]);
    c
}

fn nginx_signal(exe: &Path, home: &Path, signal: &str) -> Result<()> {
    let out = signal_cmd(exe, home, signal)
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

/// Makes a running nginx read its config again.
pub(crate) fn reload_nginx(home: &Path, sup: &Supervisor) -> Result<()> {
    match sup.running(NGINX)? {
        Some(svc) => nginx_signal(Path::new(&svc.exe), home, "reload"),
        None => Ok(()),
    }
}

/// Is any php worker of this site alive?
pub(crate) fn site_up(sup: &Supervisor, domain: &str) -> Result<bool> {
    Ok(project_workers(sup, domain)?.iter().any(|(_, up)| *up))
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
    // Our running nginx already holds 443 if its config says so. Otherwise only a bind test counts:
    // a program on 0.0.0.0:443 does not stop us from taking 127.0.0.1:443.
    let ours = sup.running(NGINX).ok().flatten().is_some()
        && webconf::https_port(home) == Some(HTTPS_PORT);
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

/// `running`, `partial` (something the site needs has stopped) or `stopped`, with the project's services.
pub fn site_state(
    home: &Path,
    sup: &Supervisor,
    domain: &str,
    dir: &Path,
) -> Result<(&'static str, Vec<Value>)> {
    let vhost = webconf::nginx_prefix(home)
        .join("sites")
        .join(format!("{domain}.conf"));
    // The same domain may be up for another folder.
    if !webconf::project_of(&vhost).is_some_and(|p| paths::same(&p, dir)) {
        return Ok(("stopped", Vec::new()));
    }
    let workers = project_workers(sup, domain)?;
    let any = workers.iter().any(|(_, up)| *up);
    let own: Vec<(Svc, bool)> = workers
        .into_iter()
        .chain(services::project_processes(sup, domain)?)
        .collect();
    let state = if !any {
        "stopped"
    } else if own.iter().all(|(_, up)| *up) && sup.running(NGINX)?.is_some() {
        "running"
    } else {
        "partial"
    };
    let list = own
        .iter()
        .map(|(s, up)| json!({ "name": s.name, "port": s.port, "running": up }))
        .collect();
    Ok((state, list))
}

// ---------- up ----------

/// The project of the current folder.
fn up_impl(link: bool) -> Result<(Value, String)> {
    let path = config::find_file().ok_or_else(|| {
        crate::error::Coded::new(
            crate::error::NO_PROJECT,
            format!("no {} found; run `litenv init` first", config::FILE_NAME),
        )
    })?;
    up_file(&path, link)
}

/// Starts the project whose litenv.toml is `path`. The caller holds the lock.
pub(crate) fn up_file(path: &Path, link: bool) -> Result<(Value, String)> {
    let project = config::load(path)?;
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
    let sites = webconf::nginx_prefix(&home).join("sites");
    if let Some(other) = taken_by(&sup, &sites, &domain, &dir)? {
        bail!(
            "{domain} is already served from {}. Give this project another `domain` in litenv.toml, or run `litenv down` in that folder first",
            other.display()
        );
    }
    // A config from an earlier run says nothing about the nginx we are about to start.
    if sup.running(NGINX)?.is_none() {
        let _ = fs::remove_file(webconf::nginx_prefix(&home).join("nginx.conf"));
    }
    // nginx only needs port 80 when we have to start it; checked first so the message is ours, not nginx's.
    clear_orphan_nginx(&home, &sup)?;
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

    if let Some(why) = webconf::php_problem(&php_dir, &tls::system32("")) {
        bail!("{why}");
    }
    if let Err(e) = webconf::ensure_ca_bundle(&home) {
        eprintln!("warning: no CA bundle ({e:#}); HTTPS calls made by PHP will fail");
    }
    let processes = services::plan(&dir, &services::parse(&project.processes)?)?;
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
    let redis = if services::wants_redis(&project) {
        Some(services::start_redis(&home, &sup)?)
    } else {
        None
    };
    // Before php.ini: it lists the CA, which this creates on first use.
    let leaf = https_leaf(&home, &sup, &domain);
    let ini = webconf::write_php_ini(&home, &php_dir, &php_ver, Some(&project))?;
    drop_dead_sites(&sup, &sites, Some(&domain))?;

    // Reuse the pool only if every worker is running and the count is right; otherwise rebuild it.
    let existing = project_workers(&sup, &domain)?;
    // A pool of another PHP version must not survive `litenv use php`.
    let reuse = existing.len() == workers
        && existing
            .iter()
            .all(|(s, up)| *up && Path::new(&s.exe) == php_cgi && s.started >= ini.modified);
    let ports: Vec<u16> = if reuse {
        let p: Vec<u16> = existing.iter().filter_map(|(s, _)| s.port).collect();
        if p.len() != workers {
            bail!("saved state of the php workers has no port; run `litenv down` first");
        }
        p
    } else {
        // Also the ports of crashed workers: the vhost of their site still sends requests there.
        let own: HashSet<&str> = existing.iter().map(|(s, _)| s.name.as_str()).collect();
        let claimed: HashSet<u16> = sup
            .list()?
            .iter()
            .filter(|(s, up)| *up || !own.contains(s.name.as_str()))
            .filter_map(|(s, _)| s.port)
            .collect();
        free_ports(workers, &claimed)?
    };

    // Config first, validated before anything is started or reloaded.
    let site = webconf::Site {
        domain: &domain,
        project: &dir,
        docroot: &docroot,
        php_ports: &ports,
        listen_port: HTTP_PORT,
        nginx_dir: &nginx_dir,
        tls: leaf.as_ref().ok().map(|l| (HTTPS_PORT, l)),
    };
    let (_, vhost) = webconf::write_nginx(&home, &nginx_dir, &site)?;
    share::restore(&home, &sup, &domain, &vhost)?;
    if let Err(e) = webconf::nginx_test(&nginx_exe, &home) {
        // A bad vhost left in sites/ would break nginx for every other project.
        let _ = fs::remove_file(vhost);
        return Err(e);
    }
    for old in other_domains(&sites, &dir, &domain) {
        stop_site(&sup, &sites, &old, Duration::from_secs(1))?;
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
            let args = webconf::NGINX_ARGS.map(String::from);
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

    if let Err(e) = crate::projects::remember(&home, &dir) {
        eprintln!("warning: could not add this project to the list ({e:#})");
    }
    let running = services::start_processes(&sup, &dir, &domain, &processes)?;
    let trusted = leaf.is_ok()
        && tls::load_ca(&home)
            .and_then(|ca| ca.map_or(Ok(false), |ca| tls::is_trusted(&ca.name)))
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
        "redis": redis.as_ref().map(|(svc, _)| json!({
            "host": "127.0.0.1", "port": services::REDIS_PORT, "pid": svc.pid,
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
    if redis.is_some() {
        human.push_str(&format!(
            "\n  redis: 127.0.0.1:{} (no password)",
            services::REDIS_PORT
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
    let _lock = proc::lock(&paths::home()?)?;
    print_up(link, json)
}

fn print_up(link: bool, json: bool) -> Result<()> {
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

/// Domains this project was started under before `domain` in its litenv.toml was changed.
fn other_domains(sites: &Path, project: &Path, current: &str) -> Vec<String> {
    site_files(sites)
        .iter()
        .filter(|f| webconf::project_of(f).is_some_and(|p| paths::same(&p, project)))
        .filter_map(|f| Some(f.file_stem()?.to_str()?.to_string()))
        .filter(|d| !d.eq_ignore_ascii_case(current))
        .collect()
}

/// The other project that is serving `domain` right now, if there is one.
fn taken_by(
    sup: &Supervisor,
    sites: &Path,
    domain: &str,
    project: &Path,
) -> Result<Option<PathBuf>> {
    let owner = webconf::project_of(&sites.join(format!("{domain}.conf")))
        .filter(|p| !paths::same(p, project) && p.join(config::FILE_NAME).is_file());
    let up = project_workers(sup, domain)?.iter().any(|(_, up)| *up);
    Ok(owner.filter(|_| up))
}

/// Removes the vhosts of sites whose workers are all gone, which is every site after a restart of the PC.
/// Left in place, such a site would be answered by whichever project gets its old ports, and `down` would
/// think that it still needs nginx and the database.
fn drop_dead_sites(sup: &Supervisor, sites: &Path, keep: Option<&str>) -> Result<()> {
    for file in site_files(sites) {
        let Some(domain) = file.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if keep.is_some_and(|k| k.eq_ignore_ascii_case(domain)) {
            continue;
        }
        let workers = project_workers(sup, domain)?;
        if workers.iter().any(|(_, up)| *up) {
            continue;
        }
        for (s, _) in workers {
            sup.stop(&s.name, None, Duration::ZERO)?;
        }
        share::stop_tunnel(&paths::home()?, sup, domain)?;
        let _ = fs::remove_file(&file);
    }
    Ok(())
}

/// When nginx's main process is killed, its worker lives on and keeps port 80. Only an nginx that runs
/// from this home is ended.
fn clear_orphan_nginx(home: &Path, sup: &Supervisor) -> Result<()> {
    if sup.running(NGINX)?.is_none()
        && port_busy(HTTP_PORT)
        && let Some((pid, _)) = crate::doctor::port_holder(HTTP_PORT)
        && proc::end_if_from(pid, &home.join("bin").join(NGINX))
    {
        eprintln!("ended an nginx worker that was left behind (PID {pid})");
        // Windows frees the port a moment after the process is gone.
        for _ in 0..50 {
            if !port_busy(HTTP_PORT) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

/// Stops the processes and workers of one domain and removes its vhost. Returns what was stopped.
fn stop_site(sup: &Supervisor, sites: &Path, domain: &str, grace: Duration) -> Result<Vec<String>> {
    let mut stopped = services::stop_processes(sup, Some(domain))?;
    for (s, _) in project_workers(sup, domain)? {
        if sup.stop(&s.name, None, grace)? {
            stopped.push(s.name);
        }
    }
    let _ = fs::remove_file(sites.join(format!("{domain}.conf")));
    // A public address must not outlive its site.
    if share::stop_tunnel(&paths::home()?, sup, domain)? {
        stopped.push(share::service_name(domain));
    }
    Ok(stopped)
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
        for domain in share::shared(&sup)? {
            if share::stop_tunnel(&home, &sup, &domain)? {
                stopped.push(share::service_name(&domain));
            }
        }
        for f in site_files(&sites) {
            let _ = fs::remove_file(f);
        }
    } else {
        let project = config::load_current()?;
        let file = config::find_file().context("project folder")?;
        let dir = file.parent().context("project folder")?;
        for old in other_domains(&sites, dir, &project.domain) {
            stopped.extend(stop_site(&sup, &sites, &old, grace)?);
        }
        // Another project may be using this domain; its site is not ours to stop.
        if taken_by(&sup, &sites, &project.domain, dir)?.is_none() {
            stopped.extend(stop_site(&sup, &sites, &project.domain, grace)?);
        }
        domain = Some(project.domain);
    }

    drop_dead_sites(&sup, &sites, None)?;
    clear_orphan_nginx(&home, &sup)?;
    let nginx = match sup.running(NGINX)? {
        None => "not running",
        Some(svc) => {
            let exe = PathBuf::from(&svc.exe);
            if site_files(&sites).is_empty() {
                sup.stop(
                    NGINX,
                    Some(signal_cmd(&exe, &home, "quit")),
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
        if services::stop_redis(&sup)? {
            stopped.push(services::REDIS.to_string());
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
    let _lock = proc::lock(&paths::home()?)?;
    down_impl(true, false).map(|_| ())
}

pub fn down(all: bool, unlink: bool, json: bool) -> Result<()> {
    let _lock = proc::lock(&paths::home()?)?;
    let (v, human) = down_impl(all, unlink)?;
    println!("{}", if json { v.to_string() } else { human });
    Ok(())
}

pub fn restart(link: bool, json: bool) -> Result<()> {
    let _lock = proc::lock(&paths::home()?)?;
    down_impl(false, false)?;
    print_up(link, json)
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
    fn a_changed_domain_is_found_by_its_project_folder() {
        let d = tempfile::tempdir().unwrap();
        let site = |domain: &str, dir: &str| {
            let text = format!(
                "# x\n{}\nserver {{}}\n",
                webconf::project_line(Path::new(dir))
            );
            fs::write(d.path().join(format!("{domain}.conf")), text).unwrap();
        };
        site("old.test", r"D:\www\app");
        site("new.test", r"D:\www\app");
        site("other.test", r"D:\www\app2");
        let got = other_domains(d.path(), Path::new(r"D:\www\app"), "new.test");
        assert_eq!(got, ["old.test"]);
    }

    /// A home with one saved php worker: alive (this test process) or not.
    fn worker(home: &Path, domain: &str, up: bool) {
        let me = std::env::current_exe().unwrap();
        let sup = Supervisor::new(home);
        fs::create_dir_all(home.join("run")).unwrap();
        let s = Svc {
            name: worker_name(domain, 1),
            pid: if up { std::process::id() } else { u32::MAX - 1 },
            exe: me.to_string_lossy().into_owned(),
            port: Some(9000),
            started: proc::created(std::process::id()).unwrap(),
        };
        fs::write(sup.state_path(&s.name), serde_json::to_string(&s).unwrap()).unwrap();
    }

    fn vhost(sites: &Path, domain: &str, project: &Path) {
        fs::create_dir_all(sites).unwrap();
        fs::write(
            sites.join(format!("{domain}.conf")),
            webconf::project_line(project),
        )
        .unwrap();
    }

    #[test]
    fn sites_without_workers_are_dropped() {
        let d = tempfile::tempdir().unwrap();
        let sites = d.path().join("sites");
        for (domain, up) in [
            ("live.test", true),
            ("dead.test", false),
            ("me.test", false),
        ] {
            worker(d.path(), domain, up);
            vhost(&sites, domain, d.path());
        }
        let sup = Supervisor::new(d.path());
        drop_dead_sites(&sup, &sites, Some("me.test")).unwrap();
        let left = |n: &str| sites.join(format!("{n}.conf")).exists();
        assert!(left("live.test") && left("me.test") && !left("dead.test"));
        assert!(project_workers(&sup, "dead.test").unwrap().is_empty());
        assert_eq!(project_workers(&sup, "live.test").unwrap().len(), 1);
    }

    #[test]
    fn a_domain_belongs_to_the_project_that_is_up() {
        let d = tempfile::tempdir().unwrap();
        let sites = d.path().join("sites");
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for p in [&a, &b] {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join(config::FILE_NAME), "").unwrap();
        }
        vhost(&sites, "x.test", &a);
        let sup = Supervisor::new(d.path());
        let taken = |p: &Path| taken_by(&sup, &sites, "x.test", p).unwrap().is_some();
        assert!(!taken(&b), "a is not running");
        worker(d.path(), "x.test", true);
        assert!(taken(&b) && !taken(&a));
        let shouting = a.to_string_lossy().to_uppercase();
        assert!(!taken(Path::new(&shouting)));
        fs::remove_dir_all(&a).unwrap();
        assert!(!taken(&b), "a was moved or deleted");
    }

    #[test]
    fn free_ports_skip_claimed_ones() {
        let claimed: HashSet<u16> = [9000, 9001].into();
        let p = free_ports(2, &claimed).unwrap();
        assert!(p.iter().all(|x| !claimed.contains(x)));
        assert_eq!(p.len(), 2);
    }
}
