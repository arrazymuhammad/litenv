//! Linux: PHP and nginx come from the distribution's signed packages, not from a download. "Installing" one
//! here means finding the package's programs and linking them into `bin/<tool>/<version>/`, so the rest of
//! LitEnv sees the same folders as on Windows.

use crate::error::coded;
use crate::{install, registry};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What one tool is made of: (name in the tool's folder, the system file or folder it points to).
type Links = Vec<(&'static str, PathBuf)>;

/// The version in `PHP 8.2.29 (cgi-fcgi) ...`, `nginx version: nginx/1.22.1`,
/// `mariadbd  Ver 11.8.3-MariaDB-...` or `postgres (PostgreSQL) 17.6 (Debian ...)`.
fn version_in(text: &str) -> Option<String> {
    let line = text.lines().next()?;
    let from = if let Some((_, rest)) = line.split_once("nginx/") {
        rest
    } else if let Some((_, rest)) = line.split_once("(PostgreSQL) ") {
        rest
    } else if let Some((_, rest)) = line.split_once(" v=") {
        rest
    } else if let Some(rest) = line
        .strip_prefix("git version ")
        .or_else(|| line.strip_prefix("Python "))
    {
        rest
    } else if line.contains("MariaDB") {
        line.split_once("Ver ")?.1
    } else {
        line.strip_prefix("PHP ")?
    };
    let v: String = from
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (2..=3).contains(&v.split('.').count()).then_some(v)
}

fn ask(program: &Path, flag: &str) -> Option<String> {
    let out = Command::new(program).arg(flag).output().ok()?;
    // nginx answers on stderr.
    let text = [out.stdout, out.stderr].concat();
    version_in(&String::from_utf8_lossy(&text))
}

/// Debian and Ubuntu name them `php-cgi8.2`, Alpine `php84-cgi`, others only `php-cgi`.
fn is_php_cgi_name(n: &str) -> bool {
    if let Some(v) = n.strip_prefix("php-cgi") {
        return v.chars().all(|c| c.is_ascii_digit() || c == '.');
    }
    n.strip_suffix("-cgi")
        .and_then(|v| v.strip_prefix("php"))
        .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

/// The CLI program's name, next to a php-cgi program of this name, in whichever style it is.
fn php_cli_name(n: &str) -> String {
    match n.strip_prefix("php-cgi") {
        Some(v) => format!("php{v}"),
        // `php84-cgi` -> `php84`.
        None => n.trim_end_matches("-cgi").to_string(),
    }
}

fn php() -> Vec<(String, Links)> {
    let mut found: Vec<(String, Links)> = Vec::new();
    let Ok(dir) = fs::read_dir("/usr/bin") else {
        return found;
    };
    let mut names: Vec<String> = dir
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_php_cgi_name(n))
        .collect();
    // The versioned names first: `php-cgi` is usually only an alias of one of them.
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for name in names {
        let cgi = Path::new("/usr/bin").join(&name);
        let Some(version) = ask(&cgi, "-v") else {
            continue;
        };
        if found.iter().any(|(v, _)| *v == version) {
            continue;
        }
        let cli = Path::new("/usr/bin").join(php_cli_name(&name));
        let mut links: Links = vec![("php-cgi", cgi)];
        if cli.is_file() {
            links.push(("php", cli));
        }
        found.push((version, links));
    }
    found
}

fn nginx() -> Vec<(String, Links)> {
    let program = ["/usr/sbin/nginx", "/usr/bin/nginx"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file());
    program
        .and_then(|p| {
            let version = ask(&p, "-v")?;
            // mime.types and fastcgi_params.
            Some((
                version,
                vec![("nginx", p), ("conf", PathBuf::from("/etc/nginx"))],
            ))
        })
        .into_iter()
        .collect()
}

fn mariadb() -> Vec<(String, Links)> {
    let links: Links = [
        ("bin/mariadbd", "/usr/sbin/mariadbd"),
        ("bin/mariadb-install-db", "/usr/bin/mariadb-install-db"),
        ("bin/mariadb-admin", "/usr/bin/mariadb-admin"),
        ("bin/mariadb", "/usr/bin/mariadb"),
        ("bin/mariadb-dump", "/usr/bin/mariadb-dump"),
    ]
    .into_iter()
    .map(|(name, target)| (name, PathBuf::from(target)))
    .collect();
    if !links.iter().all(|(_, target)| target.is_file()) {
        return Vec::new();
    }
    ask(&links[0].1, "--version")
        .map(|version| (version, links))
        .into_iter()
        .collect()
}

/// Debian and Ubuntu keep each major version in `/usr/lib/postgresql/<major>/bin`.
fn postgres() -> Vec<(String, Links)> {
    fs::read_dir("/usr/lib/postgresql")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let bin = e.path().join("bin");
            let version = ask(&bin.join("postgres"), "--version")?;
            Some((version, vec![("bin", bin)]))
        })
        .collect()
}

