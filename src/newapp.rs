//! `litenv new laravel|wordpress <name>`: a new app in `./<name>`, with its litenv.toml, up.

use crate::error::coded;
use crate::{config, dbcmd, install, paths, phpmyadmin, proc, registry, runtime, stack};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The name becomes a folder, a domain and an argument of composer.
fn check_name(name: &str) -> Result<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok || config::domain_for(name).is_none() {
        bail!("'{name}' cannot be an app name: use letters, digits, '-', '_' or '.'");
    }
    Ok(())
}

/// Runs `composer create-project`. What it prints goes to stderr, so that stdout stays ours.
fn create_laravel(name: &str) -> Result<()> {
    let rt = runtime::resolve()?;
    let path = runtime::joined_path(&rt.path)?;
    let cwd = std::env::current_dir()?;
    let composer = runtime::find_program("composer", &path, &cwd)
        .context("composer is not on the runtime path")?;
    let status = Command::new(&composer)
        .args([
            "create-project",
            "--no-interaction",
            "laravel/laravel",
            name,
        ])
        .env("PATH", &path)
        .envs(rt.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .with_context(|| format!("running {}", composer.display()))?;
    if !status.success() {
        bail!("composer could not create the app (see its messages above)");
    }
    Ok(())
}

/// Fills in WordPress's own sample: the database, and keys nobody else has.
fn wp_config(
    sample: &str,
    database: &str,
    mut key: impl FnMut() -> Result<String>,
) -> Result<String> {
    let mut text = sample.to_string();
    for (from, to) in [
        ("database_name_here", database),
        ("username_here", "root"),
        ("password_here", ""),
        ("'localhost'", "'127.0.0.1'"),
    ] {
        if !text.contains(from) {
            bail!("wp-config-sample.php has no {from}; this WordPress is not one LitEnv knows");
        }
        text = text.replace(from, to);
    }
    const BLANK: &str = "put your unique phrase here";
    while text.contains(BLANK) {
        text = text.replacen(BLANK, &key()?, 1);
    }
    Ok(text)
}

fn random_key() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("no random numbers from Windows: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads WordPress into `dir`, with a database of its own and a wp-config.php.
fn create_wordpress(dir: &Path) -> Result<String> {
    let engine = phpmyadmin::engine()?;
    let mut project = config::new_project(dir)?;
    project.root = ".".into();
    project.db = Some(config::DbCfg {
        engine: engine.name().into(),
        version: None,
        write_env: false,
    });
    let database = dbcmd::name_for_project(&project.name);

    let release = registry::wordpress();
    let archive = paths::home()?.join("cache").join(format!(
        "wordpress-{}-{}",
        release.version,
        &release.sha256[..12]
    ));
    install::fetch_verified(&registry::client()?, &release, &archive)?;
    // After the download, so that a failed one leaves no empty database behind.
    crate::projects::check_database_free(&paths::home()?, engine.name(), &database, dir)?;
    dbcmd::create_new(engine, &database)?;
    install::extract_zip(&archive, dir)?;

    let sample = dir.join("wp-config-sample.php");
    let text =
        fs::read_to_string(&sample).with_context(|| format!("reading {}", sample.display()))?;
    fs::write(
        dir.join("wp-config.php"),
        wp_config(&text, &database, random_key)?,
    )?;
    // WordPress calls itself (cron, REST checks), which waits forever with a single PHP worker.
    if let Some(php) = &mut project.php {
        php.workers = Some(2);
    }
    config::write_new(&dir.join(config::FILE_NAME), &project)?;
    Ok(database)
}

pub fn create(kind: &str, name: &str, link: bool, json_out: bool) -> Result<()> {
    check_name(name)?;
    let dir: PathBuf = std::env::current_dir()?.join(name);
    if dir.exists() {
        bail!("{} exists already; pick another name", dir.display());
    }
    let domain = config::domain_for(name).context("app name")?;
    crate::projects::check_domain_free(&paths::home()?, &domain, &dir)?;
    // Creating takes minutes, so what is missing is said first.
    let needs: &[&str] = match kind {
        "laravel" => &["php", "composer", "nginx"],
        _ => &["php", "nginx"],
    };
    for tool in needs {
        if install::installed_newest(tool, None)?.is_none() {
            coded!(
                NOT_INSTALLED,
                "{tool} is not installed. Fix: litenv install {tool}"
            );
        }
    }
    // Composer would fail on these halfway through.
    #[cfg(unix)]
    if let Some(version) = install::installed_newest("php", None)? {
        let more: &[&str] = match kind {
            "laravel" => &["pdo_sqlite"],
            _ => &["mysqli"],
        };
        let php = install::install_dir("php", &version)?;
        if let Some(m) = crate::system_tools::missing_extensions(&php, &version, more) {
            coded!(NOT_INSTALLED, "{}", m.message());
        }
    }
    let file = dir.join(config::FILE_NAME);
    let database = if kind == "laravel" {
        create_laravel(name)?;
        config::write_new(&file, &config::new_project(&dir)?)?;
        None
    } else {
        Some(create_wordpress(&dir)?)
    };

    let home = paths::home()?;
    let _lock = proc::lock(&home)?;
    let (up, human) = stack::up_file(&file, link)
        .with_context(|| format!("the app is in {}, but did not start", dir.display()))?;
    if json_out {
        let mut out = json!({ "ok": true, "path": dir, "domain": up["domain"], "url": up["url"], "hosts": up["hosts"] });
        if let Some(d) = &database {
            out["database"] = d.as_str().into();
        }
        println!("{out}");
    } else {
        println!("created {}\n{human}", dir.display());
        if database.is_some() {
            println!(
                "  finish the setup (site title and your admin account) in the browser at the address above"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordpress_config_gets_the_database_and_fresh_keys() {
        let sample = "define( 'DB_NAME', 'database_name_here' );\ndefine( 'DB_USER', 'username_here' );\ndefine( 'DB_PASSWORD', 'password_here' );\ndefine( 'DB_HOST', 'localhost' );\n'put your unique phrase here' 'put your unique phrase here'\n";
        let mut n = 0;
        let out = wp_config(sample, "blog", || {
            n += 1;
            Ok(format!("k{n}"))
        })
        .unwrap();
        assert!(out.contains("'DB_NAME', 'blog'") && out.contains("'DB_HOST', '127.0.0.1'"));
        assert!(out.contains("'k1' 'k2'"), "{out}");
        assert!(wp_config("nothing", "blog", random_key).is_err());
        assert_eq!(random_key().unwrap().len(), 64);
    }

    #[test]
    fn names_that_could_be_more_than_a_folder_are_refused() {
        for good in ["shop", "my-app.v2", "a_b"] {
            check_name(good).unwrap();
        }
        for bad in ["", "-x", "..", ".env", "a/b", r"a\b", "a b", "a&b", "a:b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
