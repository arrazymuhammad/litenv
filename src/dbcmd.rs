//! `litenv db ...`. Talks to the local servers with their own client tools, starting the server
//! first when needed. Nothing here prompts; anything that destroys data needs `--yes`.

use crate::db::{self, Engine, Started};
use crate::error::coded;
use crate::proc::Supervisor;
use crate::{config, dotenv, paths};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use time::OffsetDateTime;

#[derive(clap::Subcommand)]
pub enum Action {
    /// Create a database (default name: the project's); adds `[db]` to litenv.toml if it has none
    Create {
        name: Option<String>,
        /// Also write the connection into .env
        #[arg(long)]
        write_env: bool,
    },
    /// Delete a database and everything in it
    Drop {
        name: String,
        /// Confirm that the data may be destroyed
        #[arg(long)]
        yes: bool,
    },
    /// Write a database to a .sql file
    Backup {
        name: Option<String>,
        /// Default: a timestamped file under backups/ in the LitEnv home
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Load a .sql file into a database, creating it if needed. Only restore files you trust
    Restore {
        file: PathBuf,
        name: Option<String>,
        /// Confirm that existing tables may be overwritten
        #[arg(long)]
        yes: bool,
    },
    /// List databases
    List,
}

/// A server that is running, and how to talk to it.
struct Server(Started);

impl Server {
    fn engine(&self) -> Engine {
        self.0.engine
    }

    /// The command-line client, connected to `database` (none: the server itself).
    fn client(&self, database: Option<&str>) -> Command {
        let e = self.engine();
        let port = e.port().to_string();
        match e {
            Engine::Mariadb | Engine::Mysql => {
                let client = if e == Engine::Mysql {
                    "mysql"
                } else {
                    "mariadb"
                };
                let mut c = Command::new(self.0.bin.join(paths::exe(client)));
                c.args(["--no-defaults", "--protocol=tcp", "-h", "127.0.0.1"])
                    .args([
                        "-P",
                        &port,
                        "-u",
                        e.user(),
                        "--batch",
                        "--skip-column-names",
                    ]);
                if let Some(d) = database {
                    c.arg(d);
                }
                c
            }
            Engine::Postgres => {
                let mut c = Command::new(self.0.bin.join(paths::exe("psql")));
                c.args(["-X", "-w", "-h", "127.0.0.1", "-p", &port, "-U", e.user()])
                    .args(["-d", database.unwrap_or("postgres")])
                    .args(["-A", "-t", "-v", "ON_ERROR_STOP=1"]);
                c
            }
        }
    }

    /// Run one statement and return the output rows.
    fn query(&self, database: Option<&str>, sql: &str) -> Result<Vec<String>> {
        let flag = match self.engine() {
            Engine::Mariadb | Engine::Mysql => "-e",
            Engine::Postgres => "-c",
        };
        let out = run(self.client(database).args([flag, sql]))?;
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect())
    }

    /// User databases, without the server's own.
    fn databases(&self) -> Result<Vec<String>> {
        let sql = match self.engine() {
            Engine::Mariadb | Engine::Mysql => "SHOW DATABASES",
            Engine::Postgres => {
                "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname"
            }
        };
        let mut all = self.query(None, sql)?;
        all.retain(|d| !is_system(self.engine(), d));
        Ok(all)
    }

    fn exists(&self, name: &str) -> Result<bool> {
        let all = self.databases()?;
        Ok(match self.engine() {
            // Database names are case-insensitive for MariaDB and MySQL on Windows.
            Engine::Mariadb | Engine::Mysql => all.iter().any(|d| d.eq_ignore_ascii_case(name)),
            Engine::Postgres => all.iter().any(|d| d == name),
        })
    }

    /// Returns false if it was already there.
    fn create(&self, name: &str) -> Result<bool> {
        if self.exists(name)? {
            return Ok(false);
        }
        let q = quote(self.engine(), name);
        let sql = match self.engine() {
            Engine::Mariadb | Engine::Mysql => format!("CREATE DATABASE {q} CHARACTER SET utf8mb4"),
            Engine::Postgres => format!("CREATE DATABASE {q}"),
        };
        self.query(None, &sql)?;
        Ok(true)
    }

    /// Returns false if there was nothing to drop.
    fn drop(&self, name: &str) -> Result<bool> {
        if !self.exists(name)? {
            return Ok(false);
        }
        let q = quote(self.engine(), name);
        let sql = match self.engine() {
            Engine::Mariadb | Engine::Mysql => format!("DROP DATABASE {q}"),
            // FORCE closes open connections (a dev server left running), PostgreSQL 13+.
            Engine::Postgres => format!("DROP DATABASE {q} WITH (FORCE)"),
        };
        self.query(None, &sql)?;
        Ok(true)
    }

