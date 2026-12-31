//! The database servers. One per engine and LitEnv home, shared by every project, on 127.0.0.1 only.
//!
//! The admin account has no password (what Laragon does, and what a fresh Laravel `.env` expects); the
//! servers are not reachable from other machines. Data lives in `data/<engine>/<series>` and is never
//! deleted here.

use crate::error::coded;
use crate::proc::{self, Supervisor, Svc};
use crate::{install, paths, stack, webconf};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Mariadb,
    Mysql,
    Postgres,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::Mariadb, Engine::Mysql, Engine::Postgres];

    /// Same name for `[db] engine`, the installable tool, the service and the log file.
    pub fn name(self) -> &'static str {
        match self {
            Engine::Mariadb => "mariadb",
            Engine::Mysql => "mysql",
            Engine::Postgres => "postgres",
        }
    }

    pub fn from_name(name: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.name() == name)
    }

    pub fn port(self) -> u16 {
        match self {
            Engine::Mariadb | Engine::Mysql => 3306,
            Engine::Postgres => 5432,
        }
    }

    pub fn user(self) -> &'static str {
        match self {
            Engine::Mariadb | Engine::Mysql => "root",
            Engine::Postgres => "postgres",
        }
    }

    /// Data files are compatible within a series: `12.3` for MariaDB, the major number for PostgreSQL.
    fn series(self, version: &str) -> String {
        let parts = match self {
            Engine::Mariadb | Engine::Mysql => 2,
            Engine::Postgres => 1,
        };
        version.split('.').take(parts).collect::<Vec<_>>().join(".")
    }

    fn data_dir(self, home: &Path, version: &str) -> PathBuf {
        home.join("data")
            .join(self.name())
            .join(self.series(version))
    }

    fn server_exe(self) -> &'static str {
        match self {
            Engine::Mariadb => "mariadbd",
            Engine::Mysql => "mysqld",
            Engine::Postgres => "postgres",
        }
    }

    /// A file or folder that only a finished data folder has.
    fn marker(self) -> &'static str {
        match self {
            Engine::Mariadb | Engine::Mysql => "mysql",
            Engine::Postgres => "PG_VERSION",
        }
    }

    /// The command that creates the system tables in `dir`.
    fn init_cmd(self, bin: &Path, dir: &Path) -> Command {
        match self {
            Engine::Mariadb => {
                let mut c = Command::new(bin.join(paths::exe("mariadb-install-db")));
                // The package's script: told where the package is, and to give root no password over TCP.
                #[cfg(unix)]
                c.args([
                    "--no-defaults",
                    "--basedir=/usr",
                    "--auth-root-authentication-method=normal",
                ]);
                c.arg(format!("--datadir={}", dir.display()));
                c
            }
            Engine::Mysql => {
                // "insecure": root without a password, like the other servers here.
                let mut c = Command::new(bin.join(paths::exe("mysqld")));
                c.args(["--no-defaults", "--initialize-insecure"])
                    .arg(format!("--datadir={}", dir.display()));
                c
            }
            Engine::Postgres => {
                let mut c = Command::new(bin.join(paths::exe("initdb")));
                c.args([
                    "-U",
                    self.user(),
                    "-A",
                    "trust",
                    "-E",
                    "UTF8",
                    "--no-locale",
                ])
                .arg("-D")
                .arg(dir);
                c
            }
        }
    }

    fn server_args(self, home: &Path, data: &Path) -> Result<Vec<String>> {
        Ok(match self {
            Engine::Mariadb | Engine::Mysql => {
                let conf = home.join("conf").join(self.name());
                fs::create_dir_all(&conf)?;
                let conf = conf.join("my.ini");
                fs::write(&conf, my_ini(self, data)?)?;
                // --defaults-file must come first; it also keeps a stray C:\my.ini from being read.
                let mut args = vec![format!("--defaults-file={}", conf.display())];
                if cfg!(windows) {
                    args.push("--console".into());
                }
                args
            }
            Engine::Postgres => {
                let mut args = vec![
                    "-D".into(),
                    data.display().to_string(),
                    "-p".into(),
                    self.port().to_string(),
                    "-c".into(),
                    "listen_addresses=127.0.0.1".into(),
                ];
                // Debian's default socket folder belongs to the system's own server; TCP is enough.
                if cfg!(unix) {
                    args.extend(["-c".into(), "unix_socket_directories=".into()]);
                }
                args
            }
        })
    }

    /// The clean shutdown, run with the tools next to the running server.
    fn shutdown_cmd(self, bin: &Path, data: &Path) -> Command {
        match self {
            Engine::Mariadb | Engine::Mysql => {
                let admin = if self == Engine::Mysql {
                    "mysqladmin"
                } else {
                    "mariadb-admin"
                };
                let mut c = Command::new(bin.join(paths::exe(admin)));
                c.args(["--no-defaults", "--protocol=tcp", "-h", "127.0.0.1"])
                    .args([
                        "-u",
                        self.user(),
                        "-P",
                        &self.port().to_string(),
                        "shutdown",
                    ]);
                c
            }
            Engine::Postgres => {
                let mut c = Command::new(bin.join(paths::exe("pg_ctl")));
                c.args(["stop", "-m", "fast", "-D"]).arg(data);
                c
            }
        }
    }

    /// PostgreSQL opens its port while it still answers "the database system is starting up".
    fn wait_ready(self, bin: &Path, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        if !proc::wait_port(self.port(), limit) {
            return false;
        }
        if self != Engine::Postgres {
            return true;
        }
        loop {
            let ready = Command::new(bin.join(paths::exe("pg_isready")))
                .args(["-q", "-h", "127.0.0.1", "-p", &self.port().to_string()])
                .status()
                .is_ok_and(|s| s.success());
            if ready || Instant::now() >= end {
                return ready;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub struct Started {
    pub engine: Engine,
    pub version: String,
    pub svc: Svc,
    /// false when it was already running
    pub fresh: bool,
    /// The `bin` folder of the running server, with its client tools.
    pub bin: PathBuf,
}

/// `bin/<engine>/<version>/bin/<server>.exe` -> `<version>`.
fn version_of(exe: &str) -> String {
    Path::new(exe)
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn bin_of(exe: &str) -> PathBuf {
    Path::new(exe)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

fn my_ini(engine: Engine, data: &Path) -> Result<String> {
    let data = webconf::fwd(data);
    // Inside quotes only a quote or a line break could change the meaning.
    if data.contains(['"', '\n', '\r']) {
        bail!("the data folder path '{data}' cannot be written to a config file");
    }
    // MySQL's second protocol (port 33060) would listen on every network interface.
    let extra = if engine == Engine::Mysql {
        "mysqlx=0\n"
    } else {
        ""
    };
    // The default socket and pid file are in /run/mysqld, which a normal user cannot write to.
    #[cfg(unix)]
    let extra = format!("{extra}socket=\"{data}.sock\"\npid-file=\"{data}.pid\"\n");
    Ok(format!(
        "# Generated by litenv. Edits are overwritten the next time `litenv up` runs.\n\
[mysqld]\ndatadir=\"{data}\"\nport={}\nbind-address=127.0.0.1\ncharacter-set-server=utf8mb4\n{extra}",
        engine.port()
    ))
}

/// Ubuntu confines `/usr/sbin/mariadbd` with AppArmor to `/var/lib/mysql`, so it cannot write the
/// data folder in a home directory. LitEnv never changes a security policy itself: it says what to run.
fn apparmor_hint(engine: Engine, home: &Path) -> String {
    let profile = Path::new("/etc/apparmor.d/mariadbd");
    if !cfg!(target_os = "linux") || engine != Engine::Mariadb || !profile.exists() {
        return String::new();
    }
    let local = fs::read_to_string("/etc/apparmor.d/local/mariadbd").unwrap_or_default();
    let home = webconf::fwd(home);
    // Already allowed, so the failure has another cause.
    if local.contains(&home) || home.contains(['"', '\'', '\n']) {
        return String::new();
    }
    format!(
        "\n\nAppArmor on this system only lets MariaDB write under /var/lib/mysql. To allow LitEnv's \
         folders (once, needs sudo), run:\n\n{}\n\nThen try again.",
        apparmor_fix(&home)
    )
}

/// Rules for the owner's own files only, added to the file the profile reserves for local changes.
fn apparmor_fix(home: &str) -> String {
    format!(
        "sudo tee -a /etc/apparmor.d/local/mariadbd >/dev/null <<'EOF'\n\
         owner \"{home}/data/mariadb/\" r,\n\
         owner \"{home}/data/mariadb/**\" rwk,\n\
         owner \"{home}/conf/mariadb/*\" r,\n\
         owner \"{home}/logs/*\" rw,\n\
         EOF\n\
         sudo apparmor_parser -r /etc/apparmor.d/mariadbd"
    )
}

/// Create the data folder on first use. Built in a side folder and renamed, so a failed run leaves no
/// half-made data folder behind, and an existing folder is never touched.
fn init_data(engine: Engine, home: &Path, dir: &Path, bin: &Path) -> Result<()> {
    if dir.join(engine.marker()).exists() {
        return Ok(());
    }
    if dir.exists() {
        bail!(
            "{} exists but is not a {} data folder; move it away and try again",
            dir.display(),
            engine.name()
        );
    }
    let tmp = dir.with_extension("init");
    if tmp.exists() {
        fs::remove_dir_all(&tmp).with_context(|| format!("removing {}", tmp.display()))?;
    }
    fs::create_dir_all(dir.parent().context("data folder")?)?;
    eprintln!(
        "creating the {} data folder (first run only)",
        engine.name()
    );
    let out = engine
        .init_cmd(bin, &tmp)
        .output()
        .with_context(|| format!("initialising {}", engine.name()))?;
    if !out.status.success() {
        bail!(
            "{} could not create its data folder:\n{}\n{}{}",
            engine.name(),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim(),
            apparmor_hint(engine, home)
        );
    }
    fs::rename(&tmp, dir).with_context(|| format!("moving {} into place", tmp.display()))?;
    Ok(())
}

/// The newest series that has a data folder.
fn data_series(home: &Path, engine: Engine) -> Option<String> {
    fs::read_dir(home.join("data").join(engine.name()))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join(engine.marker()).exists())
        .filter_map(|e| e.file_name().into_string().ok())
        // Not `12.init`, what a failed first start leaves behind.
        .filter(|n| n.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .max_by_key(|n| crate::registry::parse_ver(n))
}

/// The installed version to run. `installed` is newest first. A requested version is taken as asked.
/// Without one, the server stays with the data: a newer series would start with no databases at all.
fn pick_version(
    home: &Path,
    engine: Engine,
    req: Option<&str>,
    installed: &[String],
) -> Result<String> {
    let name = engine.name();
    let series = req.is_none().then(|| data_series(home, engine)).flatten();
    let found = installed.iter().find(|v| match (req, &series) {
        (Some(r), _) => crate::registry::matches_req(v, r),
        (None, Some(s)) => engine.series(v) == *s,
        (None, None) => true,
    });
    if let Some(version) = found {
        return Ok(version.clone());
    }
    if let Some(s) = series {
        coded!(
            NOT_INSTALLED,
            "your {name} databases were made with {name} {s}, which is not installed. Fix: litenv install {name} {s} \
             (or set `[db] version` in litenv.toml to start another version with no databases)"
        );
    }
    let r = req.map(|r| format!(" {r}")).unwrap_or_default();
    coded!(
        NOT_INSTALLED,
        "{name}{r} is not installed. Fix: litenv install {name}{r}"
    )
}

/// Start the server (version request from `[db] version`), or return the one already running.
pub fn start(home: &Path, sup: &Supervisor, engine: Engine, req: Option<&str>) -> Result<Started> {
    let name = engine.name();
    if let Some(svc) = sup.running(name)? {
        let running = version_of(&svc.exe);
        let wanted = req
            .map(|_| pick_version(home, engine, req, &install::installed_all(name)?))
            .transpose()?;
        if wanted.is_some_and(|w| engine.series(&running) != engine.series(&w)) {
            bail!(
                "{name} {running} is running but this project wants {}. Run `litenv down --all` first",
                req.unwrap_or_default()
            );
        }
        return Ok(Started {
            engine,
            version: running,
            bin: bin_of(&svc.exe),
            svc,
            fresh: false,
        });
    }

    let version = pick_version(home, engine, req, &install::installed_all(name)?)?;
    let port = engine.port();
    #[cfg(unix)]
    if let Some((what, fix)) = stack::linux_port_problem(port) {
        coded!(PORT_IN_USE, "{what}. Fix: {fix}");
    }
    if stack::port_busy(port) {
        let who = crate::doctor::port_holder(port)
            .map_or("another program".to_string(), |(pid, name)| {
                format!("{name} (PID {pid})")
            });
        coded!(
            PORT_IN_USE,
            "port {port} is already in use by {who}; stop it and try again"
        );
    }

    let bin = install::install_dir(name, &version)?.join("bin");
    let data = engine.data_dir(home, &version);
    init_data(engine, home, &data, &bin)?;
    let args = engine.server_args(home, &data)?;
    let svc = sup.start(
        name,
        &bin.join(paths::exe(engine.server_exe())),
        &args,
        &data,
        Some(port),
    )?;
    if !engine.wait_ready(&bin, Duration::from_secs(30)) {
        let log = stack::tail_lines(&sup.log_path(name), 10);
        let _ = sup.stop(name, None, Duration::ZERO);
        bail!(
            "{name} did not become ready on port {port}. Log {}:\n{log}{}",
            sup.log_path(name).display(),
            apparmor_hint(engine, home)
        );
    }
    Ok(Started {
        engine,
        version,
        svc,
        fresh: true,
        bin,
    })
}

/// Clean shutdown, terminate if that does not work. False if it was not running.
pub fn stop(home: &Path, sup: &Supervisor, engine: Engine) -> Result<bool> {
    let graceful = sup.running(engine.name())?.map(|svc| {
        let data = engine.data_dir(home, &version_of(&svc.exe));
        engine.shutdown_cmd(&bin_of(&svc.exe), &data)
    });
    sup.stop(engine.name(), graceful, Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_kept_per_series() {
        assert_eq!(Engine::Mariadb.series("12.3.4"), "12.3");
        assert_eq!(Engine::Postgres.series("19.0"), "19");
        let d = Engine::Mariadb.data_dir(Path::new("h"), "11.8.2");
        assert!(d.ends_with("data/mariadb/11.8"));
    }

    #[test]
    fn servers_listen_on_localhost_only() {
        let my = my_ini(Engine::Mysql, Path::new("d")).unwrap();
        assert!(my.contains("bind-address=127.0.0.1\n") && my.contains("mysqlx=0\n"));
        let dir = Path::new(r"C:\Users\A B\.litenv\data\mariadb\12.3");
        let s = my_ini(Engine::Mariadb, dir).unwrap();
        assert!(!s.contains("mysqlx"));
        assert!(s.contains("bind-address=127.0.0.1\n"));
        assert!(s.contains("datadir=\"C:/Users/A B/.litenv/data/mariadb/12.3\"\n"));
        assert!(my_ini(Engine::Mariadb, Path::new("a\"b")).is_err());
        let pg = Engine::Postgres
            .server_args(Path::new("h"), Path::new("d"))
            .unwrap();
        assert!(pg.contains(&"listen_addresses=127.0.0.1".to_string()));
    }

    #[test]
    fn version_comes_from_the_server_path() {
        assert_eq!(version_of("h/bin/postgres/19.0/bin/postgres.exe"), "19.0");
    }

    #[test]
    fn a_foreign_data_folder_is_left_alone() {
        for engine in Engine::ALL {
            let d = tempfile::tempdir().unwrap();
            fs::write(d.path().join("keep.txt"), "x").unwrap();
            assert!(init_data(engine, Path::new("h"), d.path(), Path::new("no-such")).is_err());
            assert!(d.path().join("keep.txt").is_file());
        }
    }

    #[test]
    fn a_newer_server_does_not_hide_the_existing_databases() {
        let d = tempfile::tempdir().unwrap();
        let installed = ["12.3.2".to_string(), "11.4.5".to_string()];
        let pick =
            |req: Option<&str>, have: &[String]| pick_version(d.path(), Engine::Mariadb, req, have);
        assert_eq!(pick(None, &installed).unwrap(), "12.3.2", "no data yet");
        let data = d.path().join("data/mariadb/11.4/mysql");
        fs::create_dir_all(data).unwrap();
        // A half-made folder is not data.
        fs::create_dir_all(d.path().join("data/mariadb/12.init/mysql")).unwrap();
        assert_eq!(pick(None, &installed).unwrap(), "11.4.5");
        assert_eq!(
            pick(Some("12.3"), &installed).unwrap(),
            "12.3.2",
            "asked for"
        );
        let e = pick(None, &installed[..1]).unwrap_err().to_string();
        assert!(e.contains("litenv install mariadb 11.4"), "{e}");
    }
}
