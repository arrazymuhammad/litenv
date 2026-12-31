//! What runs next to the web server. `[processes]` are a project's own long-running
//! commands (queue worker, scheduler, dev server). Mailpit, Redis and Meilisearch are shared by
//! every project.

use crate::error::coded;
use crate::proc::{self, Supervisor, Svc};
use crate::{config, install, paths, runtime, stack};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const MAILPIT: &str = "mailpit";
pub const SMTP_PORT: u16 = 1025;
pub const MAIL_UI_PORT: u16 = 8025;
pub const REDIS: &str = "redis";
pub const REDIS_PORT: u16 = 6379;
pub const MEILI: &str = "meilisearch";
pub const MEILI_PORT: u16 = 7700;

fn prefix(domain: &str) -> String {
    format!("proc-{domain}-")
}

/// `"php artisan queue:work"` or `["php", "artisan", "queue:work"]`. No shell is involved, so a string
/// is only split on spaces; use the list form for an argument that contains one.
fn argv(name: &str, value: &toml::Value) -> Result<Vec<String>> {
    let parts: Vec<String> = match value {
        toml::Value::String(s) => s.split_whitespace().map(String::from).collect(),
        toml::Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().map(String::from))
            .collect::<Option<_>>()
            .with_context(|| format!("[processes] {name}: the list may only hold text"))?,
        _ => bail!("[processes] {name}: give a command as text or as a list"),
    };
    if parts.is_empty() {
        bail!("[processes] {name}: the command is empty");
    }
    // Splitting on spaces cuts a quoted argument apart, and the program then fails in a confusing way.
    if value.is_str() && parts.iter().any(|p| p.starts_with(['"', '\''])) {
        bail!(
            "[processes] {name}: quotes are not understood because no shell is involved; \
             write the command as a list, e.g. [\"sh\", \"-c\", \"echo hi\"]"
        );
    }
    Ok(parts)
}

/// Checked before anything is started, so a typo does not leave a half-started project.
pub fn parse(processes: &BTreeMap<String, toml::Value>) -> Result<Vec<(String, Vec<String>)>> {
    processes
        .iter()
        .map(|(name, value)| {
            let ok = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !ok {
                bail!("[processes]: '{name}' may only use letters, digits, '-' and '_'");
            }
            Ok((name.clone(), argv(name, value)?))
        })
        .collect()
}

/// A `.cmd` launcher (npm, pnpm) runs inside `cmd.exe`, and that is the process to keep track of.
/// cmd re-reads its command line, so arguments it could reinterpret are refused.
fn launch(program: &Path, args: &[String]) -> Result<(PathBuf, Vec<String>)> {
    let is_batch = program
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if !is_batch {
        return Ok((program.to_path_buf(), args.to_vec()));
    }
    if let Some(bad) = args.iter().find(|a| {
        a.is_empty() || a.contains(|c: char| c.is_whitespace() || "&|<>^%\"()".contains(c))
    }) {
        bail!(
            "argument '{bad}' cannot be passed to {} safely",
            program.display()
        );
    }
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut all = vec![
        "/d".to_string(),
        "/c".to_string(),
        program.display().to_string(),
    ];
    all.extend_from_slice(args);
    Ok((PathBuf::from(root).join("System32").join("cmd.exe"), all))
}

/// Ends the process and everything it started (a dev server leaves children behind otherwise).
#[cfg(unix)]
fn kill_tree(pid: u32) -> Command {
    // Every service leads a process group of its own.
    let mut c = Command::new("kill");
    c.args(["-s", "TERM", "--", &format!("-{pid}")]);
    c
}

#[cfg(windows)]
fn kill_tree(pid: u32) -> Command {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut c = Command::new(PathBuf::from(root).join("System32").join("taskkill.exe"));
    c.args(["/T", "/F", "/PID", &pid.to_string()]);
    c
}

/// A process name holds no '.', so `proc-a.test-b.test-queue` is not one of a.test's.
fn belongs_to(service: &str, domain: Option<&str>) -> bool {
    match domain {
        None => service.starts_with("proc-"),
        Some(d) => service
            .strip_prefix(&prefix(d))
            .is_some_and(|name| !name.contains('.')),
    }
}

/// The recorded processes of one project, running or not.
pub fn project_processes(sup: &Supervisor, domain: &str) -> Result<Vec<(Svc, bool)>> {
    let mut all = sup.list()?;
    all.retain(|(s, _)| belongs_to(&s.name, Some(domain)));
    Ok(all)
}

