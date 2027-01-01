//! A project's own database settings: `.env` (and WordPress's `wp-config.php`) as the app reads them, and
//! writing the connection into `.env` (only when `[db] write_env = true`, keeping every other line).

use crate::db::Engine;
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// The keys Laravel reads. `database` has passed the name check, so no value needs quoting.
fn entries(engine: Engine, database: &str) -> [(&'static str, String); 6] {
    let connection = match engine {
        Engine::Mariadb => "mariadb",
        Engine::Mysql => "mysql",
        Engine::Postgres => "pgsql",
    };
    [
        ("DB_CONNECTION", connection.to_string()),
        ("DB_HOST", "127.0.0.1".to_string()),
        ("DB_PORT", engine.port().to_string()),
        ("DB_DATABASE", database.to_string()),
        ("DB_USERNAME", engine.user().to_string()),
        ("DB_PASSWORD", String::new()),
    ]
}

/// Replace the lines that set these keys, add the ones that are missing.
fn merge(text: &str, set: &[(&str, String)]) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut seen = vec![false; set.len()];
    let mut out: Vec<String> = text
        .lines()
        .map(|line| {
            let key = line.split_once('=').map(|(k, _)| k.trim());
            match set.iter().position(|(k, _)| Some(*k) == key) {
                Some(i) => {
                    seen[i] = true;
                    format!("{}={}", set[i].0, set[i].1)
                }
                None => line.to_string(),
            }
        })
        .collect();
    for (i, (key, value)) in set.iter().enumerate() {
        if !seen[i] {
            out.push(format!("{key}={value}"));
        }
    }
    out.join(eol) + eol
}

/// A database on this PC's servers that a project's own files name. That is what its app opens, whatever
/// litenv.toml says.
pub struct Named {
    /// The servers that could be meant: MariaDB and MySQL share a port and a protocol.
    pub engines: &'static [Engine],
    pub database: String,
    pub file: &'static str,
}

/// The database name a new Laravel app comes with: unrelated apps have it without meaning to share.
pub const PLACEHOLDER: &str = "laravel";

/// Laravel's `APP_KEY`, made anew for every app and kept by a copy of one.
pub fn app_key(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join(".env")).ok()?;
    value(&text, "APP_KEY").filter(|k| !k.is_empty())
}

const MYSQL_LIKE: &[Engine] = &[Engine::Mariadb, Engine::Mysql];

fn local(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "" | "127.0.0.1" | "localhost" | "::1"
    )
}

/// The value of `key` in a `.env`. The last line that sets it counts.
fn value(text: &str, key: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (k, v) = line.split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let v = v.trim();
        Some(match v.chars().next() {
            Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or("").to_string(),
            _ => v.split(" #").next().unwrap_or("").trim().to_string(),
        })
    })
}

fn from_env(text: &str) -> Option<Named> {
    let get = |key: &str| value(text, key).unwrap_or_default();
    let port = get("DB_PORT");
    let engines: &[Engine] = match get("DB_CONNECTION").as_str() {
        "pgsql" | "postgres" => &[Engine::Postgres],
        "mysql" | "mariadb" => MYSQL_LIKE,
        "" if port == "5432" => &[Engine::Postgres],
        "" => MYSQL_LIKE,
        _ => return None,
    };
    let ours = port.is_empty() || port == engines[0].port().to_string();
    let database = get("DB_DATABASE");
    (ours && local(&get("DB_HOST")) && !database.is_empty()).then_some(Named {
        engines,
        database,
        file: ".env",
    })
}

/// The second quoted text of `define( 'KEY', 'value' );`.
fn defined(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("define")?;
        let mut quoted = rest.split(['\'', '"']).skip(1).step_by(2);
        (quoted.next()? == key).then(|| quoted.next().unwrap_or("").to_string())
    })
}

fn from_wp_config(text: &str) -> Option<Named> {
    let host = defined(text, "DB_HOST").unwrap_or_default();
    let (host, port) = match host.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.to_string()),
        _ => (host, String::new()),
    };
    let database = defined(text, "DB_NAME")?;
    let ours = port.is_empty() || port == Engine::Mariadb.port().to_string();
    (ours && local(&host) && !database.is_empty()).then_some(Named {
        engines: MYSQL_LIKE,
        database,
        file: "wp-config.php",
    })
}

