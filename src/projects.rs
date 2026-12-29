//! `litenv projects`: the project folders LitEnv has seen, and what is running in each. `up`, `init` and
//! `import` add to the list. It only remembers folders; every setting stays in the project's litenv.toml.

use crate::proc::Supervisor;
use crate::{config, hosts, paths, stack, tls};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Add a project folder (default: the current one)
    Add { path: Option<PathBuf> },
    /// Take a folder off the list. Nothing in it is changed
    Forget { path: PathBuf },
}

fn list_file(home: &Path) -> PathBuf {
    home.join("conf").join("projects.json")
}

/// A damaged list counts as empty: it is only a convenience and fills up again.
fn load(home: &Path) -> Vec<PathBuf> {
    fs::read(list_file(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(home: &Path, list: &[PathBuf]) -> Result<()> {
    let file = list_file(home);
    fs::create_dir_all(home.join("conf"))?;
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_string_pretty(list)?)?;
    fs::rename(&tmp, &file).with_context(|| format!("writing {}", file.display()))
}

/// Returns false if it was on the list already.
pub fn remember(home: &Path, dir: &Path) -> Result<bool> {
    let mut list = load(home);
    if list.iter().any(|p| paths::same(p, dir)) {
        return Ok(false);
    }
    list.push(dir.to_path_buf());
    save(home, &list)?;
    Ok(true)
}

fn forget(home: &Path, dir: &Path) -> Result<bool> {
    let mut list = load(home);
    let before = list.len();
    list.retain(|p| !paths::same(p, dir));
    if list.len() == before {
        return Ok(false);
    }
    save(home, &list)?;
    Ok(true)
}

/// The litenv.toml of a folder that is on the list; no other file can be asked for.
pub fn file_text(home: &Path, dir: &Path) -> Result<String> {
    if !load(home).iter().any(|p| paths::same(p, dir)) {
        bail!("{} is not on the project list", dir.display());
    }
    let file = dir.join(config::FILE_NAME);
    fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))
}

fn describe(home: &Path, sup: &Supervisor, dir: &Path, linked: &[String], trusted: bool) -> Value {
    let folder = dir
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let file = dir.join(config::FILE_NAME);
    let project = if file.is_file() {
        config::load(&file).map_err(|e| format!("{e:#}"))
    } else {
        Err(format!("there is no {} in this folder", config::FILE_NAME))
    };
    let p = match project {
        Ok(p) => p,
        Err(error) => {
            return json!({ "path": dir, "name": folder, "state": "error", "error": error });
        }
    };
    let (state, services) = match stack::site_state(home, sup, &p.domain, dir) {
        Ok(s) => s,
        Err(e) => {
            return json!({ "path": dir, "name": p.name, "state": "error", "error": format!("{e:#}") });
        }
    };
    let https = trusted && p.domain.ends_with(".test");
    json!({
        "path": dir,
        "name": p.name,
        "domain": p.domain,
        "url": format!("{}://{}", if https { "https" } else { "http" }, p.domain),
        "state": state,
        "services": services,
        "app": p.app.is_some(),
        "php": p.php.map(|c| c.version),
        "db": p.db.map(|d| json!({ "engine": d.engine, "version": d.version })),
        "linked": linked.iter().any(|d| d.eq_ignore_ascii_case(&p.domain)),
    })
}

/// Every known project, by name. `trusted`: Windows trusts this home's CA.
pub fn collect(home: &Path, trusted: bool) -> Vec<Value> {
    let sup = Supervisor::new(home);
    let linked = hosts::linked_domains().unwrap_or_default();
    let mut all: Vec<Value> = load(home)
        .iter()
        .map(|dir| describe(home, &sup, dir, &linked, trusted))
        .collect();
    all.sort_by_key(|p| p["name"].as_str().unwrap_or("").to_lowercase());
    all
}

pub fn ca_trusted(home: &Path) -> bool {
    tls::ca_name_on_disk(home)
        .ok()
        .flatten()
        .is_some_and(|name| tls::is_trusted(&name).unwrap_or(false))
}

pub fn run(action: Option<Action>, json_out: bool) -> Result<()> {
    let home = paths::home()?;
    let note = match action {
        None => None,
        Some(Action::Add { path }) => {
            let given = path.unwrap_or_else(|| PathBuf::from("."));
            let dir: PathBuf = std::path::absolute(&given)?.components().collect();
            if !dir.is_dir() {
                bail!("{} is not a folder", dir.display());
            }
            if !dir.join(config::FILE_NAME).is_file() {
                crate::error::coded!(
                    NO_PROJECT,
                    "{} has no {}. Run `litenv init` there first",
                    dir.display(),
                    config::FILE_NAME
                );
            }
            Some(if remember(&home, &dir)? {
                format!("added {}", dir.display())
            } else {
                format!("{} is on the list already", dir.display())
            })
        }
        Some(Action::Forget { path }) => {
            let dir: PathBuf = std::path::absolute(&path)?.components().collect();
            if !forget(&home, &dir)? {
                crate::error::coded!(NOT_FOUND, "{} is not on the list", dir.display());
            }
            Some(format!("removed {} from the list", dir.display()))
        }
    };
    let all = collect(&home, ca_trusted(&home));
    if json_out {
        println!("{}", json!({ "ok": true, "projects": all }));
        return Ok(());
    }
    if let Some(note) = note {
        println!("{note}");
        return Ok(());
    }
    if all.is_empty() {
        println!("no projects yet (`litenv init` in a project folder adds it)");
    }
    for p in &all {
        let text = |k: &str| p[k].as_str().unwrap_or("").to_string();
        println!(
            "{:<8} {:<20} {}\n         {}",
            text("state"),
            text("name"),
            p["url"].as_str().or(p["error"].as_str()).unwrap_or(""),
            text("path")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_remembered_once_and_can_be_forgotten() {
        let h = tempfile::tempdir().unwrap();
        let p = tempfile::tempdir().unwrap();
        assert!(remember(h.path(), p.path()).unwrap());
        let shouting = p.path().to_string_lossy().to_uppercase();
        assert!(!remember(h.path(), Path::new(&shouting)).unwrap());
        assert_eq!(load(h.path()).len(), 1);
        assert!(forget(h.path(), Path::new(&shouting)).unwrap());
        assert!(!forget(h.path(), p.path()).unwrap());
        fs::write(list_file(h.path()), "{broken").unwrap();
        assert!(load(h.path()).is_empty());
    }

    #[test]
    fn a_broken_or_missing_project_does_not_hide_the_others() {
        let h = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        for (name, toml) in [
            ("a", "name='a'\ndomain='a.test'\n"),
            ("b", "name="),
            ("c", ""),
        ] {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(config::FILE_NAME), toml).unwrap();
            remember(h.path(), &dir).unwrap();
        }
        fs::remove_dir_all(root.path().join("c")).unwrap();
        let all = collect(h.path(), true);
        let states: Vec<_> = all.iter().map(|p| p["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["stopped", "error", "error"]);
        assert_eq!(all[0]["url"], "https://a.test");
        assert!(all[1]["error"].as_str().unwrap().contains("litenv.toml"));
    }
}
