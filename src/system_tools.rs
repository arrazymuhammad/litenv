//! Linux: PHP and nginx come from the distribution's signed packages, not from a download. "Installing" one
//! here means finding the package's programs and linking them into `bin/<tool>/<version>/`, so the rest of
//! LitEnv sees the same folders as on Windows.

use crate::error::coded;
use crate::{install, registry};
use anyhow::{Context, Result, bail};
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

/// Debian and Ubuntu name them `php-cgi8.2`, others only `php-cgi`.
fn php() -> Vec<(String, Links)> {
    let mut found: Vec<(String, Links)> = Vec::new();
    let Ok(dir) = fs::read_dir("/usr/bin") else {
        return found;
    };
    let mut names: Vec<String> = dir
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            n.strip_prefix("php-cgi")
                .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
        })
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
        let cli = Path::new("/usr/bin").join(name.replace("php-cgi", "php"));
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

fn packaged(tool: &str) -> Result<Vec<(String, Links)>> {
    Ok(match tool {
        "php" => php(),
        "nginx" => nginx(),
        "mariadb" => mariadb(),
        "postgres" => postgres(),
        _ => bail!(
            "litenv cannot install {tool} on Linux yet; PHP, nginx, MariaDB and PostgreSQL work so far"
        ),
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
        let maria = "mariadbd  Ver 11.8.3-MariaDB-0+deb13u1 from Debian for debian-linux-gnu";
        assert_eq!(version_in(maria).as_deref(), Some("11.8.3"));
        let pg = "postgres (PostgreSQL) 17.6 (Debian 17.6-0+deb13u1)";
        assert_eq!(version_in(pg).as_deref(), Some("17.6"));
    }
}
