//! Things that touch the user's account: start projects at login, and remove LitEnv's traces.

use crate::{config, hosts, paths, stack, tls};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// The registry value name. Overridable so a test does not touch a real entry.
fn value_name() -> String {
    std::env::var("LITENV_AUTOSTART_NAME").unwrap_or_else(|_| "LitEnv".into())
}

#[cfg(windows)]
/// What reg.exe printed, or `None` if it failed.
fn reg(args: &[&str]) -> Result<Option<String>> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let out = Command::new(PathBuf::from(root).join("System32").join("reg.exe"))
        .args(args)
        .output()
        .context("running reg.exe")?;
    Ok(out
        .status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
}

#[cfg(windows)]
fn home_arg(home: &Path) -> String {
    format!("--home \"{}\"", home.display())
}

#[cfg(windows)]
/// The login entry in reg.exe's answer starts the projects of `home`. There is one entry per Windows
/// account, and it may belong to another LitEnv home.
fn is_for_home(answer: &str, home: &Path) -> bool {
    let want = home_arg(home).to_lowercase();
    // reg.exe answers in the console's code page, so other letters do not compare.
    !want.is_ascii() || answer.to_lowercase().contains(&want)
}

#[cfg(windows)]
fn registered(home: &Path) -> Result<bool> {
    Ok(reg(&["query", RUN_KEY, "/v", &value_name()])?.is_some_and(|a| is_for_home(&a, home)))
}

/// The login entry on a Linux desktop: a file every desktop environment runs at login.
#[cfg(unix)]
fn entry_file() -> Result<PathBuf> {
    let config = dirs::config_dir().context("no ~/.config")?;
    Ok(config
        .join("autostart")
        .join(format!("{}.desktop", value_name().to_lowercase())))
}

/// An argument of `Exec=`. Characters that would need the specification's double escaping are refused.
#[cfg(unix)]
fn exec_arg(path: &Path) -> Result<String> {
    let text = path.display().to_string();
    if text.chars().any(|c| "\"`$\\".contains(c) || c.is_control()) {
        bail!("a login entry cannot name {text}: it holds a quote, $, backslash or line break");
    }
    Ok(format!("\"{}\"", text.replace('%', "%%")))
}

#[cfg(unix)]
fn desktop_entry(exe: &Path, home: &Path) -> Result<String> {
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=LitEnv\nComment=Starts your LitEnv projects\n\
         Exec={} autostart run --home {}\nTerminal=false\n",
        exec_arg(exe)?,
        exec_arg(home)?
    ))
}

#[cfg(unix)]
fn registered(home: &Path) -> Result<bool> {
    let want = format!("--home {}", exec_arg(home)?);
    Ok(fs::read_to_string(entry_file()?).is_ok_and(|t| t.contains(&want)))
}

fn list_file(home: &Path) -> PathBuf {
    home.join("conf").join("autostart.json")
}