/// Tools that are downloaded here as on Windows, from their makers. The rest come from the distribution.
pub fn downloads(tool: &str) -> bool {
    !matches!(
        tool,
        "php" | "nginx" | "apache" | "mariadb" | "mysql" | "postgres" | "redis" | "python" | "git"
    )
}

fn git() -> Vec<(String, Links)> {
    let program = PathBuf::from("/usr/bin/git");
    let Some(version) = ask(&program, "--version") else {
        return Vec::new();
    };
    vec![(version, vec![("git", program)])]
}

/// Every `python3.N` the distribution has. pip belongs to the one `python3` points to.
fn python() -> Vec<(String, Links)> {
    let default = fs::canonicalize("/usr/bin/python3").ok();
    let Ok(dir) = fs::read_dir("/usr/bin") else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| {
                n.strip_prefix("python3.")
                    .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
            })
        })
        .filter_map(|e| {
            let program = e.path();
            let version = ask(&program, "--version")?;
            let mut links: Links = vec![("python", program.clone()), ("python3", program.clone())];
            let pip = PathBuf::from("/usr/bin/pip3");
            if pip.is_file() && fs::canonicalize(&program).ok() == default {
                links.push(("pip", pip.clone()));
                links.push(("pip3", pip));
            }
            Some((version, links))
        })
        .collect()
}

fn redis() -> Vec<(String, Links)> {
    let server = PathBuf::from("/usr/bin/redis-server");
    let Some(version) = ask(&server, "--version") else {
        return Vec::new();
    };
    let cli = PathBuf::from("/usr/bin/redis-cli");
    vec![(version, vec![("redis-server", server), ("redis-cli", cli)])]
}

// ---------- PHP extensions ----------

/// What a PHP site commonly needs. The Windows zip has these switched on; here each is its own package.
const COMMON_EXTENSIONS: &[&str] = &["curl", "dom", "mbstring", "zip"];

pub struct Missing {
    pub extensions: Vec<String>,
    /// The command that installs them.
    pub fix: String,
}

impl Missing {
    pub fn message(&self) -> String {
        format!(
            "PHP has no {}. Fix: {}",
            self.extensions.join(", "),
            self.fix
        )
    }
}

/// The names in the output of `php -m`, lowercase.
fn parse_modules(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('['))
        .map(|l| match l {
            "Zend OPcache" => "opcache".to_string(),
            _ => l.to_ascii_lowercase(),
        })
        .collect()
}

/// What the PHP in `php_dir` loads, with the distribution's own settings. None when it does not answer.
pub fn php_modules(php_dir: &Path) -> Option<BTreeSet<String>> {
    let out = Command::new(php_dir.join("php-cgi"))
        .arg("-m")
        .env_remove("PHPRC")
        .output()
        .ok()?;
    let modules = parse_modules(&String::from_utf8_lossy(&out.stdout));
    // Every PHP has `standard`; without it this was not a module list.
    modules.contains("standard").then_some(modules)
}