    fn table_count(&self, name: &str) -> Result<u64> {
        let rows = match self.engine() {
            // `name` passed check_name, so it is safe inside the quotes.
            Engine::Mariadb | Engine::Mysql => self.query(
                None,
                &format!(
                    "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='{name}'"
                ),
            )?,
            Engine::Postgres => self.query(
                Some(name),
                "SELECT COUNT(*) FROM pg_tables WHERE schemaname NOT IN ('pg_catalog','information_schema')",
            )?,
        };
        rows.first()
            .and_then(|r| r.parse().ok())
            .context("could not count the tables")
    }

    /// Plain SQL that `restore` can load over an existing database. Written next to `file` first, so a
    /// failed dump leaves nothing that looks like a backup.
    fn backup(&self, name: &str, file: &Path) -> Result<u64> {
        if file.exists() {
            bail!(
                "{} already exists; pick another file with --output",
                file.display()
            );
        }
        if !self.exists(name)? {
            coded!(NOT_FOUND, "no database named {name}. Fix: litenv db list");
        }
        if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut part = file.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let e = self.engine();
        let port = e.port().to_string();
        let mut cmd = match e {
            Engine::Mariadb | Engine::Mysql => {
                let dump = if e == Engine::Mysql {
                    "mysqldump"
                } else {
                    "mariadb-dump"
                };
                let mut c = Command::new(self.0.bin.join(paths::exe(dump)));
                c.args(["--no-defaults", "--protocol=tcp", "-h", "127.0.0.1"])
                    .args(["-P", &port, "-u", e.user()])
                    .args([
                        "--single-transaction",
                        "--routines",
                        "--events",
                        "--hex-blob",
                    ])
                    .arg(format!("--result-file={}", part.display()))
                    .arg(name);
                c
            }
            Engine::Postgres => {
                let mut c = Command::new(self.0.bin.join(paths::exe("pg_dump")));
                c.args(["-w", "-h", "127.0.0.1", "-p", &port, "-U", e.user()])
                    .args(["--clean", "--if-exists", "--no-owner", "-f"])
                    .arg(&part)
                    .arg(name);
                c
            }
        };
        if let Err(err) = run(&mut cmd) {
            let _ = fs::remove_file(&part);
            return Err(err);
        }
        fs::rename(&part, file)?;
        Ok(fs::metadata(file)?.len())
    }

    fn restore(&self, name: &str, file: &Path) -> Result<()> {
        let mut cmd = self.client(Some(name));
        match self.engine() {
            Engine::Mariadb => {
                // --sandbox: statements in the file cannot run programs or read other files.
                cmd.arg("--sandbox").stdin(Stdio::from(File::open(file)?));
            }
            Engine::Mysql => {
                // MySQL has no --sandbox; --binary-mode turns off the client's own commands (\!, source).
                cmd.arg("--binary-mode")
                    .stdin(Stdio::from(File::open(file)?));
            }
            Engine::Postgres => {
                cmd.args(["-q", "--single-transaction", "-f"]).arg(file);
            }
        }
        run(&mut cmd)?;
        Ok(())
    }
}

