use crate::error::coded;
use crate::paths;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "litenv.toml";
/// Written by `init` when no PHP is installed yet.
const DEFAULT_PHP: &str = "8.4";

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Project {
    pub name: String,
    /// Local domain, e.g. myapp.test
    pub domain: String,
    /// Web root relative to the project folder
    #[serde(default = "default_root")]
    pub root: String,
    /// nginx (default) or apache. Apache serves the site behind nginx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default)]
    pub php: Option<PhpCfg>,
    #[serde(default)]
    pub db: Option<DbCfg>,
    /// Other runtimes this project pins, e.g. `node = "22"`
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tools: std::collections::BTreeMap<String, String>,
    /// Long-running commands `up` keeps next to the site, e.g. `queue = "php artisan queue:work"`
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub processes: std::collections::BTreeMap<String, toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<ServicesCfg>,
    /// A program with its own web server (Node, Go, ...). The domain is passed on to its port, and no
    /// PHP is used for the site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppCfg>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AppCfg {
    /// Text or a list, as in `[processes]`. `{port}` stands for the port it has to listen on.
    pub command: toml::Value,
    /// Without it LitEnv picks a free one and passes it as `PORT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PhpCfg {
    pub version: String,
    /// php-cgi processes for this project (each serves one request at a time). Default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<u16>,
    /// Extensions to enable on top of the usual set, e.g. `["opcache", "ldap"]`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// `php.ini` values for this project, e.g. `ini = { memory_limit = "1G" }`
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ini: std::collections::BTreeMap<String, toml::Value>,
}