/// The databases the files in `dir` point at. `root` is the web root, where WordPress may sit.
pub fn named(dir: &Path, root: &str) -> Vec<Named> {
    let read = |p: std::path::PathBuf| fs::read_to_string(p).ok();
    let env = read(dir.join(".env")).and_then(|t| from_env(&t));
    let wp = [dir.to_path_buf(), dir.join(root)]
        .into_iter()
        .find_map(|d| read(d.join("wp-config.php")))
        .and_then(|t| from_wp_config(&t));
    env.into_iter().chain(wp).collect()
}

/// The server the `.env` in `dir` asks for, when it is one on this PC at its usual port. MySQL and
/// MariaDB both come back as MariaDB: either serves the other's app.
pub fn connection(dir: &Path) -> Option<Engine> {
    let text = fs::read_to_string(dir.join(".env")).ok()?;
    let get = |key: &str| value(&text, key).unwrap_or_default();
    let engine = match get("DB_CONNECTION").as_str() {
        "mysql" | "mariadb" => Engine::Mariadb,
        "pgsql" => Engine::Postgres,
        _ => return None,
    };
    let port = get("DB_PORT");
    (local(&get("DB_HOST")) && (port.is_empty() || port == engine.port().to_string()))
        .then_some(engine)
}

/// What to put into the `.env` so that the app opens `database`. `None`: it does already, or the file
/// has no database setting at all.
pub fn lines_to_change(dir: &Path, engine: Engine, database: &str) -> Option<Vec<String>> {
    let text = fs::read_to_string(dir.join(".env")).ok()?;
    value(&text, "DB_CONNECTION")?;
    let uses_it =
        from_env(&text).is_some_and(|n| n.engines.contains(&engine) && n.database == database);
    (!uses_it).then(|| {
        entries(engine, database)
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect()
    })
}

/// Returns false when the project has no `.env`: it is never created from nothing.
pub fn write(project_dir: &Path, engine: Engine, database: &str) -> Result<bool> {
    let path = project_dir.join(".env");
    if !path.is_file() {
        return Ok(false);
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    fs::write(&path, merge(&text, &entries(engine, database)))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_database_keys_change() {
        let old =
            "APP_KEY=base64:abc=\r\n# DB_HOST=commented\r\nDB_HOST=db\r\nDB_PASSWORD=secret\r\n";
        let new = merge(old, &entries(Engine::Postgres, "shop"));
        assert!(new.starts_with(
            "APP_KEY=base64:abc=\r\n# DB_HOST=commented\r\nDB_HOST=127.0.0.1\r\nDB_PASSWORD=\r\n"
        ));
        assert!(new.contains("DB_CONNECTION=pgsql\r\n") && new.contains("DB_DATABASE=shop\r\n"));
        assert_eq!(new.matches("DB_HOST=127").count(), 1);
    }

    #[test]
    fn the_env_file_says_which_server_and_what_is_left_to_change() {
        let d = tempfile::tempdir().unwrap();
        let env = |text: &str| fs::write(d.path().join(".env"), text).unwrap();
        env("DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\n");
        assert_eq!(connection(d.path()), Some(Engine::Mariadb));
        env("DB_CONNECTION=pgsql\n");
        assert_eq!(connection(d.path()), Some(Engine::Postgres));
        env("DB_CONNECTION=mysql\nDB_HOST=db.example.com\n");
        assert_eq!(connection(d.path()), None);
        env("DB_CONNECTION=sqlite\n");
        assert_eq!(connection(d.path()), None);
        let lines = lines_to_change(d.path(), Engine::Mariadb, "shop").unwrap();
        assert!(lines.contains(&"DB_DATABASE=shop".to_string()));
        env("DB_CONNECTION=mariadb\nDB_DATABASE=shop\n");
        assert_eq!(lines_to_change(d.path(), Engine::Mariadb, "shop"), None);
        env("APP_NAME=x\n");
        assert_eq!(lines_to_change(d.path(), Engine::Mariadb, "shop"), None);
    }

    #[test]
    fn a_missing_env_file_is_not_created() {
        let d = tempfile::tempdir().unwrap();
        assert!(!write(d.path(), Engine::Mariadb, "x").unwrap());
        assert!(!d.path().join(".env").exists());
    }
}