fn projects(home: &Path) -> Vec<PathBuf> {
    fs::read_to_string(list_file(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save(home: &Path, list: &[PathBuf]) -> Result<()> {
    fs::create_dir_all(home.join("conf"))?;
    fs::write(list_file(home), serde_json::to_string_pretty(list)?)?;
    Ok(())
}

fn project_dir() -> Result<PathBuf> {
    let file = config::find_file().ok_or_else(|| {
        crate::error::Coded::new(
            crate::error::NO_PROJECT,
            format!("no {} found; run `litenv init` first", config::FILE_NAME),
        )
    })?;
    Ok(file.parent().context("project folder")?.to_path_buf())
}

/// The command Windows runs at login.
#[cfg(windows)]
fn login_command(exe: &Path, home: &Path) -> String {
    format!("\"{}\" autostart run {}", exe.display(), home_arg(home))
}

#[cfg(windows)]
fn register(exe: &Path, home: &Path) -> Result<()> {
    let command = login_command(exe, home);
    let added = reg(&[
        "add",
        RUN_KEY,
        "/v",
        &value_name(),
        "/t",
        "REG_SZ",
        "/d",
        &command,
        "/f",
    ])?;
    if added.is_none() {
        bail!("could not write the login entry under {RUN_KEY}");
    }
    Ok(())
}

#[cfg(unix)]
fn register(exe: &Path, home: &Path) -> Result<()> {
    let file = entry_file()?;
    let text = desktop_entry(exe, home)?;
    fs::create_dir_all(file.parent().context("autostart folder")?)?;
    fs::write(&file, text).with_context(|| format!("writing {}", file.display()))
}

#[derive(clap::Subcommand)]
pub enum Autostart {
    /// Start this project when you log in
    Enable,
    /// Stop starting this project at login
    Disable,
    /// Which projects start at login
    Status,
    /// What runs at login: `up` for every listed project
    #[command(hide = true)]
    Run {
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

pub fn autostart(action: Autostart, json_out: bool) -> Result<()> {
    if let Autostart::Run { home: Some(home) } = &action {
        // SAFETY: single-threaded at this point; children inherit it.
        unsafe { std::env::set_var("LITENV_HOME", home) };
    }
    let home = paths::home()?;
    let mut list = projects(&home);
    match action {
        Autostart::Enable => {
            let dir = project_dir()?;
            if !list.iter().any(|p| paths::same(p, &dir)) {
                list.push(dir);
            }
            save(&home, &list)?;
            register(&crate::paths::this_exe()?, &home)?;
        }
        Autostart::Disable => {
            let dir = project_dir()?;
            list.retain(|p| !paths::same(p, &dir));
            save(&home, &list)?;
            if list.is_empty() {
                remove_login_entry(&home)?;
            }
        }
        Autostart::Status => {}
        Autostart::Run { .. } => {
            let exe = crate::paths::this_exe()?;
            let mut failed = 0;
            for dir in &list {
                let ok = Command::new(&exe)
                    .args(["up", "--json"])
                    .current_dir(dir)
                    .stdin(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                failed += usize::from(!ok);
            }
            if failed > 0 {
                bail!("{failed} of {} projects did not start", list.len());
            }
            return Ok(());
        }
    }
    let on = registered(&home)?;
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "registered": on, "projects": list })
        );
    } else if list.is_empty() {
        println!("nothing starts at login");
    } else {
        println!(
            "starts at login{}:",
            if on { "" } else { " (no login entry!)" }
        );
        for p in &list {
            println!("  {}", p.display());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn remove_login_entry(home: &Path) -> Result<()> {
    if registered(home)? {
        let file = entry_file()?;
        fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
    }
    Ok(())
}

#[cfg(windows)]
fn remove_login_entry(home: &Path) -> Result<()> {
    if registered(home)? && reg(&["delete", RUN_KEY, "/v", &value_name(), "/f"])?.is_none() {
        bail!("could not remove the login entry under {RUN_KEY}");
    }
    Ok(())
}

// ---------- purge ----------

/// Removing `bin`, `data`, `logs`... under a mistyped `LITENV_HOME` would be a disaster.
fn check_purge_home(home: &Path, user: &Path) -> Result<()> {
    // A folder may be reached through a link, and Windows ignores case; `Path` compares neither.
    let real = |p: &Path| {
        let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        if !cfg!(windows) {
            return p;
        }
        PathBuf::from(
            p.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_lowercase(),
        )
    };
    let (h, u) = (real(home), real(user));
    if h.parent().is_none() || u.starts_with(&h) {
        bail!(
            "refusing to purge {}: it is a drive or your profile folder. Check LITENV_HOME",
            home.display()
        );
    }
    if let Some(sign) = [config::FILE_NAME, ".git", "composer.json", "package.json"]
        .iter()
        .find(|f| home.join(f).exists())
    {
        bail!(
            "refusing to purge {}: it holds a project ({sign}). Check LITENV_HOME",
            home.display()
        );
    }
    Ok(())
}

pub fn purge(yes: bool, data: bool, json_out: bool) -> Result<()> {
    let home = paths::home()?;
    check_purge_home(&home, &dirs::home_dir().context("no user profile")?)?;
    let mut parts = vec!["bin", "cache", "conf", "run", "logs", "ca", "shims"];
    if data {
        parts.extend(["data", "backups"]);
    }
    let folders: Vec<PathBuf> = parts
        .iter()
        .map(|p| home.join(p))
        .filter(|p| p.is_dir())
        .collect();
    let domains = hosts::linked_domains()?;
    let ca_trusted = tls::ca_name_on_disk(&home)?
        .map(|name| tls::is_trusted(&name))
        .transpose()?
        .unwrap_or(false);
    let login = registered(&home)?;
    let skills = crate::skill::installed()?;
    // Only the person's own home: a purge of another one must not change their PATH.
    let path_commands = std::env::var_os("LITENV_HOME").is_none() && crate::globalphp::enabled()?;
    if !yes {
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "applied": false, "folders": folders, "hosts": domains,
                        "ca_trusted": ca_trusted, "login_entry": login, "skills": skills,
                        "path_commands": path_commands })
            );
        } else {
            println!("purge would stop every service, then remove:");
            for f in &folders {
                println!("  {}", f.display());
            }
            for d in &domains {
                println!("  hosts entry {d} (asks for administrator rights)");
            }
            if ca_trusted {
                println!("  the trusted LitEnv CA (the system asks to confirm)");
            }
            if login {
                println!("  the start-at-login entry");
            }
            for s in &skills {
                println!("  the skill for AI agents {}", s.display());
            }
            if path_commands {
                println!("  LitEnv's `php` and `composer` from your PATH");
            }
            if !data {
                println!("databases and backups are kept (add --data to delete them too)");
            }
            println!("\nnothing was removed; run again with --yes");
        }
        return Ok(());
    }
    // Order matters: services hold files open, and the CA files are needed to untrust it.
    stack::stop_everything()?;
    crate::ui::stop(&home);
    crate::tray::close();
    if login {
        remove_login_entry(&home)?;
    }
    hosts::remove_all(&domains)?;
    if ca_trusted {
        tls::remove_trust(&home)?;
    }
    crate::skill::remove_all()?;
    if path_commands {
        crate::globalphp::disable_if_enabled()?;
    }
    for f in &folders {
        fs::remove_dir_all(f).with_context(|| format!("removing {}", f.display()))?;
    }
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "applied": true, "folders": folders, "hosts": domains,
                    "ca_trusted": ca_trusted, "login_entry": login, "skills": skills,
                    "path_commands": path_commands })
        );
    } else {
        println!("removed. litenv itself and your projects are untouched");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_login_entry_quotes_both_paths_and_refuses_what_it_cannot() {
        let text = desktop_entry(Path::new("/a b/litenv"), Path::new("/h/50%")).unwrap();
        assert!(text.contains("Exec=\"/a b/litenv\" autostart run --home \"/h/50%%\"\n"));
        assert!(desktop_entry(Path::new("/a/$x"), Path::new("/h")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn purge_refuses_a_home_folder_or_the_root() {
        let user = Path::new("/home/k");
        for bad in ["/", "/home", "/home/k"] {
            assert!(check_purge_home(Path::new(bad), user).is_err(), "{bad}");
        }
        assert!(check_purge_home(Path::new("/home/k/.litenv"), user).is_ok());
        // Another folder: names that differ in case are different here.
        assert!(check_purge_home(Path::new("/home/K"), user).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn purge_refuses_a_profile_or_drive() {
        let user = Path::new(r"C:\Users\K");
        for bad in [r"C:\", r"C:\Users", r"C:\Users\K"] {
            assert!(check_purge_home(Path::new(bad), user).is_err(), "{bad}");
        }
        assert!(check_purge_home(Path::new(r"C:\Users\K\.litenv"), user).is_ok());
        assert!(check_purge_home(Path::new(r"D:\litenv"), user).is_ok());
        assert!(check_purge_home(Path::new(r"c:\users\k"), user).is_err());
    }

    #[test]
    fn purge_refuses_a_project_folder() {
        let d = tempfile::tempdir().unwrap();
        let user = Path::new(r"C:\Users\K");
        assert!(check_purge_home(d.path(), user).is_ok());
        fs::write(d.path().join("composer.json"), "{}").unwrap();
        assert!(check_purge_home(d.path(), user).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_login_entry_of_another_home_is_not_ours() {
        let answer = format!(
            "\r\n{RUN_KEY}\r\n    LitEnv    REG_SZ    {}\r\n",
            login_command(
                Path::new(r"C:\x\litenv.exe"),
                Path::new(r"C:\Users\K\.litenv")
            )
        );
        assert!(is_for_home(&answer, Path::new(r"c:\users\k\.litenv")));
        assert!(!is_for_home(&answer, Path::new(r"D:\scratch")));
        assert!(!is_for_home(&answer, Path::new(r"C:\Users\K")));
    }

    #[cfg(windows)]
    #[test]
    fn the_login_command_quotes_both_paths() {
        assert_eq!(
            login_command(Path::new(r"C:\a b\litenv.exe"), Path::new(r"C:\h")),
            "\"C:\\a b\\litenv.exe\" autostart run --home \"C:\\h\""
        );
    }
}
