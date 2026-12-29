//! things that touch the Windows account: start projects at login, and remove LitEnv's traces.

use crate::{config, hosts, paths, stack, tls};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// The registry value name. Overridable so a test does not touch a real entry.
fn value_name() -> String {
    std::env::var("LITENV_AUTOSTART_NAME").unwrap_or_else(|_| "LitEnv".into())
}

fn reg(args: &[&str]) -> Result<bool> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let out = Command::new(PathBuf::from(root).join("System32").join("reg.exe"))
        .args(args)
        .output()
        .context("running reg.exe")?;
    Ok(out.status.success())
}

fn registered() -> Result<bool> {
    reg(&["query", RUN_KEY, "/v", &value_name()])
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
fn login_command(exe: &Path, home: &Path) -> String {
    format!(
        "\"{}\" autostart run --home \"{}\"",
        exe.display(),
        home.display()
    )
}

#[derive(clap::Subcommand)]
pub enum Autostart {
    /// Start this project when you log in to Windows
    Enable,
    /// Stop starting this project at login
    Disable,
    /// Which projects start at login
    Status,
    /// What Windows runs at login: `up` for every listed project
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
            if !list.contains(&dir) {
                list.push(dir);
            }
            save(&home, &list)?;
            let command = login_command(&std::env::current_exe()?, &home);
            if !reg(&[
                "add",
                RUN_KEY,
                "/v",
                &value_name(),
                "/t",
                "REG_SZ",
                "/d",
                &command,
                "/f",
            ])? {
                bail!("could not write the login entry under {RUN_KEY}");
            }
        }
        Autostart::Disable => {
            let dir = project_dir()?;
            list.retain(|p| p != &dir);
            save(&home, &list)?;
            if list.is_empty() {
                remove_login_entry()?;
            }
        }
        Autostart::Status => {}
        Autostart::Run { .. } => {
            let exe = std::env::current_exe()?;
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
    let on = registered()?;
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

fn remove_login_entry() -> Result<()> {
    if registered()? && !reg(&["delete", RUN_KEY, "/v", &value_name(), "/f"])? {
        bail!("could not remove the login entry under {RUN_KEY}");
    }
    Ok(())
}

// ---------- purge ----------

/// Removing folders under a mistyped `LITENV_HOME` would be a disaster.
fn check_purge_home(home: &Path, user: &Path) -> Result<()> {
    if home.parent().is_none() || home.parent() == Some(home) || user.starts_with(home) {
        bail!(
            "refusing to purge {}: it is a drive or your profile folder. Check LITENV_HOME",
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
    let ca_trusted = tls::load_ca(&home)?
        .map(|ca| tls::is_trusted(&ca))
        .transpose()?
        .unwrap_or(false);
    let login = registered()?;
    if !yes {
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "applied": false, "folders": folders, "hosts": domains,
                        "ca_trusted": ca_trusted, "login_entry": login })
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
                println!("  the trusted LitEnv CA (Windows asks to confirm)");
            }
            if login {
                println!("  the start-at-login entry");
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
    if login {
        remove_login_entry()?;
    }
    for d in &domains {
        hosts::ensure(false, d)?;
    }
    if ca_trusted {
        tls::remove_trust(&home)?;
    }
    for f in &folders {
        fs::remove_dir_all(f).with_context(|| format!("removing {}", f.display()))?;
    }
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "applied": true, "folders": folders, "hosts": domains,
                    "ca_trusted": ca_trusted, "login_entry": login })
        );
    } else {
        println!("removed. `litenv.exe` itself and your projects are untouched");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purge_refuses_a_profile_or_drive() {
        let user = Path::new(r"C:\Users\K");
        for bad in [r"C:\", r"C:\Users", r"C:\Users\K"] {
            assert!(check_purge_home(Path::new(bad), user).is_err(), "{bad}");
        }
        assert!(check_purge_home(Path::new(r"C:\Users\K\.litenv"), user).is_ok());
        assert!(check_purge_home(Path::new(r"D:\litenv"), user).is_ok());
    }

    #[test]
    fn the_login_command_quotes_both_paths() {
        assert_eq!(
            login_command(Path::new(r"C:\a b\litenv.exe"), Path::new(r"C:\h")),
            "\"C:\\a b\\litenv.exe\" autostart run --home \"C:\\h\""
        );
    }
}