/// Stops the processes of one project, or of every project with `None`. Returns their names.
pub fn stop_processes(sup: &Supervisor, domain: Option<&str>) -> Result<Vec<String>> {
    let mut stopped = Vec::new();
    for (s, _) in sup.list()? {
        if !belongs_to(&s.name, domain) {
            continue;
        }
        let tree = sup.running(&s.name)?.map(|r| kill_tree(r.pid));
        if sup.stop(&s.name, tree, Duration::from_secs(3))? {
            stopped.push(s.name);
        }
    }
    Ok(stopped)
}

pub struct Process {
    pub svc: Svc,
    pub command: String,
    /// Still alive shortly after starting.
    pub running: bool,
    pub log_tail: String,
}

struct Launch {
    name: String,
    command: String,
    exe: PathBuf,
    args: Vec<String>,
}

/// The project's processes, with their programs found and ready to start.
#[derive(Default)]
pub struct Plan {
    launches: Vec<Launch>,
    env: Vec<(String, String)>,
}

/// Finds every program before anything is started, for the same reason as `parse`.
pub fn plan(dir: &Path, processes: &[(String, Vec<String>)]) -> Result<Plan> {
    if processes.is_empty() {
        return Ok(Plan::default());
    }
    let rt = runtime::available_in(dir)?;
    let path = runtime::joined_path(&rt.path)?;
    let launches = processes
        .iter()
        .map(|(name, command)| {
            let (first, rest) = command.split_first().context("empty command")?;
            let program = runtime::find_program(first, &path, dir)
                .with_context(|| format!("[processes] {name}: '{first}' not found"))?;
            let (exe, args) = launch(&program, rest)?;
            Ok(Launch {
                name: name.clone(),
                command: command.join(" "),
                exe,
                args,
            })
        })
        .collect::<Result<_>>()?;
    let mut env = vec![("PATH".to_string(), path.to_string_lossy().into_owned())];
    env.extend(rt.env);
    Ok(Plan { launches, env })
}

// ---------- the app behind a domain ----------

pub fn app_service(domain: &str) -> String {
    format!("app-{domain}")
}

/// The `[app]` command with `{port}` filled in, its program found.
pub fn plan_app(dir: &Path, app: &config::AppCfg, port: u16) -> Result<(Plan, String)> {
    let mut command = argv("app", &app.command).context("[app] command")?;
    for part in &mut command {
        *part = part.replace("{port}", &port.to_string());
    }
    let text = command.join(" ");
    let plan = plan(dir, &[("app".to_string(), command)])?;
    Ok((plan, text))
}

pub fn start_app(
    sup: &Supervisor,
    dir: &Path,
    domain: &str,
    plan: &Plan,
    port: u16,
) -> Result<Svc> {
    let launch = plan.launches.first().context("no app command")?;
    let port_text = port.to_string();
    let mut envs: Vec<(&str, &str)> = plan
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    envs.push(("PORT", &port_text));
    // Listen on this PC only, where the framework reads it.
    envs.push(("HOST", "127.0.0.1"));
    // Vite refuses a Host it was not told about.
    envs.push(("__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS", domain));
    let name = app_service(domain);
    let svc = sup.start_with_env(&name, &launch.exe, &launch.args, dir, Some(port), &envs)?;
    sup.keep_alive(&name, &launch.exe, &launch.args, dir, Some(port), &envs)?;
    Ok(svc)
}

/// Stops one service together with everything it started.
pub fn stop_tree(sup: &Supervisor, name: &str, grace: Duration) -> Result<bool> {
    let tree = sup.running(name)?.map(|r| kill_tree(r.pid));
    sup.stop(name, tree, grace)
}

/// (Re)starts every process of the project, so it runs the current code and settings.
pub fn start_processes(
    sup: &Supervisor,
    dir: &Path,
    domain: &str,
    plan: &Plan,
) -> Result<Vec<Process>> {
    stop_processes(sup, Some(domain))?;
    if plan.launches.is_empty() {
        return Ok(Vec::new());
    }
    let envs: Vec<(&str, &str)> = plan
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut started = Vec::new();
    for l in &plan.launches {
        let service = format!("{}{}", prefix(domain), l.name);
        let svc = sup.start_with_env(&service, &l.exe, &l.args, dir, None, &envs)?;
        sup.keep_alive(&service, &l.exe, &l.args, dir, None, &envs)?;
        started.push((svc, l.command.clone()));
    }
    // Long enough to catch a command that fails at once.
    std::thread::sleep(Duration::from_millis(700));
    started
        .into_iter()
        .map(|(svc, command)| {
            let running = sup.running(&svc.name)?.is_some();
            let log_tail = if running {
                String::new()
            } else {
                stack::tail_lines(&sup.log_path(&svc.name), 5)
            };
            Ok(Process {
                svc,
                command,
                running,
                log_tail,
            })
        })
        .collect()
}