impl PhpCfg {
    pub fn worker_count(&self) -> Result<usize> {
        match self.workers {
            None => Ok(1),
            Some(n @ 1..=16) => Ok(n as usize),
            Some(n) => bail!("[php] workers = {n} in litenv.toml must be between 1 and 16"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DbCfg {
    /// mariadb | mysql | postgres | sqlite
    pub engine: String,
    #[serde(default)]
    pub version: Option<String>,
    /// Let `litenv db create` write the connection into the project's `.env`. Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub write_env: bool,
}

/// Shared helpers a project can ask for.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ServicesCfg {
    /// Catch outgoing mail: SMTP on 127.0.0.1:1025, web UI on http://127.0.0.1:8025
    #[serde(default)]
    pub mailpit: bool,
    /// Redis on 127.0.0.1:6379, without a password
    #[serde(default)]
    pub redis: bool,
    /// Meilisearch on http://127.0.0.1:7700, without a master key
    #[serde(default)]
    pub meilisearch: bool,
}

fn default_root() -> String {
    "public".into()
}

/// Walk up from the current directory to find litenv.toml.
pub fn find_file() -> Option<PathBuf> {
    find_file_from(&std::env::current_dir().ok()?)
}

/// The same from `start`.
pub fn find_file_from(start: &Path) -> Option<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        let candidate = dir.join(FILE_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

pub fn load(path: &Path) -> Result<Project> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut p: Project =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    // A domain has no case, but service and file names are built from it.
    p.domain.make_ascii_lowercase();
    check_domain(&p.domain).with_context(|| format!("in {}", path.display()))?;
    if let Some(server) = &p.server {
        crate::web::Server::from_name(server).with_context(|| format!("in {}", path.display()))?;
    }
    Ok(p)
}

/// A domain ends in .test or .localhost and has only letters, digits, '-' and '.'.
/// The strict charset matters: the value is written into the hosts file, sometimes with admin rights.
/// The name of LitEnv's own dashboard. Browsers resolve `*.localhost` to this PC by themselves, so it needs
/// no hosts entry.
pub const OWN_DOMAIN: &str = "litenv.localhost";

pub fn check_domain(domain: &str) -> Result<()> {
    if domain.eq_ignore_ascii_case(OWN_DOMAIN) {
        bail!("domain '{domain}' belongs to LitEnv's own dashboard; pick another");
    }
    if !domain.ends_with(".test") && !domain.ends_with(".localhost") {
        bail!(
            "domain '{domain}' must end with .test or .localhost (other TLDs can shadow real sites)"
        );
    }
    let label_ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    if domain.starts_with(['.', '-']) || !domain.chars().all(label_ok) {
        bail!("domain '{domain}' may only contain letters, digits, '-' and '.'");
    }
    if domain
        .split('.')
        .any(|l| l.is_empty() || l.len() > 63 || l.starts_with('-') || l.ends_with('-'))
    {
        bail!(
            "domain '{domain}': each part between dots needs 1 to 63 characters and no '-' at its ends"
        );
    }
    Ok(())
}

/// The `.test` domain for a folder name, minus what a domain cannot hold. `None` if nothing is left.
pub fn domain_for(folder: &str) -> Option<String> {
    let clean: String = folder
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let labels: Vec<&str> = clean
        .split('.')
        .map(|l| l[..l.len().min(63)].trim_matches('-'))
        .filter(|l| !l.is_empty())
        .collect();
    (!labels.is_empty()).then(|| format!("{}.test", labels.join(".")))
}

/// Where the site's entry point is: `public` (Laravel, Symfony) or the project folder itself.
pub fn root_for(dir: &Path) -> Option<&'static str> {
    ["public", "."]
        .into_iter()
        .find(|r| dir.join(r).join("index.php").is_file())
}

pub fn load_current() -> Result<Project> {
    let path = find_file().ok_or_else(|| {
        crate::error::Coded::new(
            crate::error::NO_PROJECT,
            format!("no {FILE_NAME} found; run `litenv init` first"),
        )
    })?;
    load(&path)
}

/// The settings a folder gets without a litenv.toml of its own: domain from the folder name, web root
/// where `index.php` is, and the PHP that is installed already, so that `up` works right away.
pub fn new_project(dir: &Path) -> Result<Project> {
    let domain = dir
        .file_name()
        .and_then(|n| domain_for(&n.to_string_lossy()))
        .unwrap_or_else(|| "app.test".into());
    let installed = crate::install::installed_newest("php", None)?;
    // On Linux the PHP comes from the distribution, so ask it before falling back to a fixed version.
    #[cfg(unix)]
    let installed = installed.or_else(|| crate::system_tools::newest("php"));
    let php = installed
        .map(|v| v.split('.').take(2).collect::<Vec<_>>().join("."))
        .unwrap_or_else(|| DEFAULT_PHP.into());
    Ok(Project {
        name: domain.trim_end_matches(".test").to_string(),
        domain,
        root: root_for(dir).map_or_else(default_root, String::from),
        server: None,
        php: Some(PhpCfg {
            version: php,
            workers: None,
            extensions: Vec::new(),
            ini: Default::default(),
        }),
        db: None,
        tools: Default::default(),
        processes: Default::default(),
        services: None,
        app: None,
    })
}

pub fn write_new(file: &Path, project: &Project) -> Result<()> {
    std::fs::write(file, toml::to_string_pretty(project)?)
        .with_context(|| format!("writing {}", file.display()))
}

/// The version in what follows `init`: `php8.2`, `php@8.2`, `8.2`, or `php 8.2`.
fn init_php(args: &[String]) -> Result<Option<String>> {
    if args.is_empty() {
        return Ok(None);
    }
    let joined = args.concat().to_ascii_lowercase();
    let version = joined.strip_prefix("php").unwrap_or(&joined);
    let version = version.strip_prefix('@').unwrap_or(version);
    let number = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    let parts: Vec<&str> = version.split('.').collect();
    if !(2..=3).contains(&parts.len()) || !parts.iter().all(|p| number(p)) {
        bail!(
            "'{}' is not a PHP version; write it like `litenv init php8.3`. `init` only picks PHP: \
             for other runtimes use `litenv install <tool>` and `litenv use <tool> <version>`",
            args.join(" ")
        );
    }
    Ok(Some(version.to_string()))
}

pub fn init(php: &[String], server: Option<&str>, app: Option<&str>, force: bool) -> Result<()> {
    if app.is_some_and(|c| c.trim().is_empty()) {
        bail!("--app needs the command that starts the program, like --app \"go run .\"");
    }
    if app.is_some() && !php.is_empty() {
        bail!(
            "a site is either PHP or an app with its own port: leave out the PHP version or --app"
        );
    }
    let version = init_php(php)?;
    let server = server.map(str::to_ascii_lowercase);
    if let Some(s) = &server {
        crate::web::Server::from_name(s)?;
    }
    let cwd = std::env::current_dir()?;
    let target = cwd.join(FILE_NAME);
    if target.exists() && !force {
        if version.is_none() && server.is_none() && app.is_none() {
            bail!(
                "{} already exists (use --force to overwrite)",
                target.display()
            );
        }
        // Only what was asked for changes: the rest of the file is the user's.
        let mut text = std::fs::read_to_string(&target)
            .with_context(|| format!("reading {}", target.display()))?;
        let mut now = Vec::new();
        if let Some(v) = &version {
            text = set_tool_version(&text, "php", Some(v))?;
            now.push(format!("PHP {v}"));
        }
        if let Some(s) = &server {
            text = set_server(&text, s)?;
            now.push(s.clone());
        }
        if let Some(command) = app {
            text = set_app(&text, command)?;
            now.push(format!("the app `{command}`"));
        }
        std::fs::write(&target, text).with_context(|| format!("writing {}", target.display()))?;
        load(&target).context("the updated file no longer loads; check it by hand")?;
        crate::projects::remember(&paths::home()?, &cwd)?;
        println!("{} now uses {}", target.display(), now.join(" and "));
        println!(
            "{}",
            if crate::stack::restart_if_up(&target)? {
                "restarted: it was running"
            } else {
                "next: `litenv up`"
            }
        );
        return Ok(());
    }
    let mut project = new_project(&cwd)?;
    if let (Some(v), Some(cfg)) = (version, project.php.as_mut()) {
        cfg.version = v;
    }
    project.server = server;
    if let Some(command) = app {
        project.app = Some(AppCfg {
            command: toml::Value::String(command.into()),
            port: None,
        });
        project.php = None;
        project.root = ".".into();
    }
    // An app set up for MariaDB or PostgreSQL needs that server started with the site.
    if let Some(engine) = crate::dotenv::connection(&cwd) {
        let only_mysql = engine == crate::db::Engine::Mariadb
            && crate::install::installed_newest("mariadb", None)?.is_none()
            && crate::install::installed_newest("mysql", None)?.is_some();
        project.db = Some(DbCfg {
            engine: if only_mysql { "mysql" } else { engine.name() }.into(),
            version: None,
            write_env: false,
        });
    }
    write_new(&target, &project)?;
    crate::projects::remember(&paths::home()?, &cwd)?;
    if let Some(db) = &project.db {
        println!(
            "database: {}, as .env says; `up` starts it and `litenv db create` makes the database",
            db.engine
        );
    }
    if let Some(command) = app {
        println!(
            "created {}\n  http://{} goes to `{command}`, which has to listen on the port in PORT (or write {{port}} in the command)\nnext: `litenv up`",
            target.display(),
            project.domain
        );
        return Ok(());
    }
    println!(
        "created {}\n  http://{} serves \"{}\" with PHP {}",
        target.display(),
        project.domain,
        project.root,
        project.php.as_ref().map_or("", |p| p.version.as_str())
    );
    if root_for(&cwd).is_none() {
        println!(
            "  there is no index.php in this folder or in public\\ yet; `root` in {FILE_NAME} says where it will be"
        );
    }
    println!("next: `litenv up` downloads what is missing and starts the site");
    Ok(())
}

/// Sets `server` in litenv.toml text, keeping the rest.
fn set_server(text: &str, server: &str) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing litenv.toml")?;
    doc["server"] = toml_edit::value(server);
    Ok(doc.to_string())
}

/// Sets `[app] command` in litenv.toml text, keeping the rest.
fn set_app(text: &str, command: &str) -> Result<String> {
    use toml_edit::{DocumentMut, Item, Table, value};
    let mut doc: DocumentMut = text.parse().context("parsing litenv.toml")?;
    doc.entry("app")
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .context("[app] in litenv.toml is not a table")?["command"] = value(command);
    Ok(doc.to_string())
}

/// Pins `tool` to `version` in litenv.toml text, keeping comments, order and unknown keys.
/// php -> `[php] version`; mariadb/mysql/postgres -> `[db] engine` + `version`; node -> `[tools] node`.
/// No version: only for a database, which then has no pin and runs what this PC already has.
pub fn set_tool_version(text: &str, tool: &str, version: Option<&str>) -> Result<String> {
    use toml_edit::{DocumentMut, Item, Table, value};
    if let Some(v) = version
        && (v.is_empty() || !v.chars().all(|c| c.is_ascii_digit() || c == '.'))
    {
        bail!("version '{v}' must be digits and dots, like 8.3 or 12.3.4");
    }
    let mut doc: DocumentMut = text.parse().context("parsing litenv.toml")?;
    let mut table = |name: &str, key: &str| -> Result<()> {
        let item = doc
            .entry(name)
            .or_insert(Item::Table(Table::new()))
            .as_table_mut()
            .with_context(|| format!("[{name}] in litenv.toml is not a table"))?;
        if name == "db" {
            item["engine"] = value(tool);
        }
        match version {
            Some(v) => item[key] = value(v),
            None if name == "db" => {
                item.remove(key);
            }
            None => bail!("{tool} needs a version in litenv.toml"),
        }
        Ok(())
    };
    match tool {
        "php" => table("php", "version")?,
        "mariadb" | "mysql" | "postgres" => table("db", "version")?,
        "node" | "composer" | "python" | "go" | "bun" | "deno" | "java" | "git" => {
            table("tools", tool)?
        }
        other => {
            bail!(
                "litenv.toml can pin php, mariadb, mysql, postgres and the runtimes; '{other}' has no setting yet"
            )
        }
    }
    Ok(doc.to_string())
}

/// `8.4.29` -> `8.4`: a pin that a patch release still satisfies.
fn series(version: &str) -> String {
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}

/// `litenv use <tool> [version]`: pick the version for the current project. Without one, nothing new
/// has to be downloaded: a database is left unpinned, anything else gets the newest installed series.
pub fn use_version(tool: &str, version: Option<&str>, json: bool) -> Result<()> {
    let file = find_file().ok_or_else(|| {
        crate::error::Coded::new(
            crate::error::NO_PROJECT,
            format!("no {FILE_NAME} found; run `litenv init` first"),
        )
    })?;
    let tool = crate::registry::find_tool(tool)?.name;
    let database = matches!(tool, "mariadb" | "mysql" | "postgres");
    let installed = match version {
        Some(v) => crate::install::installed_matching(tool, v)?,
        None => crate::install::installed_all(tool)?,
    };
    // An unpinned database may be set up before its server is there: `up` downloads one.
    if installed.is_empty() && !(database && version.is_none()) {
        let v = version.map(|v| format!(" {v}")).unwrap_or_default();
        coded!(
            NOT_INSTALLED,
            "{tool}{v} is not installed. Run `litenv install {tool}{v}` first"
        );
    }
    let version = match version {
        Some(v) => Some(v.to_string()),
        None if database => None,
        None => installed.first().map(|v| series(v)),
    };
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let new = set_tool_version(&text, tool, version.as_deref())?;
    std::fs::write(&file, new).with_context(|| format!("writing {}", file.display()))?;
    load(&file).context("the updated file no longer loads; check it by hand")?;
    let restarted = crate::stack::restart_if_up(&file)?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true, "tool": tool, "version": version,
                "file": file, "installed": installed, "restarted": restarted,
            })
        );
    } else {
        let what = match &version {
            Some(v) => format!("{tool} {v}"),
            None => format!("{tool}, with no version pinned"),
        };
        let have = if installed.is_empty() {
            "none yet, `up` downloads it".to_string()
        } else {
            installed.join(", ")
        };
        println!("{} now uses {what} (installed: {have})", file.display());
        if restarted {
            println!("restarted: it was running");
        }
    }
    Ok(())
}

