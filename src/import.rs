//! `litenv import laragon`. Reads a Laragon folder and writes a `litenv.toml` into each project
//! that has none. Laragon's own files are only read. Without `--apply` no project is touched; database
//! dumps (`--databases`) go to the LitEnv home either way, and with `--apply` they are also loaded into
//! LitEnv's MariaDB. Laragon's data folder is never used.

use crate::db::Engine;
use crate::proc::Supervisor;
use crate::{config, dbcmd, paths, stack};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `[php] Version=php-8.3.16-Win32-vs16-x64` in usr/laragon.ini -> `8.3`.
fn php_series(ini: &str) -> Option<String> {
    let mut in_php = false;
    for line in ini.lines().map(str::trim) {
        if line.starts_with('[') {
            in_php = line.eq_ignore_ascii_case("[php]");
        } else if in_php && let Some(v) = line.strip_prefix("Version=") {
            let v = v.strip_prefix("php-")?.split('-').next()?;
            let mut parts = v.split('.');
            let (a, b) = (parts.next()?, parts.next()?);
            let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
            return (digits(a) && digits(b)).then(|| format!("{a}.{b}"));
        }
    }
    None
}

fn uses_mysql(env: &str) -> bool {
    env.lines().any(|l| {
        matches!(
            l.trim().strip_prefix("DB_CONNECTION="),
            Some("mysql" | "mariadb")
        )
    })
}

struct Found {
    name: String,
    dir: PathBuf,
    /// `None`: nothing to serve here.
    config: Option<String>,
    note: &'static str,
}

fn inspect(dir: PathBuf, name: String, php: &str) -> Found {
    let skip = |dir, name, note| Found {
        name,
        dir,
        config: None,
        note,
    };
    if dir.join(config::FILE_NAME).exists() {
        return skip(dir, name, "has a litenv.toml already");
    }
    let Some(root) = config::root_for(&dir) else {
        return skip(dir, name, "no index.php or public/index.php");
    };
    // Laragon's auto vhost names a site after its folder; keep that.
    let Some(domain) = config::domain_for(&name) else {
        return skip(dir, name, "the folder name cannot become a domain");
    };
    let project = domain.trim_end_matches(".test");
    let mut toml = format!(
        "# Imported from Laragon\nname = \"{project}\"\ndomain = \"{domain}\"\nroot = \"{root}\"\n\n[php]\nversion = \"{php}\"\n"
    );
    if fs::read_to_string(dir.join(".env")).is_ok_and(|e| uses_mysql(&e)) {
        toml.push_str("\n[db]\nengine = \"mariadb\"\n");
    }
    Found {
        name,
        dir,
        config: Some(toml),
        note: "",
    }
}