fn run(cmd: &mut Command) -> Result<String> {
    let exe = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.output().with_context(|| format!("running {exe}"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn quote(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Mariadb | Engine::Mysql => format!("`{name}`"),
        Engine::Postgres => format!("\"{name}\""),
    }
}

fn is_system(engine: Engine, name: &str) -> bool {
    let own: &[&str] = match engine {
        Engine::Mariadb | Engine::Mysql => {
            &["mysql", "information_schema", "performance_schema", "sys"]
        }
        Engine::Postgres => &["postgres", "template0", "template1"],
    };
    own.iter().any(|d| d.eq_ignore_ascii_case(name))
}

/// The name goes into SQL and onto a command line, so the charset is strict.
fn check_name(engine: Engine, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        bail!("database name '{name}' may only use letters, digits, '_' and '-' (at most 63)");
    }
    if is_system(engine, name) {
        bail!(
            "'{name}' is a system database of {}; litenv leaves it alone",
            engine.name()
        );
    }
    Ok(())
}

/// `my-app` -> `my_app`, so the name needs no quoting in application code.
pub(crate) fn name_for_project(project: &str) -> String {
    project
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(63)
        .collect()
}

fn project() -> Result<Option<config::Project>> {
    config::find_file().map(|p| config::load(&p)).transpose()
}

/// The server to use when nothing names one: MariaDB, else the only one installed.
fn default_engine(installed: &[Engine]) -> Result<Engine> {
    if installed.contains(&Engine::Mariadb) {
        return Ok(Engine::Mariadb);
    }
    match installed {
        [one] => Ok(*one),
        [] => coded!(
            NOT_INSTALLED,
            "no database server is installed. Fix: litenv install mariadb"
        ),
        _ => bail!("which database server? Pass --engine mysql or --engine postgres"),
    }
}

fn installed_engines() -> Result<Vec<Engine>> {
    let mut found = Vec::new();
    for e in [Engine::Mariadb, Engine::Mysql, Engine::Postgres] {
        if crate::install::installed_newest(e.name(), None)?.is_some() {
            found.push(e);
        }
    }
    Ok(found)
}

/// `--engine`, else the project's `[db] engine`, else MariaDB; then make sure that server is up.
fn server(flag: Option<&str>, project: Option<&config::Project>) -> Result<Server> {
    let cfg = project.and_then(|p| p.db.as_ref());
    let name = match flag.or(cfg.map(|d| d.engine.as_str())) {
        Some(name) => name,
        None => default_engine(&installed_engines()?)?.name(),
    };
    let engine = Engine::from_name(name)
        .with_context(|| format!("litenv runs mariadb, mysql and postgres, not '{name}'"))?;
    let version = cfg
        .filter(|d| d.engine == engine.name())
        .and_then(|d| d.version.as_deref());
    let home = paths::home()?;
    // Only for starting the server: a long backup must not hold up other commands.
    let _lock = crate::proc::lock(&home)?;
    Ok(Server(db::start(
        &home,
        &Supervisor::new(&home),
        engine,
        version,
    )?))
}

/// A new, empty database for an app being created: an existing one is left alone.
pub(crate) fn create_new(engine: Engine, database: &str) -> Result<()> {
    check_name(engine, database)?;
    if !server(Some(engine.name()), None)?.create(database)? {
        bail!(
            "the database '{database}' exists already; pick another name, or remove it with `litenv db drop {database} --yes --engine {}`",
            engine.name()
        );
    }
    Ok(())
}

/// Load an imported dump into a database that holds nothing yet. False: it has tables and was left alone.
pub(crate) fn restore_into_empty(engine: Engine, database: &str, file: &Path) -> Result<bool> {
    check_name(engine, database)?;
    let db = server(Some(engine.name()), None)?;
    if !db.create(database)? && db.table_count(database)? > 0 {
        return Ok(false);
    }
    db.restore(database, file)?;
    Ok(true)
}

/// The given name, or the project's.
fn target(name: Option<String>, project: Option<&config::Project>) -> Result<String> {
    name.or_else(|| project.map(|p| name_for_project(&p.name)))
        .context("give a database name (there is no litenv.toml here to take it from)")
}

/// `.env` follows the project's own database only: making another one must not repoint the app.
fn is_own_database(name: &str, project: Option<&config::Project>) -> bool {
    project.is_some_and(|p| name_for_project(&p.name) == name)
}

/// The project's own database must not be one that another project works with. A database asked for by
/// another name is the person's own choice.
fn guard_own(
    engine: Engine,
    name: &str,
    project: Option<&config::Project>,
    claim: bool,
) -> Result<()> {
    let own = project.is_some_and(|p| name_for_project(&p.name).eq_ignore_ascii_case(name));
    let Some(file) = config::find_file().filter(|_| own) else {
        return Ok(());
    };
    let dir = file.parent().context("project folder")?;
    let home = paths::home()?;
    let _lock = crate::proc::lock(&home)?;
    crate::projects::check_database_free(&home, engine.name(), name, dir)?;
    if claim {
        crate::projects::claim_database(&home, engine.name(), name, dir)?;
    }
    Ok(())
}

/// `<home>/backups/<engine>/<name>-YYYYMMDD-HHMMSS.sql` (UTC).
fn default_backup(home: &Path, engine: Engine, name: &str, t: OffsetDateTime) -> PathBuf {
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    );
    home.join("backups")
        .join(engine.name())
        .join(format!("{name}-{stamp}.sql"))
}

