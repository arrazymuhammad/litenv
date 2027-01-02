//! `litenv up | down | restart | ps | logs`: wires the supervisor (`proc`) and the generated
//! config (`webconf`) into commands.
//!
//! Services: one shared `nginx`, and per project a pool of `php-<domain>-<n>` php-cgi processes.

use crate::error::coded;
use crate::proc::{self, Supervisor, Svc};
use crate::web::{self, Server};
use crate::{config, db, dotenv, hosts, install, paths, services, share, tls, watch, webconf};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;
const PORT_FROM: u16 = 9000;
const PORT_TO: u16 = 9199;
/// Where an IDE waits for Xdebug. A php-cgi worker there would get the debugger's connections.
const XDEBUG_PORT: u16 = 9003;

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
            s.name == services::app_service(domain)
                || s.name
                    .strip_prefix(&prefix)
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect())
}

/// Why LitEnv cannot listen on `port` here: what is wrong and what fixes it, or None when it can.
/// Ports below 1024 are reserved on Linux until the system is told otherwise, and Debian and Ubuntu start
/// their web server packages as soon as they are installed.
#[cfg(unix)]
pub(crate) fn linux_port_problem(port: u16) -> Option<(String, String)> {
    const ALLOW: &str = "echo net.ipv4.ip_unprivileged_port_start=80 | sudo tee /etc/sysctl.d/50-litenv.conf && sudo sysctl --system";
    let taken = proc::wait_port(port, Duration::from_millis(250));
    let denied = TcpListener::bind(("127.0.0.1", port))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    // The services the packages start, which are what usually holds the port.
    let packaged = match port {
        80 | 443 => Some("nginx apache2"),
        3306 => Some("mariadb mysql"),
        5432 => Some("postgresql"),
        6379 => Some("redis-server"),
        _ => None,
    };
    let free_it = packaged.map(|names| {
        format!("sudo systemctl disable --now {names} (those that are installed; `sudo ss -ltnp` names the owner)")
    });
    match (taken, denied) {
        (true, denied) => {
            let mut fix = free_it.unwrap_or_else(|| {
                format!("stop the program on port {port} (`sudo ss -ltnp` names it)")
            });
            if denied {
                fix = format!("{fix}, then: {ALLOW}");
            }
            Some((format!("another program listens on port {port}"), fix))
        }
        (false, true) => Some((
            format!("Linux does not let a normal user listen on port {port}"),
            ALLOW.to_string(),
        )),
        (false, false) => None,
    }
}

/// Something is listening on, or has bound, 127.0.0.1:`port`.
pub(crate) fn port_busy(port: u16) -> bool {
    proc::wait_port(port, Duration::from_millis(250))
        || TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// Where ports for `[app]` programs are picked from.
const APP_PORT_FROM: u16 = 3100;
const APP_PORT_TO: u16 = 3499;

/// The address a program listens on, if it does yet. `localhost` is `::1` first for Node.
fn listening_on(port: u16) -> Option<SocketAddr> {
    [
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .into_iter()
    .find(|a| TcpStream::connect_timeout(a, Duration::from_millis(250)).is_ok())
}

/// A port for the app: the one litenv.toml names, else the one it had, else a free one.
fn app_port(sup: &Supervisor, domain: &str, fixed: Option<u16>, had: Option<u16>) -> Result<u16> {
    let free = |p: u16| !port_busy(p) && listening_on(p).is_none();
    if let Some(port) = fixed {
        if !free(port) {
            coded!(
                PORT_IN_USE,
                "port {port} (`[app] port` in litenv.toml) is already in use. Stop that program, or remove the line and LitEnv picks a free port"
            );
        }
        return Ok(port);
    }
    let own = services::app_service(domain);
    let claimed: HashSet<u16> = sup
        .list()?
        .iter()
        .filter(|(s, _)| s.name != own)
        .filter_map(|(s, _)| s.port)
        .collect();
    had.into_iter()
        .chain(APP_PORT_FROM..=APP_PORT_TO)
        .find(|p| !claimed.contains(p) && free(*p))
        .with_context(|| format!("no free port between {APP_PORT_FROM} and {APP_PORT_TO}"))
}

/// A started `[app]` program.
struct App {
    svc: Svc,
    command: String,
    port: u16,
    address: SocketAddr,
    listening: bool,
}

/// (Re)starts the program and waits for its port. One that exits is an error; one that is merely slow is
/// left running, and the site answers 502 until it listens.
fn start_app(
    sup: &Supervisor,
    dir: &Path,
    domain: &str,
    cfg: &config::AppCfg,
    limit: Duration,
) -> Result<App> {
    let name = services::app_service(domain);
    // Found before the old one is stopped, so that a typo leaves the site running.
    services::plan_app(dir, cfg, cfg.port.unwrap_or(APP_PORT_FROM))?;
    let had = sup
        .list()?
        .iter()
        .find(|(s, _)| s.name == name)
        .and_then(|(s, _)| s.port);
    services::stop_tree(sup, &name, Duration::from_secs(3))?;
    let port = app_port(sup, domain, cfg.port, had)?;
    let (plan, command) = services::plan_app(dir, cfg, port)?;
    let svc = services::start_app(sup, dir, domain, &plan, port)?;
    let end = std::time::Instant::now() + limit;
    let found = loop {
        if let Some(address) = listening_on(port) {
            break Some(address);
        }
        if sup.running(&name)?.is_none() {
            let log = tail_lines(&sup.log_path(&name), 15);
            let _ = sup.stop(&name, None, Duration::ZERO);
            bail!(
                "`{command}` stopped before it listened on port {port}. Log {}:\n{log}",
                sup.log_path(&name).display()
            );
        }
        if std::time::Instant::now() >= end {
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    Ok(App {
        svc,
        command,
        port,
        address: found.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], port))),
        listening: found.is_some(),
    })
}