fn scan(root: &Path) -> Result<Vec<Found>> {
    let www = root.join("www");
    if !www.is_dir() {
        bail!(
            "{} is not a Laragon folder (no www inside). Pass --root <folder>",
            root.display()
        );
    }
    let php = fs::read_to_string(root.join("usr").join("laragon.ini"))
        .ok()
        .and_then(|ini| php_series(&ini))
        .unwrap_or_else(|| "8.3".into());
    let mut found = Vec::new();
    for entry in fs::read_dir(&www)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            found.push(inspect(entry.path(), name, &php));
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// The newest `<root>/bin/mysql/*/bin/<exe>`: Laragon's own client matches its server.
fn mysql_tool(root: &Path, exe: &str) -> Result<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(root.join("bin").join("mysql"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("bin").join(exe))
        .filter(|p| p.is_file())
        .collect();
    all.sort();
    all.pop()
        .with_context(|| format!("no {exe} under {}\\bin\\mysql", root.display()))
}

/// Dump every user database of the running MySQL to `<litenv home>/backups/laragon/`.
fn dump_databases(root: &Path, port: u16) -> Result<Vec<Value>> {
    let port = port.to_string();
    let base = [
        "--no-defaults",
        "--protocol=tcp",
        "-h",
        "127.0.0.1",
        "-u",
        "root",
        "-P",
    ];
    let list = Command::new(mysql_tool(root, "mysql.exe")?)
        .args(base)
        .arg(&port)
        .args(["--batch", "--skip-column-names", "-e", "SHOW DATABASES"])
        .output()?;
    if !list.status.success() {
        bail!(
            "cannot list Laragon's databases; start MySQL in Laragon first ({})",
            String::from_utf8_lossy(&list.stderr).trim()
        );
    }
    let dir = dump_dir()?;
    fs::create_dir_all(&dir)?;
    let dump = mysql_tool(root, "mysqldump.exe")?;
    let mut done = Vec::new();
    for db in String::from_utf8_lossy(&list.stdout).lines().map(str::trim) {
        let system = ["mysql", "information_schema", "performance_schema", "sys"];
        let plain = !db.is_empty()
            && !db.starts_with('-')
            && !db.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']);
        if !plain || system.iter().any(|s| s.eq_ignore_ascii_case(db)) {
            continue;
        }
        let file = dir.join(format!("{db}.sql"));
        let result = if file.exists() {
            Err("the file exists already; move it to dump again".to_string())
        } else {
            let part = dir.join(format!("{db}.sql.part"));
            let out = Command::new(&dump)
                .args(base)
                .arg(&port)
                .args([
                    "--single-transaction",
                    "--routines",
                    "--events",
                    "--hex-blob",
                ])
                .arg(format!("--result-file={}", part.display()))
                .arg(db)
                .output()?;
            if out.status.success() {
                fs::rename(&part, &file).map_err(|e| e.to_string())
            } else {
                let _ = fs::remove_file(&part);
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        };
        done.push(match result {
            Ok(()) => json!({ "database": db, "ok": true, "file": file }),
            Err(e) => json!({ "database": db, "ok": false, "file": file, "error": e }),
        });
    }
    Ok(done)
}

fn dump_dir() -> Result<PathBuf> {
    Ok(paths::home()?.join("backups").join("laragon"))
}

/// The dumps an earlier run left, by database name.
fn dumps_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut all: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "sql"))
        .filter_map(|p| Some((p.file_stem()?.to_str()?.to_string(), p.clone())))
        .collect();
    all.sort();
    all
}

/// Dump from Laragon when its server answers, then (`--apply`) load the dumps into LitEnv.
fn databases(o: &Options) -> Result<Vec<Value>> {
    let home = paths::home()?;
    let sup = Supervisor::new(&home);
    // LitEnv's own server looks the same from outside: dumping it would pass its data off as Laragon's.
    let own = sup.running("mariadb")?.is_some() || sup.running("mysql")?.is_some();
    let mut dumps = dumps_in(&dump_dir()?);
    let mut done = Vec::new();
    if !own && (dumps.is_empty() || stack::port_busy(o.port)) {
        done = dump_databases(&o.root, o.port)?;
        dumps = dumps_in(&dump_dir()?);
    } else if dumps.is_empty() {
        bail!(
            "LitEnv's own database server is running, so Laragon's cannot be read. Run `litenv down --all`, start MySQL in Laragon and try again"
        );
    }
    if !o.apply {
        return Ok(done);
    }
    // Both servers want port 3306: with Laragon's on it, loading waits for a second run.
    let blocked = !own && stack::port_busy(Engine::Mariadb.port());
    for (name, file) in dumps {
        let at = done.iter().position(|d| d["database"] == name.as_str());
        let at = at.unwrap_or_else(|| {
            done.push(json!({ "database": name, "ok": true, "file": file }));
            done.len() - 1
        });
        let entry = &mut done[at];
        // A failed dump leaves the file of an earlier run, which is still worth loading.
        let (restored, error) = if blocked {
            (
                false,
                Some("not loaded yet: stop Laragon, then run the same command again".to_string()),
            )
        } else {
            match dbcmd::restore_into_empty(Engine::Mariadb, &name, &file) {
                Ok(true) => (true, None),
                Ok(false) => (
                    false,
                    Some(
                        "not loaded: LitEnv's database of this name has tables already".to_string(),
                    ),
                ),
                Err(e) => (false, Some(format!("not loaded: {e:#}"))),
            }
        };
        entry["restored"] = json!(restored);
        entry["ok"] = json!(restored);
        match error {
            Some(e) => entry["error"] = json!(e),
            None => {
                entry.as_object_mut().map(|m| m.remove("error"));
            }
        }
    }
    Ok(done)
}

