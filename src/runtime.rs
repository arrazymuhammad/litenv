//! `litenv run` and `litenv env`. Puts the runtimes this project chose in front of PATH, without
//! installing anything system-wide.

use crate::error::coded;
use crate::{config, install, paths, webconf};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Runtime {
    /// Folders to put in front of PATH, in order.
    pub path: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
    pub tools: Vec<(&'static str, String)>,
}

/// Where the programs of an installed tool live.
fn program_dir(tool: &str, dir: &Path) -> PathBuf {
    match tool {
        "mariadb" | "mysql" | "postgres" | "go" | "java" => dir.join("bin"),
        "git" if cfg!(windows) => dir.join("cmd"),
        // The Linux archive of Node keeps its programs in bin.
        "node" if cfg!(unix) => dir.join("bin"),
        _ => dir.to_path_buf(),
    }
}

/// The version the project pins for `tool`, if it pins one.
fn pinned<'a>(project: Option<&'a config::Project>, tool: &str) -> Option<&'a str> {
    let p = project?;
    match tool {
        "php" => p.php.as_ref().map(|c| c.version.as_str()),
        "mariadb" | "mysql" | "postgres" => {
            p.db.as_ref()
                .filter(|d| d.engine == tool)
                .and_then(|d| d.version.as_deref())
        }
        _ => p.tools.get(tool).map(String::as_str),
    }
}

/// `composer` is a .phar; this gives it a command name that uses the project's PHP. One folder per pair
/// of versions, because a shell set up with `litenv env` keeps using it while other projects run. Paths
/// are relative to the launcher: cmd reads .bat files in the local code page, so a user name like José
/// written into it would not survive.
fn composer_shim(home: &Path, php: &str, composer: &str) -> Result<PathBuf> {
    let dir = home
        .join("shims")
        .join(format!("php-{php}-composer-{composer}"));
    fs::create_dir_all(&dir)?;
    let (exe, phar) = (
        format!("../../bin/php/{php}/{}", paths::exe("php")),
        format!("../../bin/composer/{composer}/composer.phar"),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("composer");
        fs::write(
            &file,
            format!("#!/bin/sh\nd=$(dirname \"$0\")\nexec \"$d/{exe}\" \"$d/{phar}\" \"$@\"\n"),
        )?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        return Ok(dir);
    }
    #[allow(unreachable_code)]
    let win = |p: &str| p.replace('/', "\\");
    fs::write(
        dir.join("composer.bat"),
        format!(
            "@echo off\r\n\"%~dp0{}\" \"%~dp0{}\" %*\r\n",
            win(&exe),
            win(&phar)
        ),
    )?;
    // Git Bash does not run .bat files by bare name.
    fs::write(
        dir.join("composer"),
        format!("#!/bin/sh\nd=$(dirname \"$0\")\nexec \"$d/{exe}\" \"$d/{phar}\" \"$@\"\n"),
    )?;
    Ok(dir)
}

/// Every pinned tool (which must be installed), then the newest installed of the rest.
pub fn resolve() -> Result<Runtime> {
    let rt = available()?;
    if rt.tools.is_empty() {
        coded!(
            NOT_INSTALLED,
            "no runtimes installed yet. Fix: litenv install php 8.4"
        );
    }
    Ok(rt)
}

/// The same, also when LitEnv has no runtime at all: a project's program may be installed otherwise.
pub(crate) fn available() -> Result<Runtime> {
    available_in(&std::env::current_dir()?)
}

/// The runtimes of the project that `dir` is in. `park` starts projects from another folder.
pub(crate) fn available_in(dir: &Path) -> Result<Runtime> {
    let project = config::find_file_from(dir)
        .map(|p| config::load(&p))
        .transpose()?;
    let project = project.as_ref();
    let home = paths::home()?;
    let mut rt = Runtime {
        path: Vec::new(),
        env: Vec::new(),
        tools: Vec::new(),
    };
    let mut php = None;
    let mut composer = None;
    for tool in [
        "php",
        "node",
        "composer",
        "python",
        "go",
        "bun",
        "deno",
        "java",
        "git",
        "mariadb",
        "mysql",
        "postgres",
        "redis",
        "meilisearch",
    ] {
        // MariaDB and MySQL both ship a `mysql` command; only the project's own goes on PATH.
        let engine = project
            .and_then(|p| p.db.as_ref())
            .map(|d| d.engine.as_str());
        if matches!(
            (tool, engine),
            ("mariadb", Some("mysql")) | ("mysql", Some("mariadb"))
        ) {
            continue;
        }
        let want = pinned(project, tool);
        let Some(version) = install::installed_newest(tool, want)? else {
            if let Some(v) = want {
                coded!(
                    NOT_INSTALLED,
                    "{tool} {v} is not installed. Fix: litenv install {tool} {v}"
                );
            }
            continue;
        };
        let dir = install::install_dir(tool, &version)?;
        match tool {
            "php" => {
                let ini = webconf::write_php_ini(&home, &dir, &version, project)?.path;
                if let Some(conf) = ini.parent() {
                    rt.env.push(("PHPRC".into(), conf.display().to_string()));
                }
                php = Some(version.clone());
                rt.path.push(dir);
            }
            "composer" => composer = Some(version.clone()),
            "java" => {
                rt.env.push(("JAVA_HOME".into(), dir.display().to_string()));
                rt.path.push(program_dir(tool, &dir));
            }
            "python" => {
                // pip puts the programs it installs in Scripts.
                rt.path.push(dir.join("Scripts"));
                rt.path.push(dir);
            }
            _ => rt.path.push(program_dir(tool, &dir)),
        }
        rt.tools.push((tool, version));
    }
    if let (Some(php), Some(composer)) = (php, composer) {
        rt.path.push(composer_shim(&home, &php, &composer)?);
    }
    // corepack (pnpm, yarn) otherwise stops to ask before downloading.
    rt.env
        .push(("COREPACK_ENABLE_DOWNLOAD_PROMPT".into(), "0".into()));
    Ok(rt)
}