// ---------- Mailpit ----------

pub fn wants_mail(project: &config::Project) -> bool {
    project.services.as_ref().is_some_and(|s| s.mailpit)
}

/// Start Mailpit unless it is already up. Returns it and whether this call started it.
pub fn start_mail(home: &Path, sup: &Supervisor) -> Result<(Svc, bool)> {
    if let Some(svc) = sup.running(MAILPIT)? {
        return Ok((svc, false));
    }
    let Some(version) = install::installed_newest(MAILPIT, None)? else {
        coded!(
            NOT_INSTALLED,
            "mailpit is not installed. Fix: litenv install mailpit"
        );
    };
    for port in [SMTP_PORT, MAIL_UI_PORT] {
        if stack::port_busy(port) {
            coded!(
                PORT_IN_USE,
                "port {port} (mailpit) is already in use; stop what holds it and try again"
            );
        }
    }
    let exe = install::install_dir(MAILPIT, &version)?.join(paths::exe("mailpit"));
    let data = home.join("data").join("mailpit");
    fs::create_dir_all(&data)?;
    // Without the two addresses Mailpit listens on every interface.
    let args = vec![
        "--smtp".to_string(),
        format!("127.0.0.1:{SMTP_PORT}"),
        "--listen".to_string(),
        format!("127.0.0.1:{MAIL_UI_PORT}"),
        "--database".to_string(),
        data.join("mailpit.db").display().to_string(),
        "--disable-version-check".to_string(),
    ];
    let svc = sup.start(MAILPIT, &exe, &args, &data, Some(MAIL_UI_PORT))?;
    if !proc::wait_port(SMTP_PORT, Duration::from_secs(10)) {
        let log = stack::tail_lines(&sup.log_path(MAILPIT), 10);
        let _ = sup.stop(MAILPIT, None, Duration::ZERO);
        bail!("mailpit did not start. Log:\n{log}");
    }
    Ok((svc, true))
}

// ---------- Redis ----------

pub fn wants_redis(project: &config::Project) -> bool {
    project.services.as_ref().is_some_and(|s| s.redis)
}