pub struct Options {
    pub root: PathBuf,
    pub apply: bool,
    pub databases: bool,
    pub port: u16,
}

pub fn laragon(o: Options, json_out: bool) -> Result<()> {
    let found = scan(&o.root)?;
    let mut projects = Vec::new();
    for f in &found {
        let file = f.dir.join(config::FILE_NAME);
        let action = match &f.config {
            None => "skipped",
            Some(text) if o.apply => {
                fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
                config::load(&file)?;
                crate::projects::remember(&paths::home()?, &f.dir)?;
                "written"
            }
            Some(_) => "would write",
        };
        projects.push(json!({
            "name": f.name, "path": f.dir, "action": action, "note": f.note,
        }));
    }
    let databases = if o.databases {
        databases(&o)?
    } else {
        Vec::new()
    };
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "applied": o.apply, "projects": projects, "databases": databases })
        );
        return Ok(());
    }
    for (p, f) in projects.iter().zip(&found) {
        let action = p["action"].as_str().unwrap_or("");
        let why = if f.note.is_empty() {
            String::new()
        } else {
            format!(" ({})", f.note)
        };
        println!("{action:<12} {}{why}", f.name);
    }
    for d in &databases {
        println!(
            "database     {} {}",
            d["database"].as_str().unwrap_or(""),
            d["error"].as_str().unwrap_or(if d["restored"] == true {
                "loaded into LitEnv"
            } else {
                "dumped"
            })
        );
    }
    if !o.apply {
        println!("\nno litenv.toml was written; run again with --apply");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_php_version_and_the_database() {
        let ini =
            "[apache]\nVersion=httpd-2.4\n[php]\nUpgrade=1\nVersion=php-8.3.16-Win32-vs16-x64\n";
        assert_eq!(php_series(ini).as_deref(), Some("8.3"));
        assert_eq!(php_series("[php]\nVersion=php-x\n"), None);
        assert!(uses_mysql("A=1\r\nDB_CONNECTION=mysql\r\n"));
        assert!(!uses_mysql("DB_CONNECTION=sqlite\n# DB_CONNECTION=mysql"));
    }

    #[test]
    fn only_finished_dumps_are_loaded() {
        let d = tempfile::tempdir().unwrap();
        for f in ["shop.sql", "blog.sql", "half.sql.part", "notes.txt"] {
            fs::write(d.path().join(f), "").unwrap();
        }
        let names: Vec<_> = dumps_in(d.path()).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["blog", "shop"]);
        assert!(dumps_in(&d.path().join("nope")).is_empty());
    }

    #[test]
    fn plans_only_folders_that_serve_php_and_keeps_existing_config() {
        let d = tempfile::tempdir().unwrap();
        let www = d.path().join("www");
        for dir in ["laravel/public", "plain", "assets", "done"] {
            fs::create_dir_all(www.join(dir)).unwrap();
        }
        fs::write(www.join("laravel/public/index.php"), "").unwrap();
        fs::write(www.join("laravel/.env"), "DB_CONNECTION=mysql\n").unwrap();
        fs::write(www.join("plain/index.php"), "").unwrap();
        fs::write(www.join("done/index.php"), "").unwrap();
        fs::write(www.join("done").join(config::FILE_NAME), "keep").unwrap();
        fs::write(www.join("dump.sql"), "").unwrap();
        let found = scan(d.path()).unwrap();
        let got: Vec<_> = found
            .iter()
            .map(|f| (f.name.as_str(), f.config.is_some()))
            .collect();
        assert_eq!(
            got,
            [
                ("assets", false),
                ("done", false),
                ("laravel", true),
                ("plain", true)
            ]
        );
        let laravel = found[2].config.as_deref().unwrap();
        assert!(laravel.contains("root = \"public\"") && laravel.contains("engine = \"mariadb\""));
        let project: config::Project = toml::from_str(laravel).unwrap();
        assert_eq!(project.domain, "laravel.test");
        assert!(scan(&d.path().join("nope")).is_err());
    }
}