pub(crate) fn joined_path(front: &[PathBuf]) -> Result<OsString> {
    let old = std::env::var_os("PATH").unwrap_or_default();
    let all = front.iter().cloned().chain(std::env::split_paths(&old));
    std::env::join_paths(all).context("a runtime folder cannot be put on PATH")
}

/// Find `name` the way a shell would: `CreateProcess` alone does not find `npm.cmd` for `npm`. A name
/// with a folder in it (`vendor/bin/pint`) is looked up from `base`, not on PATH.
pub(crate) fn find_program(name: &str, path: &OsString, base: &Path) -> Option<PathBuf> {
    // Elsewhere a program has no extension. Trying `.exe` there finds Windows programs on the PATH that
    // WSL takes over from Windows.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let runs = |p: &PathBuf| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        if Path::new(name).components().count() > 1 {
            let full: PathBuf = base.join(name).components().collect();
            return Some(full).filter(runs);
        }
        return std::env::split_paths(path).map(|d| d.join(name)).find(runs);
    }
    #[allow(unreachable_code)]
    let given = Path::new(name);
    // Composer and npm put a Unix script without extension next to the .bat or .cmd, so that comes last.
    // `python3.13` has an "extension" too, so the others are still tried after the exact name.
    let exts: &[&str] = if given.extension().is_some() {
        &["", ".exe", ".cmd", ".bat", ".com"]
    } else {
        &[".exe", ".cmd", ".bat", ".com"]
    };
    if given.components().count() > 1 {
        let full: PathBuf = base.join(given).components().collect();
        return exts
            .iter()
            .chain(&[""])
            .map(|e| {
                let mut p = full.clone().into_os_string();
                p.push(e);
                PathBuf::from(p)
            })
            .find(|p| p.is_file());
    }
    std::env::split_paths(path)
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// `litenv run <cmd> [args]`: exit code of the command becomes ours.
pub fn run(command: &[String]) -> Result<()> {
    let (name, args) = command.split_first().context("give a command to run")?;
    let rt = resolve()?;
    let path = joined_path(&rt.path)?;
    let cwd = std::env::current_dir()?;
    let mut program = find_program(name, &path, &cwd);
    if program.is_none() && matches!(name.as_str(), "pnpm" | "yarn") {
        // Node ships corepack up to 24; `enable` adds the pnpm and yarn launchers next to node.
        if let Some(corepack) = find_program("corepack", &path, &cwd) {
            Command::new(corepack)
                .arg("enable")
                .env("PATH", &path)
                .status()?;
            program = find_program(name, &path, &cwd);
        }
    }
    let program = program.with_context(|| {
        format!("'{name}' not found. `litenv env --json` shows what is on the path")
    })?;
    let status = Command::new(&program)
        .args(args)
        .env("PATH", &path)
        .envs(rt.env.iter().map(|(k, v)| (k, v)))
        .status()
        .with_context(|| format!("running {}", program.display()))?;
    std::process::exit(status.code().unwrap_or(1));
}

/// `C:\a b` -> `/c/a b` for Git Bash.
fn msys_path(p: &str) -> String {
    let p = p.replace('\\', "/");
    match p.split_once(":/") {
        Some((drive, rest)) if drive.len() == 1 => {
            format!("/{}/{rest}", drive.to_ascii_lowercase())
        }
        _ => p,
    }
}

