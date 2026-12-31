//! `litenv projects`: the project folders LitEnv has seen, and what is running in each. `up`, `init` and
//! `import` add to the list. It only remembers folders; every setting stays in the project's litenv.toml.

use crate::proc::Supervisor;
use crate::{config, dbcmd, dotenv, hosts, paths, phpmyadmin, stack, tls, web, webconf};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Add a project folder (default: the current one)
    Add { path: Option<PathBuf> },
    /// Take a folder that is not running off the list and free its domain and database name, so that
    /// another project may take them. Nothing in it is changed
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

/// Which folder a domain or a database name belongs to (`conf/claims.json`).
fn claims(home: &Path) -> BTreeMap<String, PathBuf> {
    fs::read(home.join("conf").join("claims.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_claims(home: &Path, claims: &BTreeMap<String, PathBuf>) -> Result<()> {
    let file = home.join("conf").join("claims.json");
    fs::create_dir_all(home.join("conf"))?;
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_string_pretty(claims)?)?;
    fs::rename(&tmp, &file).with_context(|| format!("writing {}", file.display()))
}

fn claim(home: &Path, key: String, dir: &Path) -> Result<()> {
    let mut all = claims(home);
    all.insert(key, dir.to_path_buf());
    save_claims(home, &all)
}

fn domain_key(domain: &str) -> String {
    format!("domain:{}", domain.to_ascii_lowercase())
}

fn database_key(engine: &str, database: &str) -> String {
    format!("db:{engine}:{}", database.to_ascii_lowercase())
}

pub fn claim_domain(home: &Path, domain: &str, dir: &Path) -> Result<()> {
    claim(home, domain_key(domain), dir)
}

pub fn claim_database(home: &Path, engine: &str, database: &str, dir: &Path) -> Result<()> {
    claim(home, database_key(engine, database), dir)
}

/// The folder that has `key`, if it is another one than `dir` and `still` says its litenv.toml still
/// asks for it. One that cannot be read counts as still asking. A folder that is gone asks for nothing.
fn owner(
    home: &Path,
    key: &str,
    dir: &Path,
    still: impl Fn(&config::Project) -> bool,
) -> Option<PathBuf> {
    let other = claims(home).remove(key).filter(|p| !paths::same(p, dir))?;
    let file = other.join(config::FILE_NAME);
    (file.is_file() && config::load(&file).map_or(true, |p| still(&p))).then_some(other)
}

/// Every version of a tool LitEnv runs as a site (phpMyAdmin) has a folder of its own, and the newer
/// one takes over.
fn newer_tool(home: &Path, dir: &Path, other: &Path) -> bool {
    let tool = home.join("bin").join(phpmyadmin::NAME);
    dir.starts_with(&tool) && other.starts_with(&tool)
}

/// A domain stays with its project also while that one is down, so that an address never changes what it
/// shows without anyone saying so.
pub fn check_domain_free(home: &Path, domain: &str, dir: &Path) -> Result<()> {
    let other = owner(home, &domain_key(domain), dir, |p| {
        p.domain.eq_ignore_ascii_case(domain)
    });
    let Some(other) = other else { return Ok(()) };
    if newer_tool(home, dir, &other) {
        return Ok(());
    }
    bail!(
        "{domain} belongs to the project in {0}. Give this project another `domain` in its litenv.toml. \
         If that folder should not have it any more: `litenv projects forget \"{0}\"`",
        other.display()
    )
}

/// The other folder that works with this database: by the name in its litenv.toml, or in its own files.
fn database_owner(home: &Path, engine: &str, database: &str, dir: &Path) -> Option<PathBuf> {
    let key = database_key(engine, database);
    let other = claims(home).remove(&key)?;
    owner(home, &key, dir, |p| {
        dbcmd::name_for_project(&p.name).eq_ignore_ascii_case(database)
            || dotenv::named(&other, &p.root).iter().any(|n| {
                n.database.eq_ignore_ascii_case(database)
                    && n.engines.iter().any(|e| e.name() == engine)
            })
    })
    .filter(|other| !newer_tool(home, dir, other))
}

/// The listed project with the same `APP_KEY` as `dir` whose files name this database too.
fn copied_from(home: &Path, engine: &str, database: &str, dir: &Path) -> Option<PathBuf> {
    let key = dotenv::app_key(dir)?;
    load(home).into_iter().find(|other| {
        !paths::same(other, dir)
            && dotenv::app_key(other).as_ref() == Some(&key)
            && config::load(&other.join(config::FILE_NAME)).is_ok_and(|p| {
                dotenv::named(other, &p.root).iter().any(|n| {
                    n.database.eq_ignore_ascii_case(database)
                        && n.engines.iter().any(|e| e.name() == engine)
                })
            })
    })
}

/// The same for a database that `file` in `dir` names: the app would open it.
pub fn check_named_database_free(
    home: &Path,
    engine: &str,
    database: &str,
    dir: &Path,
    file: &str,
) -> Result<()> {
    if database.eq_ignore_ascii_case(dotenv::PLACEHOLDER) {
        // Refused when it is another project's by name, or this folder is a copy of one that uses it.
        let declared = owner(home, &database_key(engine, database), dir, |p| {
            dbcmd::name_for_project(&p.name).eq_ignore_ascii_case(database)
        });
        if declared.is_none() {
            return match copied_from(home, engine, database, dir) {
                None => Ok(()),
                Some(other) => bail!(
                    "{file} here has the same APP_KEY and database '{database}' as the project in {}, \
                     so it looks like a copy. Change the database name in {file}",
                    other.display()
                ),
            };
        }
    }
    let Some(other) = database_owner(home, engine, database, dir) else {
        return Ok(());
    };
    bail!(
        "{file} here points at the {engine} database '{database}', which belongs to the project in {0}. \
         Change the database name in {file}. If that folder should not have it any more: `litenv projects forget \"{0}\"`",
        other.display()
    )
}

/// Two projects with one database would overwrite each other's tables.
pub fn check_database_free(home: &Path, engine: &str, database: &str, dir: &Path) -> Result<()> {
    let Some(other) = database_owner(home, engine, database, dir) else {
        return Ok(());
    };
    bail!(
        "the {engine} database '{database}' belongs to the project in {0}. Give this project another `name` in \
         its litenv.toml, and change the database name in its .env if it has one. If that folder should not have it any more: `litenv projects forget \"{0}\"`",
        other.display()
    )
}

/// Gives up every domain and database name of `dir`. False when it had none.
fn release(home: &Path, dir: &Path) -> Result<bool> {
    let mut all = claims(home);
    let before = all.len();
    all.retain(|_, p| !paths::same(p, dir));
    if all.len() == before {
        return Ok(false);
    }
    save_claims(home, &all)?;
    Ok(true)
}

/// The domain of a site of `dir` that has something running.
fn running_site(home: &Path, dir: &Path) -> Result<Option<String>> {
    let sup = Supervisor::new(home);
    for file in web::site_files(home) {
        let ours = webconf::project_of(&file).is_some_and(|p| paths::same(&p, dir));
        if let Some(domain) = file.file_stem().and_then(|s| s.to_str())
            && ours
            && stack::site_state(home, &sup, domain, dir)?.0 != "stopped"
        {
            return Ok(Some(domain.to_string()));
        }
    }
    Ok(None)
}

fn forget(home: &Path, dir: &Path) -> Result<bool> {
    // Its database would be free for another project while this one still writes to it.
    if let Some(domain) = running_site(home, dir)? {
        bail!(
            "{domain} is running from {}. Run `litenv down` in that folder (or `litenv down --all`) first",
            dir.display()
        );
    }
    let released = release(home, dir)?;
    let mut list = load(home);
    let before = list.len();
    list.retain(|p| !paths::same(p, dir));
    if list.len() == before {
        return Ok(released);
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
            Some(format!(
                "removed {} from the list; its domain and database name are free",
                dir.display()
            ))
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
        let mut shouting = p.path().to_string_lossy().into_owned();
        if cfg!(windows) {
            shouting = shouting.to_uppercase();
        }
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

    fn folder(root: &Path, name: &str, toml: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(config::FILE_NAME), toml).unwrap();
        dir
    }

    #[test]
    fn a_domain_of_another_project_is_refused_even_when_that_one_is_down() {
        let d = tempfile::tempdir().unwrap();
        let toml = "name = 'blog'\ndomain = 'blog.test'\n";
        let (a, b) = (folder(d.path(), "a", toml), folder(d.path(), "b", toml));
        let free = |dir: &Path| check_domain_free(d.path(), "Blog.test", dir).is_ok();
        claim_domain(d.path(), "blog.test", &a).unwrap();
        assert!(free(&a));
        assert!(!free(&b));
        // `a` took another domain, was forgotten, or is gone: the domain is free again.
        folder(d.path(), "a", "name = 'blog'\ndomain = 'old.test'\n");
        assert!(free(&b));
        folder(d.path(), "a", toml);
        assert!(!free(&b));
        forget(d.path(), &a).unwrap();
        assert!(free(&b));
        claim_domain(d.path(), "blog.test", &a).unwrap();
        fs::remove_dir_all(&a).unwrap();
        assert!(free(&b));
    }

    #[test]
    fn a_newer_phpmyadmin_takes_over() {
        let d = tempfile::tempdir().unwrap();
        let toml = "name = 'phpmyadmin'\ndomain = 'phpmyadmin.test'\n";
        let old = folder(d.path(), "bin/phpmyadmin/5.2.1", toml);
        let new = folder(d.path(), "bin/phpmyadmin/5.2.2", toml);
        claim_domain(d.path(), "phpmyadmin.test", &old).unwrap();
        assert!(check_domain_free(d.path(), "phpmyadmin.test", &new).is_ok());
        claim_database(d.path(), "mariadb", "phpmyadmin", &old).unwrap();
        assert!(check_database_free(d.path(), "mariadb", "phpmyadmin", &new).is_ok());
    }

    #[test]
    fn a_database_name_of_another_project_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let a = folder(d.path(), "a", "name = 'my-app'\ndomain = 'a.test'\n");
        let b = folder(d.path(), "b", "name = 'my_app'\ndomain = 'b.test'\n");
        let free =
            |engine: &str, dir: &Path| check_database_free(d.path(), engine, "my_app", dir).is_ok();
        claim_database(d.path(), "mariadb", "my_app", &a).unwrap();
        assert!(free("mariadb", &a));
        assert!(!free("mariadb", &b));
        assert!(free("postgres", &b), "another server has its own databases");
        folder(d.path(), "a", "name = 'other'\ndomain = 'a.test'\n");
        assert!(free("mariadb", &b));
    }

    #[test]
    fn a_running_project_cannot_be_forgotten() {
        let h = tempfile::tempdir().unwrap();
        let toml = "name = 'shop'\ndomain = 'shop.test'\n";
        let a = folder(h.path(), "a", toml);
        remember(h.path(), &a).unwrap();
        claim_domain(h.path(), "shop.test", &a).unwrap();
        let vhost = crate::web::vhost(h.path(), "shop.test");
        fs::create_dir_all(vhost.parent().unwrap()).unwrap();
        fs::write(&vhost, crate::webconf::project_line(&a)).unwrap();
        let sup = Supervisor::new(h.path());
        fs::create_dir_all(h.path().join("run")).unwrap();
        let me = std::process::id();
        let record = json!({ "name": "php-shop.test-1", "pid": me,
            "exe": std::env::current_exe().unwrap(), "port": 9000,
            "started": crate::proc::created(me).unwrap() });
        fs::write(sup.state_path("php-shop.test-1"), record.to_string()).unwrap();
        assert!(forget(h.path(), &a).is_err());
        let b = folder(h.path(), "b", toml);
        assert!(check_domain_free(h.path(), "shop.test", &b).is_err());
    }

    #[test]
    fn forgetting_a_folder_that_only_had_a_claim_succeeds() {
        let h = tempfile::tempdir().unwrap();
        let a = folder(h.path(), "a", "name = 'shop'\ndomain = 'shop.test'\n");
        claim_database(h.path(), "mariadb", "shop", &a).unwrap();
        assert!(forget(h.path(), &a).unwrap());
        assert!(!forget(h.path(), &a).unwrap());
    }
}
