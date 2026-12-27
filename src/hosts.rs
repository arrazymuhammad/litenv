use crate::{config, paths};
use anyhow::{Context, Result, bail};
use std::io::ErrorKind;
use std::process::Command;

const MARK: &str = "# litenv";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Add,
    Remove,
}

impl Action {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "add" => Ok(Action::Add),
            "remove" => Ok(Action::Remove),
            other => bail!("unknown hosts action '{other}' (expected add or remove)"),
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Action::Add => "add",
            Action::Remove => "remove",
        }
    }
}

fn line_for(domain: &str) -> String {
    format!("127.0.0.1 {domain} {MARK}")
}

fn read_hosts() -> Result<String> {
    let path = paths::hosts_file();
    std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
}

fn is_linked(text: &str, domain: &str) -> bool {
    let wanted = line_for(domain);
    text.lines().any(|l| l.trim() == wanted)
}

/// Compute the new hosts content, or None when nothing needs to change.
fn plan(text: &str, action: Action, domain: &str) -> Option<String> {
    let wanted = line_for(domain);
    match action {
        Action::Add => {
            if is_linked(text, domain) {
                return None;
            }
            let mut out = text.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str("\r\n");
            }
            out.push_str(&wanted);
            out.push_str("\r\n");
            Some(out)
        }
        Action::Remove => {
            if !is_linked(text, domain) {
                return None;
            }
            let kept: Vec<&str> = text.lines().filter(|l| l.trim() != wanted).collect();
            Some(kept.join("\r\n") + "\r\n")
        }
    }
}

/// Write the change directly. Returns Ok(false) when nothing needed changing.
fn apply_direct(action: Action, domain: &str) -> std::io::Result<bool> {
    let path = paths::hosts_file();
    let text = std::fs::read_to_string(&path)?;
    match plan(&text, action, domain) {
        None => Ok(false),
        Some(new_text) => {
            std::fs::write(&path, new_text)?;
            Ok(true)
        }
    }
}

/// Entry point of the hidden elevated helper: `litenv hosts-apply <add|remove> <domain>`.
/// Only touches lines that end with the litenv marker, and only for .test/.localhost domains.
pub fn apply_elevated(action: &str, domain: &str) -> Result<()> {
    config::check_domain(domain)?;
    let action = Action::parse(action)?;
    apply_direct(action, domain).context("writing hosts file")?;
    Ok(())
}

/// Re-run this executable through UAC (one prompt) for the hosts-file step only.
fn elevate(action: Action, domain: &str) -> Result<()> {
    let exe = std::env::current_exe().context("cannot find litenv.exe path")?;
    let exe = exe.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Start-Process -FilePath '{exe}' -ArgumentList 'hosts-apply','{}','{domain}' -Verb RunAs -WindowStyle Hidden -Wait",
        action.as_str()
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()
        .context("starting powershell for elevation")?;
    if !status.success() {
        bail!("elevation was cancelled or denied (UAC); the hosts file was not changed");
    }
    Ok(())
}

fn run(action: Action, dry_run: bool) -> Result<()> {
    let project = config::load_current()?;
    let domain = project.domain;
    let text = read_hosts()?;
    let path = paths::hosts_file();
    let (done_msg, noop_msg) = match action {
        Action::Add => (
            format!("linked {domain} -> 127.0.0.1"),
            format!("already linked: {domain}"),
        ),
        Action::Remove => (
            format!("unlinked {domain}"),
            format!("not linked: {domain}"),
        ),
    };

    if plan(&text, action, &domain).is_none() {
        println!("{noop_msg}");
        return Ok(());
    }
    if dry_run {
        let verb = if action == Action::Add {
            "append to"
        } else {
            "remove from"
        };
        println!("would {verb} {}: {}", path.display(), line_for(&domain));
        return Ok(());
    }

    match apply_direct(action, &domain) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            eprintln!("hosts file needs Administrator: asking Windows for permission (UAC)...");
            elevate(action, &domain)?;
            // The elevated window prints nothing we can see, so verify by reading the file again.
            let after = read_hosts()?;
            let ok = match action {
                Action::Add => is_linked(&after, &domain),
                Action::Remove => !is_linked(&after, &domain),
            };
            if !ok {
                bail!("the elevated step finished but the hosts file is unchanged");
            }
        }
        Err(e) => return Err(e).with_context(|| format!("writing {}", path.display())),
    }
    println!("{done_msg}");
    Ok(())
}

pub fn link(dry_run: bool) -> Result<()> {
    run(Action::Add, dry_run)
}

pub fn unlink(dry_run: bool) -> Result<()> {
    run(Action::Remove, dry_run)
}