/// The lines a shell has to evaluate to use this project's runtimes.
fn script(shell: &str, rt: &Runtime) -> Result<String> {
    let dirs: Vec<String> = rt.path.iter().map(|p| p.display().to_string()).collect();
    let mut out = Vec::new();
    match shell {
        "powershell" => {
            let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
            out.push(format!(
                "$env:PATH = {} + ';' + $env:PATH",
                q(&dirs.join(";"))
            ));
            out.extend(rt.env.iter().map(|(k, v)| format!("$env:{k} = {}", q(v))));
        }
        "cmd" => {
            if dirs
                .iter()
                .chain(rt.env.iter().map(|(_, v)| v))
                .any(|s| s.contains(['"', '%']))
            {
                bail!("cannot write cmd syntax for a path containing \" or %");
            }
            out.push(format!("set \"PATH={};%PATH%\"", dirs.join(";")));
            out.extend(rt.env.iter().map(|(k, v)| format!("set \"{k}={v}\"")));
        }
        "bash" => {
            let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
            let dirs: Vec<String> = dirs.iter().map(|d| msys_path(d)).collect();
            out.push(format!("export PATH={}:\"$PATH\"", q(&dirs.join(":"))));
            out.extend(rt.env.iter().map(|(k, v)| format!("export {k}={}", q(v))));
        }
        other => bail!("unknown shell '{other}'; use cmd, powershell or bash"),
    }
    Ok(out.join("\n"))
}

pub fn env(shell: &str, json_out: bool) -> Result<()> {
    let rt = resolve()?;
    if json_out {
        let tools: Vec<_> = rt
            .tools
            .iter()
            .map(|(t, v)| json!({ "tool": t, "version": v }))
            .collect();
        let vars: serde_json::Map<_, _> =
            rt.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        println!(
            "{}",
            json!({ "ok": true, "path": rt.path, "env": vars, "tools": tools })
        );
    } else {
        println!("{}", script(shell, &rt)?);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn windows_programs_on_the_path_are_not_picked() {
        let d = tempfile::tempdir().unwrap();
        let (win, own) = (d.path().join("win"), d.path().join("own"));
        for (dir, name, mode) in [
            (&win, "php.exe", 0o755),
            (&win, "php", 0o644),
            (&own, "php", 0o755),
        ] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(name), "").unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        let path = std::env::join_paths([&win, &own]).unwrap();
        assert_eq!(find_program("php", &path, d.path()), Some(own.join("php")));
        assert_eq!(
            find_program("./own/php", &path, d.path()),
            Some(own.join("php"))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> Runtime {
        Runtime {
            path: vec![PathBuf::from(r"C:\Users\O'Neil\bin")],
            env: vec![("PHPRC".into(), r"C:\conf".into())],
            tools: Vec::new(),
        }
    }

    #[test]
    fn each_shell_gets_its_own_quoting() {
        assert_eq!(
            script("powershell", &rt()).unwrap(),
            "$env:PATH = 'C:\\Users\\O''Neil\\bin' + ';' + $env:PATH\n$env:PHPRC = 'C:\\conf'"
        );
        assert!(
            script("cmd", &rt())
                .unwrap()
                .starts_with("set \"PATH=C:\\Users\\O'Neil\\bin;%PATH%\"\n")
        );
        assert!(
            script("bash", &rt())
                .unwrap()
                .starts_with("export PATH='/c/Users/O'\\''Neil/bin':\"$PATH\"\n")
        );
        assert!(script("fish", &rt()).is_err());
    }

    #[test]
    fn composer_launchers_of_two_php_versions_coexist() {
        let home = tempfile::Builder::new().prefix("José-").tempdir().unwrap();
        let a = composer_shim(home.path(), "8.3.38", "2.11.4").unwrap();
        let b = composer_shim(home.path(), "8.4.29", "2.11.4").unwrap();
        assert_ne!(a, b);
        for (dir, php) in [(&a, "8.3.38"), (&b, "8.4.29")] {
            let files: &[&str] = if cfg!(windows) {
                &["composer.bat", "composer"]
            } else {
                &["composer"]
            };
            for file in files {
                let text = fs::read_to_string(dir.join(file)).unwrap();
                assert!(text.contains(php) && text.is_ascii(), "{text}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn programs_are_found_with_windows_extensions() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("npm.cmd"), "").unwrap();
        let path = OsString::from(d.path());
        let find = |name: &str| find_program(name, &path, d.path());
        assert_eq!(find("npm"), Some(d.path().join("npm.cmd")));
        assert_eq!(find("yarn"), None);
        fs::write(d.path().join("python3.13.exe"), "").unwrap();
        assert_eq!(find("python3.13"), Some(d.path().join("python3.13.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn a_program_in_the_project_is_found_from_the_project_folder() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("vendor").join("bin");
        fs::create_dir_all(&bin).unwrap();
        for f in ["pint", "pint.bat", "only-sh"] {
            fs::write(bin.join(f), "").unwrap();
        }
        let find = |name: &str| find_program(name, &OsString::new(), d.path());
        assert_eq!(find("vendor/bin/pint"), Some(bin.join("pint.bat")));
        assert_eq!(find("./vendor/bin/pint.bat"), Some(bin.join("pint.bat")));
        assert_eq!(find("vendor/bin/only-sh"), Some(bin.join("only-sh")));
        assert_eq!(find("vendor/bin/nope"), None);
    }
}