/// `n` ports from the php range that nobody uses and no other LitEnv service has claimed.
fn free_ports(n: usize, claimed: &HashSet<u16>) -> Result<Vec<u16>> {
    pick_ports(n, claimed, port_busy)
}

fn pick_ports(n: usize, claimed: &HashSet<u16>, busy: impl Fn(u16) -> bool) -> Result<Vec<u16>> {
    let ports: Vec<u16> = (PORT_FROM..=PORT_TO)
        .filter(|p| *p != XDEBUG_PORT && !claimed.contains(p) && !busy(*p))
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

/// Makes the running web server read its config again.
pub(crate) fn reload_server(home: &Path, sup: &Supervisor) -> Result<()> {
    match web::running(sup)? {
        Some((server, svc)) => server.reload(home, &svc),
        None => Ok(()),
    }
}

/// Is any php worker of this site alive?
pub(crate) fn site_up(sup: &Supervisor, domain: &str) -> Result<bool> {
    Ok(project_workers(sup, domain)?.iter().any(|(_, up)| *up))
}

/// True once the web server on 127.0.0.1:80 answers for `domain` from the config we just wrote. `nginx -s reload`
/// returns before the new workers take over, and until then a request for a new domain is served by the
/// old config's default site (seen in testing: beta.test answered by alpha's PHP).
fn wait_site_live(domain: &str, stamp: &str, limit: Duration) -> bool {
    use std::io::Write;
    let want = format!("litenv-site {domain} {stamp}");
    let end = std::time::Instant::now() + limit;
    loop {
        let addr = SocketAddr::from(([127, 0, 0, 1], HTTP_PORT));
        if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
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

/// An error as one log line.
pub(crate) fn one_line(e: &anyhow::Error) -> String {
    format!("{e:#}").replace(['\r', '\n'], " ")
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
    // Our running server already holds 443 if its config says so. Otherwise only a bind test counts:
    // a program on 0.0.0.0:443 does not stop us from taking 127.0.0.1:443.
    let ours = sup.running(Server::Nginx.name()).ok().flatten().is_some()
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
    let vhost = web::vhost(home, domain);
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
    let server = web::running(sup)?.is_some()
        && (!web::backend_file(home, domain).is_file()
            || sup.running(Server::Apache.name())?.is_some());
    // Dead while the web server still has the site: it stopped on its own, `down` would have removed it.
    let state = if !any && (own.is_empty() || !server) {
        "stopped"
    } else if own.iter().all(|(_, up)| *up) && server {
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

/// Starts a web server, or has the running one read its config again. `port` is one it must answer on.
fn run_server(
    server: Server,
    home: &Path,
    sup: &Supervisor,
    exe: &Path,
    port: u16,
) -> Result<(Svc, &'static str)> {
    let log = home
        .join("logs")
        .join(format!("{}-error.log", server.name()));
    let running = sup.running(server.name())?;
    let action = if running.is_some() {
        "reloaded"
    } else {
        "started"
    };
    let svc = match running {
        Some(svc) => {
            server.reload(home, &svc)?;
            svc
        }
        None => server.start(home, sup, exe, port)?,
    };
    if !proc::wait_port(port, Duration::from_secs(10)) {
        let text = tail_lines(&log, 10);
        if action == "started" {
            let _ = sup.stop(server.name(), None, Duration::from_secs(1));
        }
        bail!(
            "{} did not start listening on port {port}. {}:\n{text}",
            server.name(),
            log.display()
        );
    }
    Ok((svc, action))
}

/// The HTTP and HTTPS port Apache serves `domain` on: the ones it has while Apache holds them,
/// else two that nobody has claimed.
fn backend_ports(home: &Path, sup: &Supervisor, domain: &str, php: &[u16]) -> Result<(u16, u16)> {
    let others: HashSet<u16> = sup
        .list()?
        .iter()
        .filter(|(s, _)| s.name != Server::Apache.name())
        .filter_map(|(s, _)| s.port)
        .chain(web::backend_ports(home, Some(domain)))
        .chain(php.iter().copied())
        .collect();
    if sup.running(Server::Apache.name())?.is_some()
        && let [http, https] = web::ports_of(home, domain)[..]
        && !others.contains(&http)
        && !others.contains(&https)
    {
        return Ok((http, https));
    }
    let free = free_ports(2, &others)?;
    Ok((free[0], free[1]))
}

fn retire_old_apache(home: &Path, sup: &Supervisor) -> Result<()> {
    if web::retire_front_apache(home, sup)? {
        eprintln!(
            "stopped the Apache an earlier LitEnv had on port 80; run `litenv up` again in the projects that use it"
        );
        for file in web::site_files(home) {
            let _ = fs::remove_file(file);
        }
    }
    Ok(())
}

/// The database a project with `[db]` works with.
fn own_database(project: &config::Project) -> Option<(&'static str, String)> {
    let engine = db::Engine::from_name(&project.db.as_ref()?.engine)?;
    Some((engine.name(), crate::dbcmd::name_for_project(&project.name)))
}

/// Refuses a project whose domain or database name is another project's.
fn check_claims(home: &Path, project: &config::Project, dir: &Path) -> Result<()> {
    crate::projects::check_domain_free(home, &project.domain, dir)?;
    if let Some((engine, database)) = own_database(project) {
        crate::projects::check_database_free(home, engine, &database, dir)?;
    }
    // What the app really opens: a copied project keeps the original's .env.
    for named in dotenv::named(dir, &project.root) {
        for engine in named.engines {
            crate::projects::check_named_database_free(
                home,
                engine.name(),
                &named.database,
                dir,
                named.file,
            )?;
        }
    }
    Ok(())
}

/// Records the domain and databases as this project's.
fn claim_all(home: &Path, project: &config::Project, dir: &Path) -> Result<()> {
    crate::projects::claim_domain(home, &project.domain, dir)?;
    let own = own_database(project);
    if let Some((engine, database)) = &own {
        crate::projects::claim_database(home, engine, database, dir)?;
    }
    for named in dotenv::named(dir, &project.root) {
        // Nobody's: see `check_named_database_free`.
        if named.database.eq_ignore_ascii_case(dotenv::PLACEHOLDER) {
            continue;
        }
        let engine = named
            .engines
            .iter()
            .find(|e| own.as_ref().is_some_and(|(o, _)| *o == e.name()))
            .unwrap_or(&named.engines[0]);
        crate::projects::claim_database(home, engine.name(), &named.database, dir)?;
    }
    Ok(())
}

/// Asked before a restart takes the site down, so that a refusal leaves it running.
fn check_claims_here() -> Result<()> {
    let Some(file) = config::find_file() else {
        return Ok(());
    };
    let dir = file.parent().context("project folder")?;
    check_claims(&paths::home()?, &config::load(&file)?, dir)
}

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
    let installed = install_missing(&project)?;
    let dir = path.parent().context("project folder")?.to_path_buf();
    let domain = project.domain.clone();
    let home = paths::home()?;
    let sup = Supervisor::new(&home);

    // An app serves itself; there is no web root to check.
    let docroot = match &project.app {
        Some(_) => dir.clone(),
        None => webconf::docroot(&dir, &project.root)?,
    };
    if !docroot.is_dir() {
        bail!(
            "web root {} does not exist; fix `root` in litenv.toml (current: \"{}\")",
            docroot.display(),
            project.root
        );
    }
    if let Some(other) = taken_by(&sup, &home, &domain, &dir)? {
        bail!("{}", taken_message(&domain, &other));
    }
    check_claims(&home, &project, &dir)?;
    let server = web::wanted(&project)?;
    retire_old_apache(&home, &sup)?;
    // A config from an earlier run says nothing about the server we are about to start.
    if sup.running(Server::Nginx.name())?.is_none() {
        let _ = fs::remove_file(webconf::nginx_prefix(&home).join("nginx.conf"));
    }
    // Port 80 is only needed when we have to start the server; checked first so the message is ours.
    clear_orphan_server(&home, &sup)?;
    #[cfg(unix)]
    if sup.running(Server::Nginx.name())?.is_none()
        && let Some((what, fix)) = linux_port_problem(HTTP_PORT)
    {
        coded!(PORT_IN_USE, "{what}. Fix: {fix}");
    }
    if sup.running(Server::Nginx.name())?.is_none() && port_busy(HTTP_PORT) {
        let who = crate::doctor::port_holder(HTTP_PORT)
            .map_or("another program".to_string(), |(pid, name)| {
                format!("{name} (PID {pid})")
            });
        coded!(
            PORT_IN_USE,
            "port {HTTP_PORT} is already in use by {who}, so nginx cannot start. \
             Stop it (Laragon, IIS, another web server?) and run `litenv up` again; `litenv doctor` lists every port"
        );
    }

    let workers = match &project.app {
        Some(_) => 0,
        None => project.php.as_ref().map_or(Ok(1), |p| p.worker_count())?,
    };
    let php = match &project.app {
        Some(_) => None,
        None => Some(tool(
            "php",
            project.php.as_ref().map(|p| p.version.as_str()),
        )?),
    };
    let (nginx_ver, nginx_dir) = tool(Server::Nginx.name(), None)?;
    let apache = match server {
        Server::Apache => Some(tool(server.name(), None)?),
        Server::Nginx => None,
    };
    let php_cgi = php.as_ref().map(|(_, dir)| dir.join(paths::exe("php-cgi")));
    let nginx_exe = Server::Nginx.exe(&nginx_dir);
    let apache_exe = apache.as_ref().map(|(_, dir)| Server::Apache.exe(dir));
    for exe in php_cgi.iter().chain([&nginx_exe]).chain(&apache_exe) {
        if !exe.is_file() {
            bail!("{} is missing; reinstall that tool", exe.display());
        }
    }

    if let Some((_, php_dir)) = &php {
        if let Some(why) = webconf::php_problem(php_dir, &tls::system32("")) {
            bail!("{why}");
        }
        // Elsewhere the distribution's PHP uses the system's certificates.
        if cfg!(windows)
            && let Err(e) = webconf::ensure_ca_bundle(&home)
        {
            eprintln!("warning: no CA bundle ({e:#}); HTTPS calls made by PHP will fail");
        }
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
    let meili = if services::wants_meili(&project) {
        Some(services::start_meili(&home, &sup)?)
    } else {
        None
    };
    // Before php.ini: it lists the CA, which this creates on first use.
    let leaf = https_leaf(&home, &sup, &domain);
    let ini = match &php {
        Some((version, php_dir)) => Some(webconf::write_php_ini(
            &home,
            php_dir,
            version,
            Some(&ini_project(&project, server)),
        )?),
        None => None,
    };
    drop_dead_sites(&sup, &home, Some(&domain))?;

    // Reuse the pool only if every worker is running and the count is right; otherwise rebuild it.
    let existing = project_workers(&sup, &domain)?;
    // A pool of another PHP version must not survive `litenv use php`.
    let reuse = project.app.is_none()
        && existing.len() == workers
        && existing.iter().all(|(s, up)| {
            *up && php_cgi.as_deref() == Some(Path::new(&s.exe))
                && ini.as_ref().is_some_and(|i| s.started >= i.modified)
        });
    let app = match &project.app {
        Some(cfg) => {
            // A PHP pool from before the project became an app.
            for (s, _) in &existing {
                if s.name != services::app_service(&domain) {
                    sup.stop(&s.name, None, Duration::from_secs(1))?;
                }
            }
            Some(start_app(
                &sup,
                &dir,
                &domain,
                cfg,
                Duration::from_secs(60),
            )?)
        }
        None => None,
    };
    let ports: Vec<u16> = if let Some(app) = &app {
        vec![app.port]
    } else if reuse {
        let p: Vec<u16> = existing.iter().filter_map(|(s, _)| s.port).collect();
        if p.len() != workers {
            bail!("saved state of the php workers has no port; run `litenv down` first");
        }
        p
    } else {
        // Also the ports of crashed workers: the vhost of their site still sends requests there.
        // The same goes for Apache's sites, whether it is running or not.
        let own: HashSet<&str> = existing.iter().map(|(s, _)| s.name.as_str()).collect();
        let claimed: HashSet<u16> = sup
            .list()?
            .iter()
            .filter(|(s, up)| *up || !own.contains(s.name.as_str()))
            .filter_map(|(s, _)| s.port)
            .chain(web::backend_ports(&home, None))
            .collect();
        free_ports(workers, &claimed)?
    };

    let backend = match &apache {
        Some(_) => Some(backend_ports(&home, &sup, &domain, &ports)?),
        None => None,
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
        app: app.as_ref().map(|a| a.address),
        backend,
    };
    if let (Some((_, apache_dir)), Some(exe), Some((http, https))) = (&apache, &apache_exe, backend)
    {
        let inner = webconf::Site {
            listen_port: http,
            tls: leaf.as_ref().ok().map(|l| (https, l)),
            backend: None,
            ..site
        };
        let file = Server::Apache.write(&home, apache_dir, &inner)?;
        if let Err(e) = Server::Apache.test(exe, &home) {
            let _ = fs::remove_file(file);
            return Err(e);
        }
    }
    share::drop_foreign(&home, &sup, &domain, &dir)?;
    let vhost = Server::Nginx.write(&home, &nginx_dir, &site)?;
    share::restore(&home, &sup, &domain, &vhost)?;
    if let Err(e) = Server::Nginx.test(&nginx_exe, &home) {
        // A bad vhost left in sites/ would break the server for every other project.
        web::remove_site(&home, &domain);
        return Err(e);
    }
    for old in other_domains(&home, &dir, &domain) {
        stop_site(&sup, &home, &old, Duration::from_secs(1))?;
    }

    let mut started: Vec<Svc> = Vec::new();
    if let Some(app) = &app {
        started.push(app.svc.clone());
    } else if reuse {
        started.extend(existing.into_iter().map(|(s, _)| s));
    } else {
        for (s, _) in &existing {
            services::stop_tree(&sup, &s.name, Duration::from_secs(1))?;
        }
        let ini = ini.as_ref().context("php.ini")?;
        let php_cgi = php_cgi.as_ref().context("php-cgi")?;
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
                php_cgi,
                &args_for(*port),
                &dir,
                Some(*port),
                &[("PHP_FCGI_MAX_REQUESTS", "0")],
            );
            let kept = r.and_then(|s| {
                sup.keep_alive(
                    &s.name,
                    php_cgi,
                    &args_for(*port),
                    &dir,
                    Some(*port),
                    &[("PHP_FCGI_MAX_REQUESTS", "0")],
                )?;
                Ok(s)
            });
            match kept {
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

    // Apache first: nginx passes requests on as soon as it has read its config.
    let inner = match (&apache_exe, backend) {
        (Some(exe), Some((http, _))) => {
            let run = run_server(Server::Apache, &home, &sup, exe, http);
            if run.is_err() {
                stop_all(&sup, &started);
                web::remove_site(&home, &domain);
            }
            Some(run?)
        }
        _ => {
            // The project may have used Apache until now.
            let old = web::backend_file(&home, &domain);
            if old.is_file() {
                let _ = fs::remove_file(old);
            }
            None
        }
    };
    let run = run_server(Server::Nginx, &home, &sup, &nginx_exe, HTTP_PORT);
    if run.is_err() {
        stop_all(&sup, &started);
    }
    let front = run?;
    // After nginx no longer points at it.
    if inner.is_none() {
        web::settle_apache(&home, &sup)?;
    }
    let log = home
        .join("logs")
        .join(format!("{}-error.log", server.name()));

    if !wait_site_live(&domain, &webconf::stamp(&ports), Duration::from_secs(8)) {
        let text = tail_lines(&log, 10);
        bail!(
            "{} is running but does not serve {domain} yet. {}:\n{text}",
            server.name(),
            log.display()
        );
    }

    let hosts_state = if !link {
        "skipped (--no-hosts)".to_string()
    } else {
        match hosts::ensure(true, &domain) {
            Ok(true) => "linked".to_string(),
            Ok(false) => "already linked".to_string(),
            Err(e) => {
                format!("not linked ({e:#}); try `litenv link`, or use the IP with a Host header")
            }
        }
    };

    if let Err(e) = crate::projects::remember(&home, &dir) {
        eprintln!("warning: could not add this project to the list ({e:#})");
    }
    claim_all(&home, &project, &dir)?;
    let running = services::start_processes(&sup, &dir, &domain, &processes)?;
    // The site works without it, so a failure is only said.
    if let Err(e) = watch::ensure(&sup) {
        eprintln!("warning: stopped programs will not be restarted ({e:#})");
    }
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
    #[allow(unused_mut)]
    let mut warnings: Vec<String> = Vec::new();
    #[cfg(unix)]
    if let Some((version, php_dir)) = &php
        && let Some(m) = crate::system_tools::project_missing(&project, &dir, php_dir, version)
    {
        warnings.push(format!(
            "{}, then `litenv down` and `litenv up`",
            m.message()
        ));
    }
    let value = json!({
        "ok": true,
        "project": project.name,
        "domain": domain,
        "url": url,
        "php": php.as_ref().map(|(version, _)| json!({
            "version": version, "workers": started.iter().map(svc_json).collect::<Vec<_>>(),
        })),
        "app": app.as_ref().map(|a| json!({
            "name": a.svc.name, "pid": a.svc.pid, "port": a.port, "command": a.command,
            "listening": a.listening,
        })),
        "server": {
            "name": server.name(),
            "version": apache.as_ref().map_or(&nginx_ver, |(v, _)| v),
            "action": inner.as_ref().unwrap_or(&front).1,
            "pid": inner.as_ref().unwrap_or(&front).0.pid,
        },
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
        "meilisearch": meili.as_ref().map(|(svc, _)| json!({
            "url": format!("http://127.0.0.1:{}", services::MEILI_PORT),
            "pid": svc.pid,
        })),
        "processes": running.iter().map(|p| json!({
            "name": p.svc.name, "pid": p.svc.pid, "command": p.command, "running": p.running,
            "log": p.log_tail,
        })).collect::<Vec<_>>(),
        "hosts": hosts_state,
        "reused_php_pool": reuse,
        "installed": installed,
        "warnings": warnings,
    });
    let what = match (&app, &php) {
        (Some(a), _) if a.listening => format!("app: `{}` on port {}", a.command, a.port),
        (Some(a), _) => format!(
            "app: `{}` is running but not listening on port {} yet; `litenv logs {}`",
            a.command, a.port, a.svc.name
        ),
        (None, Some((version, _))) => format!(
            "php {version}: {workers} worker{} on port{} {}",
            if workers == 1 { "" } else { "s" },
            if workers == 1 { "" } else { "s" },
            ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (None, None) => String::new(),
    };
    let web_line = match (&inner, &apache) {
        (Some((svc, action)), Some((version, _))) => format!(
            "apache {version} {action} (pid {}), behind nginx {nginx_ver} {} (pid {})",
            svc.pid, front.1, front.0.pid
        ),
        _ => format!("nginx {nginx_ver} {} (pid {})", front.1, front.0.pid),
    };
    let human = format!(
        "up: {url}\n  {what}\n  {web_line}\n  https: {https_line}\n  db: {db_line}\n  hosts: {hosts_state}",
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
    if meili.is_some() {
        human.push_str(&format!(
            "\n  meilisearch: http://127.0.0.1:{} (no master key)",
            services::MEILI_PORT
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
    for w in &warnings {
        human.push_str(&format!("\n  warning: {w}"));
    }
    Ok((value, human))
}

fn stop_all(sup: &Supervisor, svcs: &[Svc]) {
    for s in svcs {
        let _ = sup.stop(&s.name, None, Duration::from_secs(1));
    }
}

/// Downloads the tools the project needs and does not have yet. Returns what was installed now.
fn install_missing(project: &config::Project) -> Result<Vec<String>> {
    let mut installed = Vec::new();
    let mut wanted = crate::doctor::needed(project);
    // A site needs PHP and a web server, with or without a [php] section.
    if project.php.is_none() && project.app.is_none() {
        wanted.push(("php".to_string(), None));
        wanted.push(("nginx".to_string(), None));
        if web::wanted(project)? == Server::Apache {
            wanted.push(("apache".to_string(), None));
        }
    }
    for (tool, version) in wanted {
        let (got, new) = install::ensure(&tool, version.as_deref()).with_context(|| {
            format!("could not install {}", crate::doctor::spec(&tool, &version))
        })?;
        if new {
            installed.push(format!("{tool} {got}"));
        }
    }
    Ok(installed)
}

/// Downloads before the lock is taken, so that other projects' commands do not wait for it. A broken or
/// missing litenv.toml is reported by `up` itself.
fn install_before_lock() -> Result<Vec<String>> {
    match config::find_file().and_then(|f| config::load(&f).ok()) {
        Some(project) => install_missing(&project),
        None => Ok(Vec::new()),
    }
}

pub fn up(link: bool, json: bool) -> Result<()> {
    // Cheap, so checked before a download that could otherwise run for minutes only to learn that
    // the domain or database is someone else's.
    check_claims_here()?;
    let installed = install_before_lock()?;
    let _lock = proc::lock(&paths::home()?)?;
    print_up(link, json, installed)
}

fn print_up(link: bool, json: bool, installed: Vec<String>) -> Result<()> {
    let (mut v, mut human) = up_impl(link)?;
    if !installed.is_empty() {
        let how = if cfg!(windows) {
            "downloaded"
        } else {
            "from your distribution"
        };
        human.push_str(&format!("\n  {how}: {}", installed.join(", ")));
        v["installed"] = json!(installed);
    }
    println!("{}", if json { v.to_string() } else { human });
    Ok(())
}

// ---------- down ----------

/// php-cgi behind Apache needs `cgi.fix_pathinfo`, or `PHP_SELF` loses the script name. The project's
/// own `ini` value wins.
fn ini_project(project: &config::Project, server: Server) -> config::Project {
    let mut p = project.clone();
    if server == Server::Apache
        && let Some(php) = &mut p.php
    {
        php.ini
            .entry("cgi.fix_pathinfo".into())
            .or_insert(toml::Value::Integer(1));
    }
    p
}

/// Domains this project was started under before `domain` in its litenv.toml was changed.
pub(crate) fn other_domains(home: &Path, project: &Path, current: &str) -> Vec<String> {
    web::site_files(home)
        .iter()
        .filter(|f| webconf::project_of(f).is_some_and(|p| paths::same(&p, project)))
        .filter_map(|f| Some(f.file_stem()?.to_str()?.to_string()))
        .filter(|d| !d.eq_ignore_ascii_case(current))
        .collect()
}

/// Whether the site of `domain` is another folder's, so that a command run in `dir` must leave it alone,
/// running or not.
pub(crate) fn foreign_site(home: &Path, domain: &str, dir: &Path) -> Result<bool> {
    Ok(match webconf::project_of(&web::vhost(home, domain)) {
        // One whose folder is gone (moved, deleted) is nobody's.
        Some(p) => !paths::same(&p, dir) && p.join(config::FILE_NAME).is_file(),
        None => crate::projects::check_domain_free(home, domain, dir).is_err(),
    })
}

fn taken_message(domain: &str, other: &Path) -> String {
    format!(
        "{domain} is already served from {}. Give this project another `domain` in its litenv.toml",
        other.display()
    )
}

/// The other project that is serving `domain` right now, if there is one.
fn taken_by(
    sup: &Supervisor,
    home: &Path,
    domain: &str,
    project: &Path,
) -> Result<Option<PathBuf>> {
    let owner = webconf::project_of(&web::vhost(home, domain))
        .filter(|p| !paths::same(p, project) && p.join(config::FILE_NAME).is_file());
    let up = project_workers(sup, domain)?.iter().any(|(_, up)| *up);
    Ok(owner.filter(|_| up))
}

/// Removes the vhosts of sites whose workers are all gone, which is every site after a restart of the PC.
/// Left in place, such a site would be answered by whichever project gets its old ports, and `down` would
/// think that it still needs nginx and the database.
fn drop_dead_sites(sup: &Supervisor, home: &Path, keep: Option<&str>) -> Result<()> {
    for file in web::site_files(home) {
        let Some(domain) = file.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if keep.is_some_and(|k| k.eq_ignore_ascii_case(domain)) {
            continue;
        }
        let workers = project_workers(sup, domain)?;
        // One that has just crashed is about to be started again by the watcher.
        let watched = sup.running(watch::SERVICE)?.is_some()
            && workers.iter().any(|(s, _)| sup.kept_alive(&s.name));
        if watched || workers.iter().any(|(_, up)| *up) {
            continue;
        }
        for (s, _) in workers {
            sup.stop(&s.name, None, Duration::ZERO)?;
        }
        share::stop_tunnel(home, sup, domain)?;
        web::remove_site(home, domain);
    }
    Ok(())
}

/// When the server's main process is killed, its worker lives on and keeps port 80. Only a server that
/// runs from this home is ended.
fn clear_orphan_server(home: &Path, sup: &Supervisor) -> Result<()> {
    if web::running(sup)?.is_none()
        && port_busy(HTTP_PORT)
        && let Some((pid, _)) = crate::doctor::port_holder(HTTP_PORT)
        && Server::ALL
            .iter()
            .any(|s| proc::end_if_from(pid, &home.join("bin").join(s.name())))
    {
        eprintln!("ended a web server worker that was left behind (PID {pid})");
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
fn stop_site(sup: &Supervisor, home: &Path, domain: &str, grace: Duration) -> Result<Vec<String>> {
    let mut stopped = services::stop_processes(sup, Some(domain))?;
    for (s, _) in project_workers(sup, domain)? {
        if services::stop_tree(sup, &s.name, grace)? {
            stopped.push(s.name);
        }
    }
    web::remove_site(home, domain);
    // A public address must not outlive its site.
    if share::stop_tunnel(home, sup, domain)? {
        stopped.push(share::service_name(domain));
    }
    Ok(stopped)
}

/// The hosts entries `down --unlink` removes. `domain` is this project's, `None` with `--all`.
fn domains_to_unlink(
    domain: Option<String>,
    used_elsewhere: bool,
    linked: Vec<String>,
) -> Vec<String> {
    match domain {
        Some(_) if used_elsewhere => Vec::new(),
        Some(d) => vec![d],
        None => linked,
    }
}

/// Stops this project's workers and removes its vhost (or everything with `all`). The server is reloaded, or
/// stopped when no site is left. The hosts entry stays unless `unlink` (removing it needs UAC again).
fn down_impl(all: bool, unlink: bool) -> Result<(Value, String)> {
    let home = paths::home()?;
    let sup = Supervisor::new(&home);
    let grace = Duration::from_secs(3);
    let mut stopped: Vec<String> = Vec::new();
    let mut domain = None;
    let mut used_elsewhere = false;
    retire_old_apache(&home, &sup)?;

    if all {
        stopped.extend(services::stop_processes(&sup, None)?);
        for (s, _) in sup.list()? {
            if (s.name.starts_with("php-") || s.name.starts_with("app-"))
                && services::stop_tree(&sup, &s.name, grace)?
            {
                stopped.push(s.name);
            }
        }
        for domain in share::shared(&sup)? {
            if share::stop_tunnel(&home, &sup, &domain)? {
                stopped.push(share::service_name(&domain));
            }
        }
        for f in web::site_files(&home) {
            if let Some(d) = f.file_stem().and_then(|s| s.to_str()) {
                web::remove_site(&home, d);
            }
        }
    } else {
        let project = config::load_current()?;
        let file = config::find_file().context("project folder")?;
        let dir = file.parent().context("project folder")?;
        for old in other_domains(&home, dir, &project.domain) {
            stopped.extend(stop_site(&sup, &home, &old, grace)?);
        }
        // Another project may be using this domain; its site is not ours to stop.
        let foreign = foreign_site(&home, &project.domain, dir)?;
        // Its hosts entry is also not ours when the domain belongs to a project that is down.
        used_elsewhere =
            foreign || crate::projects::check_domain_free(&home, &project.domain, dir).is_err();
        if !foreign {
            stopped.extend(stop_site(&sup, &home, &project.domain, grace)?);
        }
        domain = Some(project.domain);
    }

    drop_dead_sites(&sup, &home, None)?;
    clear_orphan_server(&home, &sup)?;
    // nginx first, so that nothing is passed on to an Apache that is gone.
    let server = match web::running(&sup)? {
        None => "not running".to_string(),
        Some((server, svc)) => {
            if web::site_files(&home).is_empty() {
                server.stop(&home, &sup, &svc)?;
                stopped.push(server.name().to_string());
                format!("{} stopped (no sites left)", server.name())
            } else {
                server.reload(&home, &svc)?;
                format!("{} reloaded (other sites still up)", server.name())
            }
        }
    };
    if web::settle_apache(&home, &sup)? {
        stopped.push(Server::Apache.name().to_string());
    }
    // The database is shared like the web server: it goes down with the last site.
    if web::site_files(&home).is_empty() {
        sup.stop(watch::SERVICE, None, grace)?;
        if sup.stop(services::MAILPIT, None, grace)? {
            stopped.push(services::MAILPIT.to_string());
        }
        if services::stop_redis(&sup)? {
            stopped.push(services::REDIS.to_string());
        }
        if sup.stop(services::MEILI, None, grace)? {
            stopped.push(services::MEILI.to_string());
        }
        for engine in db::Engine::ALL {
            if db::stop(&home, &sup, engine)? {
                stopped.push(engine.name().to_string());
            }
        }
    }

    let mut unlinked = false;
    if unlink {
        // With `--all` there is no one project: every entry LitEnv added goes.
        let domains = domains_to_unlink(domain, used_elsewhere, hosts::linked_domains()?);
        let linked = hosts::linked_domains()?;
        unlinked = domains.iter().any(|d| linked.contains(d));
        hosts::remove_all(&domains)?;
    }
    let value = json!({ "ok": true, "stopped": stopped, "server": server, "unlinked": unlinked });
    let human = if stopped.is_empty() {
        format!("nothing was running; web server: {server}")
    } else {
        format!("down: stopped {}; {server}", stopped.join(", "))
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
    // Same reason as in `up`: cheap, so checked before the download.
    check_claims_here()?;
    // Before `down`: a failed download must leave the site running.
    let installed = install_before_lock()?;
    let _lock = proc::lock(&paths::home()?)?;
    check_claims_here()?;
    down_impl(false, false)?;
    print_up(link, json, installed)
}

/// After a command changed the litenv.toml of the current folder: a site that is up gets the change
/// at once. False when it was not up.
pub(crate) fn restart_if_up(file: &Path) -> Result<bool> {
    let project = config::load(file)?;
    let dir = file.parent().context("project folder")?;
    let home = paths::home()?;
    let up = |home: &Path| -> Result<bool> {
        let (state, _) = site_state(home, &Supervisor::new(home), &project.domain, dir)?;
        Ok(state != "stopped")
    };
    if !up(&home)? {
        return Ok(false);
    }
    let restart = || -> Result<()> {
        // Before `down`: a failed download must leave the site running.
        install_missing(&project)?;
        let _lock = proc::lock(&home)?;
        // A site started with --no-hosts stays that way: a restart must not raise a UAC prompt.
        let link = hosts::linked_domains()?.contains(&project.domain);
        check_claims(&home, &project, dir)?;
        down_impl(false, false)?;
        up_file(file, link)?;
        Ok(())
    };
    restart().context("litenv.toml was changed, but the project could not be restarted")?;
    Ok(true)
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
    let project = config::load_current().ok();
    let default = match project.and_then(|p| p.server) {
        Some(s) if s == "apache" => "apache-error",
        _ => "nginx-error",
    };
    let name = name.unwrap_or(default);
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
                stamp: None,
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
        let sites = webconf::nginx_prefix(d.path()).join("sites");
        fs::create_dir_all(&sites).unwrap();
        let site = |domain: &str, dir: &str| {
            let text = format!(
                "# x\n{}\nserver {{}}\n",
                webconf::project_line(Path::new(dir))
            );
            fs::write(sites.join(format!("{domain}.conf")), text).unwrap();
        };
        site("old.test", "D:/www/app");
        site("new.test", "D:/www/app");
        site("other.test", "D:/www/app2");
        let got = other_domains(d.path(), Path::new("D:/www/app"), "new.test");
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
            stamp: None,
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
        let sites = webconf::nginx_prefix(d.path()).join("sites");
        for (domain, up) in [
            ("live.test", true),
            ("dead.test", false),
            ("me.test", false),
        ] {
            worker(d.path(), domain, up);
            vhost(&sites, domain, d.path());
        }
        let sup = Supervisor::new(d.path());
        drop_dead_sites(&sup, d.path(), Some("me.test")).unwrap();
        let left = |n: &str| sites.join(format!("{n}.conf")).exists();
        assert!(left("live.test") && left("me.test") && !left("dead.test"));
        assert!(project_workers(&sup, "dead.test").unwrap().is_empty());
        assert_eq!(project_workers(&sup, "live.test").unwrap().len(), 1);
    }

    #[test]
    fn a_domain_belongs_to_the_project_that_is_up() {
        let d = tempfile::tempdir().unwrap();
        let sites = webconf::nginx_prefix(d.path()).join("sites");
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for p in [&a, &b] {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join(config::FILE_NAME), "").unwrap();
        }
        vhost(&sites, "x.test", &a);
        let sup = Supervisor::new(d.path());
        let taken = |p: &Path| taken_by(&sup, d.path(), "x.test", p).unwrap().is_some();
        assert!(!taken(&b), "a is not running");
        worker(d.path(), "x.test", true);
        assert!(taken(&b) && !taken(&a));
        let mut shouting = a.to_string_lossy().into_owned();
        if cfg!(windows) {
            shouting = shouting.to_uppercase();
        }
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

    #[test]
    fn unlink_leaves_the_entry_another_running_project_uses() {
        let linked = || vec!["x.test".to_string(), "y.test".to_string()];
        let mine = || Some("x.test".to_string());
        assert_eq!(domains_to_unlink(mine(), false, linked()), ["x.test"]);
        assert!(domains_to_unlink(mine(), true, linked()).is_empty());
        assert_eq!(domains_to_unlink(None, false, linked()), linked());
    }

    #[test]
    fn php_workers_leave_the_xdebug_port_alone() {
        let claimed: HashSet<u16> = [9000, 9001, 9002].into();
        let p = pick_ports(3, &claimed, |_| false).unwrap();
        assert!(!p.contains(&9003), "{p:?}");
    }

    fn project_in(root: &Path, name: &str, toml: &str, env: &str) -> (config::Project, PathBuf) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(config::FILE_NAME), toml).unwrap();
        fs::write(dir.join(".env"), env).unwrap();
        (config::load(&dir.join(config::FILE_NAME)).unwrap(), dir)
    }

    const SHOP_ENV: &str =
        "DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\nDB_DATABASE=shop\n";

    #[test]
    fn a_copy_whose_env_still_names_the_original_database_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let toml =
            |n: &str| format!("name = '{n}'\ndomain = '{n}.test'\n[db]\nengine = 'mariadb'\n");
        let (_, a) = project_in(d.path(), "shop", &toml("shop"), SHOP_ENV);
        crate::projects::claim_database(d.path(), "mariadb", "shop", &a).unwrap();
        let (copy, b) = project_in(d.path(), "shop2", &toml("shop2"), SHOP_ENV);
        let why = check_claims(d.path(), &copy, &b).unwrap_err().to_string();
        assert!(why.contains(".env"), "{why}");
        // Without `[db]` the app reaches the same server.
        let (bare, c) = project_in(d.path(), "c", "name = 'c'\ndomain = 'c.test'\n", SHOP_ENV);
        assert!(check_claims(d.path(), &bare, &c).is_err());
        // A database on another server is none of LitEnv's business.
        let away = SHOP_ENV.replace("127.0.0.1", "db.example.com");
        let (other, e) = project_in(d.path(), "e", &toml("e"), &away);
        check_claims(d.path(), &other, &e).unwrap();
    }

    #[test]
    fn a_renamed_project_keeps_the_database_its_env_names() {
        let d = tempfile::tempdir().unwrap();
        let toml = "name = 'renamed'\ndomain = 'a.test'\n[db]\nengine = 'mariadb'\n";
        let (_, a) = project_in(d.path(), "a", toml, SHOP_ENV);
        crate::projects::claim_database(d.path(), "mariadb", "shop", &a).unwrap();
        let toml = "name = 'shop'\ndomain = 'b.test'\n[db]\nengine = 'mariadb'\n";
        let (b_project, b) = project_in(d.path(), "b", toml, "");
        assert!(check_claims(d.path(), &b_project, &b).is_err());
    }

    #[test]
    fn unrelated_apps_may_both_use_laravels_default_database_name() {
        let d = tempfile::tempdir().unwrap();
        let toml =
            |n: &str| format!("name = '{n}'\ndomain = '{n}.test'\n[db]\nengine = 'mariadb'\n");
        let env =
            |key: &str| format!("APP_KEY=base64:{key}\nDB_CONNECTION=mysql\nDB_DATABASE=laravel\n");
        let (first, a) = project_in(d.path(), "shop", &toml("shop"), &env("one"));
        crate::projects::remember(d.path(), &a).unwrap();
        claim_all(d.path(), &first, &a).unwrap();
        let (second, b) = project_in(d.path(), "crm", &toml("crm"), &env("two"));
        check_claims(d.path(), &second, &b).unwrap();
        crate::projects::remember(d.path(), &b).unwrap();
        claim_all(d.path(), &second, &b).unwrap();
        // A copy keeps the APP_KEY, also the copy of the app that was not started first or last.
        for (folder, key) in [("shop2", "one"), ("crm2", "two")] {
            let (copy, c) = project_in(d.path(), folder, &toml(folder), &env(key));
            let why = check_claims(d.path(), &copy, &c).unwrap_err().to_string();
            assert!(why.contains("APP_KEY"), "{why}");
        }
    }

    #[test]
    fn a_wordpress_copy_is_refused_too() {
        let d = tempfile::tempdir().unwrap();
        let toml = |n: &str| format!("name = '{n}'\ndomain = '{n}.test'\n");
        let (_, a) = project_in(d.path(), "blog", &toml("blog"), "");
        crate::projects::claim_database(d.path(), "mariadb", "blog", &a).unwrap();
        let (copy, b) = project_in(d.path(), "blog2", &toml("blog2"), "");
        fs::write(
            b.join("wp-config.php"),
            "<?php\ndefine( 'DB_NAME', 'blog' );\ndefine( 'DB_HOST', '127.0.0.1' );\n",
        )
        .unwrap();
        assert!(check_claims(d.path(), &copy, &b).is_err());
    }

    #[test]
    fn down_leaves_the_site_of_another_folder_alone_when_its_php_is_dead() {
        let d = tempfile::tempdir().unwrap();
        let sites = webconf::nginx_prefix(d.path()).join("sites");
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for p in [&a, &b] {
            fs::create_dir_all(p).unwrap();
            fs::write(p.join(config::FILE_NAME), "name='x'\ndomain='x.test'\n").unwrap();
        }
        vhost(&sites, "x.test", &a);
        worker(d.path(), "x.test", false);
        assert!(foreign_site(d.path(), "x.test", &b).unwrap());
        assert!(!foreign_site(d.path(), "x.test", &a).unwrap());
        // Its folder was moved: the site is nobody else's.
        fs::remove_dir_all(&a).unwrap();
        assert!(!foreign_site(d.path(), "x.test", &b).unwrap());
    }

    #[test]
    fn the_refusal_does_not_advise_what_does_not_help() {
        let text = taken_message("x.test", Path::new("a"));
        assert!(!text.contains("or run `litenv down`"), "{text}");
    }
}