/// The package that brings a module, without the `php8.3-` in front.
fn module_package(module: &str) -> &str {
    match module {
        "dom" | "simplexml" | "xml" | "xmlreader" | "xmlwriter" => "xml",
        "mysqli" | "mysqlnd" | "pdo_mysql" => "mysql",
        "pdo_pgsql" | "pgsql" => "pgsql",
        "pdo_sqlite" | "sqlite3" => "sqlite3",
        other => other,
    }
}

fn missing_from(loaded: &BTreeSet<String>, version: &str, wanted: &[&str]) -> Option<Missing> {
    let extensions: Vec<String> = wanted
        .iter()
        .filter(|e| !loaded.contains(**e))
        .map(|e| e.to_string())
        .collect();
    if extensions.is_empty() {
        return None;
    }
    let series = version.split('.').take(2).collect::<Vec<_>>().join(".");
    let packages: BTreeSet<String> = extensions
        .iter()
        .map(|e| format!("php{series}-{}", module_package(e)))
        .collect();
    let fix = format!(
        "sudo apt install {}",
        packages.into_iter().collect::<Vec<_>>().join(" ")
    );
    Some(Missing { extensions, fix })
}

/// Which of the common extensions, and of `more`, the PHP in `php_dir` does not load.
pub fn missing_extensions(php_dir: &Path, version: &str, more: &[&str]) -> Option<Missing> {
    let wanted: Vec<&str> = COMMON_EXTENSIONS.iter().chain(more).copied().collect();
    missing_from(&php_modules(php_dir)?, version, &wanted)
}

/// What this project's PHP does not load and probably needs.
pub fn project_missing(
    project: &crate::config::Project,
    dir: &Path,
    php_dir: &Path,
    version: &str,
) -> Option<Missing> {
    let engine = project.db.as_ref().map(|d| d.engine.as_str());
    let more: &[&str] = match engine {
        Some("mariadb" | "mysql") => &["pdo_mysql", "mysqli"],
        Some("postgres") => &["pdo_pgsql"],
        Some("sqlite") => &["pdo_sqlite"],
        // A new Laravel app keeps its data in SQLite.
        None if dir.join("artisan").is_file() => &["pdo_sqlite"],
        _ => &[],
    };
    missing_extensions(php_dir, version, more)
}

fn packaged(tool: &str) -> Result<Vec<(String, Links)>> {
    Ok(match tool {
        "php" => php(),
        "nginx" => nginx(),
        "mariadb" => mariadb(),
        "postgres" => postgres(),
        "redis" => redis(),
        "git" => git(),
        "python" => python(),
        _ => bail!("litenv cannot install {tool} on Linux yet"),
    })
}

/// `sudo` for one program. It may ask for the password when a person is at the terminal; otherwise `-n`
/// makes it fail at once, so no command waits on a prompt. Its output is kept off our stdout, which carries
/// the command's answer (`--json`).
pub fn sudo() -> Command {
    use std::io::IsTerminal;
    let mut sudo = Command::new("sudo");
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        sudo.arg("-n");
    }
    sudo.stdout(std::process::Stdio::null()).arg("--");
    sudo
}

/// The newest version of `tool` the distribution has installed, without linking it.
pub fn newest(tool: &str) -> Option<String> {
    let found = packaged(tool).ok()?.into_iter().map(|(v, _)| v);
    found.max_by_key(|v| registry::parse_ver(v))
}

fn package_hint(tool: &str, req: Option<&str>) -> String {
    match tool {
        "php" => {
            let v = req.map_or_else(String::new, |r| {
                r.split('.').take(2).collect::<Vec<_>>().join(".")
            });
            format!("sudo apt install php{v}-cgi php{v}-cli")
        }
        "mariadb" => "sudo apt install mariadb-server".into(),
        "postgres" => "sudo apt install postgresql".into(),
        "redis" => "sudo apt install redis-server".into(),
        "python" => "sudo apt install python3 python3-venv python3-pip".into(),
        _ => format!("sudo apt install {tool}"),
    }
}