pub fn run_action(action: Action, engine: Option<&str>, json_out: bool) -> Result<()> {
    let project = project()?;
    let project = project.as_ref();
    let db = server(engine, project)?;
    let e = db.engine();
    let (mut value, human): (Value, String) = match action {
        Action::Create { name, write_env } => {
            let name = target(name, project)?;
            check_name(e, &name)?;
            guard_own(e, &name, project, true)?;
            let created = db.create(&name)?;
            let file = config::find_file();
            let dir = match &file {
                Some(file) => file.parent().context("project folder")?.to_path_buf(),
                None => std::env::current_dir()?,
            };
            // So that `up` starts this server from now on.
            let mut config_written = false;
            if let Some(file) = &file
                && project.is_some_and(|p| p.db.is_none())
            {
                let text = std::fs::read_to_string(file)
                    .with_context(|| format!("reading {}", file.display()))?;
                let new = config::set_tool_version(&text, e.name(), None)?;
                std::fs::write(file, new).with_context(|| format!("writing {}", file.display()))?;
                config_written = true;
            }
            let asked = write_env
                || (is_own_database(&name, project)
                    && project
                        .and_then(|p| p.db.as_ref())
                        .is_some_and(|d| d.write_env && d.engine == e.name()));
            let env_written = asked && dotenv::write(&dir, e, &name)?;
            let mut text = if created {
                format!("created database {name}")
            } else {
                format!("database {name} already exists")
            };
            if config_written {
                text.push_str(&format!(
                    "\nadded [db] engine = \"{}\" to litenv.toml",
                    e.name()
                ));
            }
            // The app opens what .env says, whatever was created here.
            let lines = (!env_written && is_own_database(&name, project))
                .then(|| dotenv::lines_to_change(&dir, e, &name))
                .flatten();
            if env_written {
                text.push_str("\nwrote the connection to .env");
            } else if write_env {
                text.push_str("\nthere is no .env here to write to");
            } else if let Some(lines) = &lines {
                text.push_str("\n.env does not use it yet. Set these lines, or run `litenv db create --write-env`:");
                for line in lines {
                    text.push_str(&format!("\n  {line}"));
                }
            }
            let mut value = json!({ "database": name, "created": created,
                "env_written": env_written, "config_written": config_written });
            if let Some(lines) = lines {
                value["env_lines"] = json!(lines);
            }
            (value, text)
        }
        Action::Drop { name, yes } => {
            check_name(e, &name)?;
            guard_own(e, &name, project, false)?;
            if !yes && db.exists(&name)? {
                coded!(
                    NEEDS_CONFIRMATION,
                    "dropping {name} destroys its data. Back it up with `litenv db backup {name}`, then run again with --yes"
                );
            }
            let dropped = db.drop(&name)?;
            (
                json!({ "database": name, "dropped": dropped }),
                if dropped {
                    format!("dropped database {name}")
                } else {
                    format!("no database named {name}")
                },
            )
        }
        Action::Backup { name, output } => {
            let name = target(name, project)?;
            check_name(e, &name)?;
            let file = match output {
                Some(f) => f,
                None => default_backup(&paths::home()?, e, &name, OffsetDateTime::now_utc()),
            };
            let bytes = db.backup(&name, &file)?;
            (
                json!({ "database": name, "file": file, "bytes": bytes }),
                format!("backed up {name} to {} ({bytes} bytes)", file.display()),
            )
        }
        Action::Restore { file, name, yes } => {
            let name = target(name, project)?;
            check_name(e, &name)?;
            if !file.is_file() {
                bail!("no such file: {}", file.display());
            }
            guard_own(e, &name, project, true)?;
            let created = db.create(&name)?;
            if !created && !yes && db.table_count(&name)? > 0 {
                coded!(
                    NEEDS_CONFIRMATION,
                    "{name} already has tables, which a restore overwrites. Back it up first, then run again with --yes"
                );
            }
            db.restore(&name, &file)?;
            let tables = db.table_count(&name)?;
            (
                json!({ "database": name, "file": file, "created": created, "tables": tables }),
                format!("restored {name} from {} ({tables} tables)", file.display()),
            )
        }
        Action::List => {
            let all = db.databases()?;
            let text = if all.is_empty() {
                "no databases yet (run `litenv db create`)".to_string()
            } else {
                all.join("\n")
            };
            (json!({ "databases": all }), text)
        }
    };
    if json_out {
        value["ok"] = json!(true);
        value["engine"] = json!(e.name());
        value["server"] = json!(if db.0.fresh { "started" } else { "running" });
        println!("{value}");
    } else {
        println!("{human}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_break_out_of_sql_or_the_command_line() {
        let long = "a".repeat(64);
        for bad in [
            "",
            "a;b",
            "a`b",
            "a\"b",
            "a b",
            "--help",
            "a=b",
            long.as_str(),
        ] {
            assert!(check_name(Engine::Mariadb, bad).is_err(), "{bad}");
        }
        assert!(check_name(Engine::Mariadb, "my_app-2").is_ok());
    }

    #[test]
    fn system_databases_are_protected() {
        assert!(check_name(Engine::Mariadb, "MySQL").is_err());
        assert!(check_name(Engine::Postgres, "postgres").is_err());
        assert!(check_name(Engine::Postgres, "mysql").is_ok());
    }

    #[test]
    fn backup_files_are_timestamped_per_engine() {
        let f = default_backup(
            Path::new("h"),
            Engine::Postgres,
            "shop",
            OffsetDateTime::UNIX_EPOCH,
        );
        assert!(f.ends_with("backups/postgres/shop-19700101-000000.sql"));
    }

    #[test]
    fn the_project_name_becomes_a_plain_identifier() {
        assert_eq!(name_for_project("My-Shop new"), "my_shop_new");
    }
}
