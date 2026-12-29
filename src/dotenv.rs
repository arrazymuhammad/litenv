//! Writing the database connection into a project's `.env` (only when `[db] write_env = true`).
//! Every other line is kept as it is.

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
    fn a_missing_env_file_is_not_created() {
        let d = tempfile::tempdir().unwrap();
        assert!(!write(d.path(), Engine::Mariadb, "x").unwrap());
        assert!(!d.path().join(".env").exists());
    }
}