pub fn status(json: bool) -> Result<()> {
    let home = paths::home()?;
    let bin = paths::bin_dir()?;
    // bin/<tool>/<version>; folders starting with '.' are unfinished installs.
    let sub_dirs = |p: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        v.sort();
        v
    };
    let installed: Vec<serde_json::Value> = sub_dirs(&bin)
        .into_iter()
        .flat_map(|tool| {
            sub_dirs(&bin.join(&tool))
                .into_iter()
                .map(move |version| serde_json::json!({ "tool": tool, "version": version }))
        })
        .collect();
    // A broken litenv.toml is not the same as none.
    let (project, problem) = match find_file().map(|p| load(&p)) {
        None => (None, None),
        Some(Ok(p)) => (Some(p), None),
        Some(Err(e)) => (None, Some(format!("{e:#}"))),
    };

    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "home": home,
                "home_exists": home.exists(),
                "installed": installed,
                "project": project,
                "project_error": problem,
            })
        );
    } else {
        println!(
            "home:      {} ({})",
            home.display(),
            if home.exists() {
                "exists"
            } else {
                "not created yet"
            }
        );
        println!(
            "installed: {}",
            if installed.is_empty() {
                "(none)".into()
            } else {
                installed
                    .iter()
                    .map(|i| {
                        format!(
                            "{} {}",
                            i["tool"].as_str().unwrap_or(""),
                            i["version"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
        match project {
            _ if problem.is_some() => println!("project:   {}", problem.unwrap_or_default()),
            Some(p) => println!(
                "project:   {} -> http://{} (root: {})",
                p.name, p.domain, p.root
            ),
            None => println!("project:   (no {FILE_NAME} here)"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_case_of_a_domain_does_not_matter() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(FILE_NAME);
        std::fs::write(&file, "name = 'a'\ndomain = 'Case.test'\n").unwrap();
        assert_eq!(load(&file).unwrap().domain, "case.test");
    }

    const SAMPLE: &str = "# my app\nname = \"app\"\ndomain = \"app.test\"\nextra = \"keep me\"\n\n[php]\nversion = \"8.2\" # old\n";

    #[test]
    fn init_reads_the_php_version_in_its_common_spellings() {
        let read = |a: &[&str]| init_php(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for a in [
            &["php8.2"][..],
            &["PHP8.2"],
            &["php@8.2"],
            &["8.2"],
            &["php", "8.2"],
        ] {
            assert_eq!(read(a).unwrap().as_deref(), Some("8.2"), "{a:?}");
        }
        assert_eq!(read(&["php8.2.29"]).unwrap().as_deref(), Some("8.2.29"));
        assert_eq!(read(&[]).unwrap(), None);
        for a in [
            &["go"][..],
            &["php"],
            &["php8"],
            &["node", "22"],
            &["php8.x"],
        ] {
            assert!(read(a).is_err(), "{a:?}");
        }
    }

    #[test]
    fn use_keeps_comments_and_unknown_keys() {
        let out = set_tool_version(SAMPLE, "php", Some("8.3")).unwrap();
        assert!(out.contains("# my app"));
        assert!(out.contains("extra = \"keep me\""));
        assert!(out.contains("version = \"8.3\""));
        assert!(!out.contains("8.2"));
    }

    #[test]
    fn use_creates_and_switches_the_db_section() {
        let out = set_tool_version(SAMPLE, "mariadb", Some("12.3")).unwrap();
        let p: Project = toml::from_str(&out).unwrap();
        let db = p.db.unwrap();
        assert_eq!(
            (db.engine.as_str(), db.version.as_deref()),
            ("mariadb", Some("12.3"))
        );
        let out = set_tool_version(&out, "postgres", Some("18")).unwrap();
        let db = toml::from_str::<Project>(&out).unwrap().db.unwrap();
        assert_eq!(
            (db.engine.as_str(), db.version.as_deref()),
            ("postgres", Some("18"))
        );
    }

    #[test]
    fn use_without_a_version_leaves_the_database_unpinned() {
        let pinned = set_tool_version(SAMPLE, "mariadb", Some("11.4")).unwrap();
        let out = set_tool_version(&pinned, "mariadb", None).unwrap();
        let db = toml::from_str::<Project>(&out).unwrap().db.unwrap();
        assert_eq!((db.engine.as_str(), db.version), ("mariadb", None));
        assert!(set_tool_version(SAMPLE, "php", None).is_err());
        assert_eq!(series("8.4.29"), "8.4");
        assert_eq!(series("19"), "19");
    }

    #[test]
    fn use_pins_runtimes_under_tools() {
        let out = set_tool_version(SAMPLE, "node", Some("22")).unwrap();
        let p: Project = toml::from_str(&out).unwrap();
        assert_eq!(p.tools.get("node").map(String::as_str), Some("22"));
        assert_eq!(p.php.unwrap().version, "8.2");
    }

    #[test]
    fn a_folder_name_becomes_a_domain_that_loads() {
        for (folder, want) in [
            ("My_App.v1", "my-app.v1.test"),
            ("My App (v2)", "my-app--v2.test"),
            ("a.-b-..c", "a.b.c.test"),
        ] {
            let got = domain_for(folder).unwrap();
            assert_eq!(got, want);
            check_domain(&got).unwrap();
        }
        check_domain(&domain_for(&"x".repeat(200)).unwrap()).unwrap();
        assert_eq!(domain_for("__"), None);
        for bad in ["a..test", "a-.test", "x.-a.test", "a b.test", ".test"] {
            assert!(check_domain(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_root_is_where_index_php_is() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(root_for(d.path()), None);
        std::fs::write(d.path().join("index.php"), "").unwrap();
        assert_eq!(root_for(d.path()), Some("."));
        std::fs::create_dir(d.path().join("public")).unwrap();
        std::fs::write(d.path().join("public/index.php"), "").unwrap();
        assert_eq!(root_for(d.path()), Some("public"));
    }

    #[test]
    fn use_rejects_bad_input() {
        assert!(set_tool_version(SAMPLE, "php", Some("8.3\"\nevil = 1")).is_err());
        assert!(set_tool_version(SAMPLE, "php", Some("")).is_err());
        assert!(set_tool_version(SAMPLE, "mailpit", Some("1")).is_err());
        assert!(set_tool_version("php = 3\n", "php", Some("8.3")).is_err());
    }
}