/// Links the newest matching system package into LitEnv. Returns the version, its folder, and whether it
/// was there already.
pub fn adopt(tool: &str, req: Option<&str>) -> Result<(String, PathBuf, bool)> {
    let mut found = packaged(tool)?;
    found.retain(|(v, _)| req.is_none_or(|r| registry::matches_req(v, r)));
    found.sort_by_key(|(v, _)| std::cmp::Reverse(registry::parse_ver(v)));
    let Some((version, links)) = found.into_iter().next() else {
        let wanted = req.map_or_else(|| tool.to_string(), |r| format!("{tool} {r}"));
        coded!(
            NOT_INSTALLED,
            "no {wanted} from your distribution. Fix: {}, then run this again{}",
            package_hint(tool, req),
            if tool == "php" && req.is_some() {
                ". If your distribution has no such package: sudo apt install php-cgi php-cli, then `litenv init <version>` with the one it installed"
            } else {
                ""
            }
        );
    };
    let dir = install::install_dir(tool, &version)?;
    let already = dir.is_dir();
    fs::create_dir_all(&dir)?;
    for (name, target) in links {
        let link = dir.join(name);
        fs::create_dir_all(link.parent().context("tool folder")?)?;
        // A package update can move the file; point at what is there now.
        if fs::read_link(&link).is_ok_and(|t| t != target) {
            fs::remove_file(&link)?;
        }
        if fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(&target, &link)
                .with_context(|| format!("linking {}", link.display()))?;
        }
    }
    Ok((version, dir, already))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_what_the_programs_say() {
        let php = "PHP 8.2.29 (cgi-fcgi) (built: Jul  3 2025 16:16:05)\nCopyright";
        assert_eq!(version_in(php).as_deref(), Some("8.2.29"));
        assert_eq!(
            version_in("nginx version: nginx/1.22.1\n").as_deref(),
            Some("1.22.1")
        );
        assert_eq!(version_in("PHP 8.4.1-dev (cli)").as_deref(), Some("8.4.1"));
        assert_eq!(version_in("bash: not found"), None);
        let redis = "Redis server v=7.0.15 sha=00000000:0 malloc=jemalloc-5.3.0 bits=64";
        assert_eq!(version_in(redis).as_deref(), Some("7.0.15"));
        assert_eq!(version_in("git version 2.43.0").as_deref(), Some("2.43.0"));
        assert_eq!(version_in("Python 3.12.3").as_deref(), Some("3.12.3"));
        let maria = "mariadbd  Ver 11.8.3-MariaDB-0+deb13u1 from Debian for debian-linux-gnu";
        assert_eq!(version_in(maria).as_deref(), Some("11.8.3"));
        let pg = "postgres (PostgreSQL) 17.6 (Debian 17.6-0+deb13u1)";
        assert_eq!(version_in(pg).as_deref(), Some("17.6"));
    }

    #[test]
    fn php_cgi_is_named_differently_across_distributions() {
        // Debian/Ubuntu: versioned. Fedora/Arch: bare. Alpine: the version comes before `-cgi`.
        for (name, cli) in [
            ("php-cgi8.2", "php8.2"),
            ("php-cgi", "php"),
            ("php84-cgi", "php84"),
        ] {
            assert!(is_php_cgi_name(name), "{name}");
            assert_eq!(php_cli_name(name), cli);
        }
        for not_it in ["php", "php-fpm", "phpcgi", "nginx-cgi", "php-cgi-old"] {
            assert!(!is_php_cgi_name(not_it), "{not_it}");
        }
    }

    #[test]
    fn missing_extensions_name_their_packages() {
        let loaded = parse_modules("[PHP Modules]\ncurl\nPDO\nZend OPcache\n\n[Zend Modules]\n");
        assert!(loaded.contains("pdo") && loaded.contains("opcache") && loaded.len() == 3);
        let m = missing_from(&loaded, "8.3.6", &["curl", "dom", "pdo_mysql", "mysqli"]).unwrap();
        assert_eq!(m.extensions, ["dom", "pdo_mysql", "mysqli"]);
        assert_eq!(m.fix, "sudo apt install php8.3-mysql php8.3-xml");
        assert!(missing_from(&loaded, "8.3.6", &["curl"]).is_none());
    }
}
