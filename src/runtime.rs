//! M4b: `litenv run` and `litenv env`. Puts the runtimes this project chose in front of PATH, without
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
        "mariadb" | "postgres" | "go" | "java" => dir.join("bin"),
        "git" => dir.join("cmd"),
        _ => dir.to_path_buf(),
    }
}

/// The version the project pins for `tool`, if it pins one.
fn pinned<'a>(project: Option<&'a config::Project>, tool: &str) -> Option<&'a str> {
    let p = project?;
    match tool {
        "php" => p.php.as_ref().map(|c| c.version.as_str()),
        "mariadb" | "postgres" => {
            p.db.as_ref()
                .filter(|d| d.engine == tool)
                .and_then(|d| d.version.as_deref())
        }
        _ => p.tools.get(tool).map(String::as_str),
    }
}

/// `composer` is a .phar; this gives it a command name that uses the project's PHP.
fn composer_shim(home: &Path, php: &Path, phar: &Path) -> Result<PathBuf> {
    let (php, phar) = (php.display().to_string(), phar.display().to_string());
    if [&php, &phar].iter().any(|s| s.contains(['"', '%', '\n'])) {
        bail!("cannot write a composer launcher for a path containing \" or %");
    }
    let dir = home.join("shims");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("composer.bat"),
        format!("@echo off\r\n\"{php}\" \"{phar}\" %*\r\n"),
    )?;
    // Git Bash does not run .bat files by bare name.
    fs::write(
        dir.join("composer"),
        format!(
            "#!/bin/sh\nexec \"{}\" \"{}\" \"$@\"\n",
            php.replace('\\', "/"),
            phar.replace('\\', "/")
        ),
    )?;
    Ok(dir)
}

/// Every pinned tool (which must be installed), then the newest installed of the rest.
pub fn resolve() -> Result<Runtime> {
    let project = config::find_file().map(|p| config::load(&p)).transpose()?;
    let project = project.as_ref();
    let home = paths::home()?;
    let mut rt = Runtime {
        path: Vec::new(),
        env: Vec::new(),
        tools: Vec::new(),
    };
    let mut php_exe = None;
    let mut phar = None;
    for tool in [
        "php", "node", "composer", "python", "go", "bun", "deno", "java", "git", "mariadb",
        "postgres",
    ] {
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
                php_exe = Some(dir.join("php.exe"));
                rt.path.push(dir);
            }
            "composer" => phar = Some(dir.join("composer.phar")),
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
    if let (Some(php), Some(phar)) = (php_exe, phar) {
        rt.path.push(composer_shim(&home, &php, &phar)?);
    }
    if rt.tools.is_empty() {
        coded!(
            NOT_INSTALLED,
            "no runtimes installed yet. Fix: litenv install php 8.4"
        );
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

/// Find `name` the way a shell would: `CreateProcess` alone does not find `npm.cmd` for `npm`.
pub(crate) fn find_program(name: &str, path: &OsString) -> Option<PathBuf> {
    let given = Path::new(name);
    if given.components().count() > 1 {
        return Some(given.to_path_buf());
    }
    let exts: &[&str] = if given.extension().is_some() {
        &[""]
    } else {
        &[".exe", ".cmd", ".bat", ".com"]
    };
    std::env::split_paths(path)
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// `litenv run <cmd> [args]`: exit code of the command becomes ours.
pub fn run(command: &[String]) -> Result<()> {
    let (name, args) = command.split_first().context("give a command to run")?;
    let rt = resolve()?;
    let path = joined_path(&rt.path)?;
    let mut program = find_program(name, &path);
    if program.is_none() && matches!(name.as_str(), "pnpm" | "yarn") {
        // Node ships corepack up to 24; `enable` adds the pnpm and yarn launchers next to node.
        if let Some(corepack) = find_program("corepack", &path) {
            Command::new(corepack)
                .arg("enable")
                .env("PATH", &path)
                .status()?;
            program = find_program(name, &path);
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
    fn programs_are_found_with_windows_extensions() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("npm.cmd"), "").unwrap();
        let path = OsString::from(d.path());
        assert_eq!(find_program("npm", &path), Some(d.path().join("npm.cmd")));
        assert_eq!(find_program("yarn", &path), None);
    }
}