/// Start Redis unless it is already up. Returns it and whether this call started it.
pub fn start_redis(home: &Path, sup: &Supervisor) -> Result<(Svc, bool)> {
    if let Some(svc) = sup.running(REDIS)? {
        return Ok((svc, false));
    }
    let Some(version) = install::installed_newest(REDIS, None)? else {
        coded!(
            NOT_INSTALLED,
            "redis is not installed. Fix: litenv install redis"
        );
    };
    #[cfg(unix)]
    if let Some((what, fix)) = stack::linux_port_problem(REDIS_PORT) {
        coded!(PORT_IN_USE, "{what}. Fix: {fix}");
    }
    if stack::port_busy(REDIS_PORT) {
        coded!(
            PORT_IN_USE,
            "port {REDIS_PORT} (redis) is already in use; stop what holds it and try again"
        );
    }
    let exe = install::install_dir(REDIS, &version)?.join(paths::exe("redis-server"));
    let data = home.join("data").join("redis");
    fs::create_dir_all(&data)?;
    // No paths: this build reads Windows paths wrongly, and the data folder is its working folder.
    let args: Vec<String> = [
        "--bind",
        "127.0.0.1",
        "--port",
        "6379",
        "--protected-mode",
        "yes",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let svc = sup.start(REDIS, &exe, &args, &data, Some(REDIS_PORT))?;
    if !proc::wait_port(REDIS_PORT, Duration::from_secs(10)) {
        let log = stack::tail_lines(&sup.log_path(REDIS), 10);
        let _ = sup.stop(REDIS, None, Duration::ZERO);
        bail!("redis did not start. Log:\n{log}");
    }
    Ok((svc, true))
}

/// Asks Redis to save and exit; it is terminated if that does not work.
pub fn stop_redis(sup: &Supervisor) -> Result<bool> {
    let ask = sup.running(REDIS)?.and_then(|svc| {
        let cli = Path::new(&svc.exe).with_file_name(paths::exe("redis-cli"));
        cli.is_file().then(|| {
            let mut c = Command::new(cli);
            c.args(["-h", "127.0.0.1", "-p", "6379", "shutdown"]);
            c
        })
    });
    sup.stop(REDIS, ask, Duration::from_secs(5))
}

pub fn wants_meili(project: &config::Project) -> bool {
    project.services.as_ref().is_some_and(|s| s.meilisearch)
}

/// Meilisearch does not open a database written by another minor version, so each gets its own.
fn meili_data(home: &Path, version: &str) -> PathBuf {
    let minor = version.split('.').take(2).collect::<Vec<_>>().join(".");
    home.join("data").join(MEILI).join(minor)
}

/// Start Meilisearch unless it is already up. Returns it and whether this call started it.
pub fn start_meili(home: &Path, sup: &Supervisor) -> Result<(Svc, bool)> {
    if let Some(svc) = sup.running(MEILI)? {
        return Ok((svc, false));
    }
    let Some(version) = install::installed_newest(MEILI, None)? else {
        coded!(
            NOT_INSTALLED,
            "meilisearch is not installed. Fix: litenv install meilisearch"
        );
    };
    if stack::port_busy(MEILI_PORT) {
        coded!(
            PORT_IN_USE,
            "port {MEILI_PORT} (meilisearch) is already in use; stop what holds it and try again"
        );
    }
    let exe = install::install_dir(MEILI, &version)?.join(paths::exe("meilisearch"));
    let data = meili_data(home, &version);
    fs::create_dir_all(&data)?;
    // Its database, dumps and snapshots stay in the working folder.
    let listen = format!("127.0.0.1:{MEILI_PORT}");
    let args: Vec<String> = [
        "--http-addr",
        &listen,
        "--db-path",
        "data.ms",
        "--env",
        "development",
        "--no-analytics",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let svc = sup.start(MEILI, &exe, &args, &data, Some(MEILI_PORT))?;
    // The first start creates the database.
    if !proc::wait_port(MEILI_PORT, Duration::from_secs(30)) {
        let log = stack::tail_lines(&sup.log_path(MEILI), 10);
        let _ = sup.stop(MEILI, None, Duration::ZERO);
        bail!("meilisearch did not start. Log:\n{log}");
    }
    Ok((svc, true))
}

#[cfg(test)]
mod tests {

    use super::*;

    fn table(toml: &str) -> BTreeMap<String, toml::Value> {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn commands_come_as_text_or_as_a_list() {
        let got = parse(&table(
            "queue = 'php artisan queue:work'\nweb = ['node', 'my server.js']",
        ))
        .unwrap();
        assert_eq!(got[0].1, ["php", "artisan", "queue:work"]);
        assert_eq!(got[1].1, ["node", "my server.js"]);
        for bad in ["a = ''", "a = []", "a = 1", "a = [1]", "'a b' = 'php'"] {
            assert!(parse(&table(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn meilisearch_data_is_kept_per_minor_version() {
        let home = Path::new("h");
        assert_eq!(meili_data(home, "1.60.2"), meili_data(home, "1.60.0"));
        assert_ne!(meili_data(home, "1.60.2"), meili_data(home, "1.61.0"));
    }

    #[test]
    fn a_project_only_owns_its_own_processes() {
        assert!(belongs_to("proc-a.test-queue-2", Some("a.test")));
        assert!(!belongs_to("proc-a.test-b.test-queue", Some("a.test")));
        assert!(belongs_to("proc-a.test-b.test-queue", None));
        assert!(!belongs_to("php-a.test-1", None));
    }

    #[test]
    fn batch_launchers_go_through_cmd_without_surprises() {
        let (exe, args) = launch(Path::new("C:/n/npm.cmd"), &["run".into(), "dev".into()]).unwrap();
        assert!(exe.ends_with("System32/cmd.exe"));
        assert_eq!(args, ["/d", "/c", "C:/n/npm.cmd", "run", "dev"]);
        for bad in ["a&calc", "a b", "%PATH%", "x|y", ""] {
            assert!(
                launch(Path::new("npm.cmd"), &[bad.into()]).is_err(),
                "{bad}"
            );
        }
        let (exe, args) = launch(Path::new("php.exe"), &["a b".into()]).unwrap();
        assert_eq!((exe, args), (PathBuf::from("php.exe"), vec!["a b".into()]));
    }

    #[test]
    fn a_project_gets_its_own_runtimes_from_any_folder() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join(config::FILE_NAME),
            "name = 'a'\ndomain = 'a.test'\n[php]\nversion = '99.9'\n",
        )
        .unwrap();
        let processes = vec![("q".to_string(), vec!["php".to_string()])];
        let why = plan(d.path(), &processes).map(|_| ()).unwrap_err();
        assert!(why.to_string().contains("99.9"), "{why:#}");
    }
}
