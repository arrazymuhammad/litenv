//! `litenv park <folder>`: every project folder directly inside it becomes a site, without `init` and `up`
//! in each. It can be run again after a new folder was added; what is up already stays as it is.

use crate::config::{self, Project};
use crate::{hosts, paths, proc, stack};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Parked sites start small: twenty of them with the usual 4 workers would be 80 PHP processes.
const WORKERS: u16 = 2;

struct Site {
    dir: PathBuf,
    /// The litenv.toml to write first, if the folder has none.
    new: Option<Project>,
    domain: String,
}

/// A subfolder that stays untouched, and why.
struct Skip {
    dir: PathBuf,
    why: String,
}

/// Looks at the subfolders without writing anything.
fn scan(folder: &Path) -> Result<(Vec<Site>, Vec<Skip>)> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(folder)
        .with_context(|| format!("reading {}", folder.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
        })
        .collect();
    dirs.sort();

    let (mut sites, mut skipped) = (Vec::new(), Vec::new());
    let mut domains: HashSet<String> = HashSet::new();
    for dir in dirs {
        let file = dir.join(config::FILE_NAME);
        let (domain, new) = if file.is_file() {
            match config::load(&file) {
                Ok(p) => (p.domain, None),
                Err(e) => {
                    skipped.push(Skip {
                        dir,
                        why: format!("{e:#}"),
                    });
                    continue;
                }
            }
        } else if config::root_for(&dir).is_none() {
            skipped.push(Skip {
                dir,
                why: "no index.php here or in public\\".into(),
            });
            continue;
        } else {
            let mut p = config::new_project(&dir)?;
            if let Some(php) = &mut p.php {
                php.workers = Some(WORKERS);
            }
            (p.domain.clone(), Some(p))
        };
        if !domains.insert(domain.to_ascii_lowercase()) {
            skipped.push(Skip {
                dir,
                why: format!("another folder here already uses {domain}"),
            });
            continue;
        }
        sites.push(Site { dir, new, domain });
    }
    Ok((sites, skipped))
}

/// Writes the litenv.toml if needed and starts the site, without touching the hosts file.
fn start(site: &Site) -> Result<String> {
    let file = site.dir.join(config::FILE_NAME);
    if let Some(project) = &site.new {
        config::write_new(&file, project)?;
    }
    let (value, _) = stack::up_file(&file, false)?;
    Ok(value["url"].as_str().unwrap_or_default().to_string())
}

pub fn run(folder: Option<&Path>, dry_run: bool, link: bool, json_out: bool) -> Result<()> {
    let given = folder.unwrap_or(Path::new("."));
    let folder: PathBuf = std::path::absolute(given)?.components().collect();
    if !folder.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    let _lock = proc::lock(&paths::home()?)?;
    let (sites, skipped) = scan(&folder)?;

    let mut rows: Vec<Value> = Vec::new();
    let mut up: Vec<String> = Vec::new();
    let mut failed = 0;
    for site in &sites {
        let mut row = json!({
            "path": site.dir, "domain": site.domain, "created": site.new.is_some() && !dry_run,
        });
        if dry_run {
            row["state"] = "planned".into();
            row["writes_config"] = site.new.is_some().into();
        } else {
            match start(site) {
                Ok(url) => {
                    row["state"] = "up".into();
                    row["url"] = url.into();
                    up.push(site.domain.clone());
                }
                Err(e) => {
                    failed += 1;
                    row["state"] = "failed".into();
                    row["error"] = format!("{e:#}").into();
                }
            }
        }
        rows.push(row);
    }
    for s in &skipped {
        rows.push(json!({ "path": s.dir, "state": "skipped", "error": s.why, "created": false }));
    }

    // All domains at once, so that Windows asks only once.
    let hosts_state = if dry_run || up.is_empty() {
        "unchanged".to_string()
    } else if !link {
        "skipped (--no-hosts)".to_string()
    } else {
        match hosts::add_all(&up) {
            Ok(true) => "linked".to_string(),
            Ok(false) => "already linked".to_string(),
            Err(e) => format!("not linked ({e:#}); run `litenv park` again and accept the prompt"),
        }
    };

    if json_out {
        let mut out =
            json!({ "ok": failed == 0, "folder": folder, "sites": rows, "hosts": hosts_state });
        if failed > 0 {
            out["error"] = format!("{failed} of {} sites did not start", sites.len()).into();
            out["code"] = crate::error::FAILED.into();
        }
        println!("{out}");
    } else {
        if rows.is_empty() {
            println!("no project folders in {}", folder.display());
        }
        for r in &rows {
            let text = |k: &str| r[k].as_str().unwrap_or("");
            let name = Path::new(text("path")).file_name().unwrap_or_default();
            let detail = [text("url"), text("error"), text("domain")]
                .into_iter()
                .find(|t| !t.is_empty())
                .unwrap_or("");
            println!(
                "{:<8} {:<20} {detail}",
                text("state"),
                name.to_string_lossy()
            );
        }
        if !dry_run && !up.is_empty() {
            println!("hosts: {hosts_state}");
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_with_a_site_are_found_and_nothing_is_written() {
        let d = tempfile::tempdir().unwrap();
        let file = |path: &str, text: &str| {
            let p = d.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        file("blog/index.php", "");
        file("shop/public/index.php", "");
        file("own/litenv.toml", "name='own'\ndomain='mine.test'\n");
        file("broken/litenv.toml", "name=");
        file("notes/readme.txt", "");
        file(".git/index.php", "");
        file("my_app/index.php", "");
        file("my-app/index.php", "");
        file("loose.php", "");

        let (sites, skipped) = scan(d.path()).unwrap();
        let domains: Vec<&str> = sites.iter().map(|s| s.domain.as_str()).collect();
        assert_eq!(
            domains,
            ["blog.test", "my-app.test", "mine.test", "shop.test"]
        );
        let names = |dir: &Path| dir.file_name().unwrap().to_string_lossy().into_owned();
        let left: Vec<String> = skipped.iter().map(|s| names(&s.dir)).collect();
        assert_eq!(left, ["broken", "my_app", "notes"]);

        let shop = sites.iter().find(|s| s.domain == "shop.test").unwrap();
        let new = shop.new.as_ref().unwrap();
        assert_eq!(new.root, "public");
        assert_eq!(new.php.as_ref().unwrap().workers, Some(WORKERS));
        assert!(
            sites.iter().any(|s| s.new.is_none()),
            "own litenv.toml is kept"
        );
        assert!(!d.path().join("blog").join(config::FILE_NAME).exists());
    }
}
