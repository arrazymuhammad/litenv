use crate::{config, paths};
use anyhow::{Context, Result, bail};
use std::io::ErrorKind;

const MARK: &str = "# litenv";

/// What ends a line we add.
const EOL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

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

/// The hosts file has no declared encoding, and other tools write comments in the local code page. One
/// char per byte (Latin-1) reads any of them, and `encode` gives back exactly the same bytes.
fn decode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

/// Undoes `decode`. What we add is ASCII, so every char fits.
fn encode(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

fn read_hosts() -> Result<String> {
    let path = paths::hosts_file();
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(decode(&bytes))
}

/// `plan` for several domains at once.
fn plan_all(text: &str, action: Action, domains: &[&str]) -> Option<String> {
    let mut new: Option<String> = None;
    for d in domains {
        if let Some(t) = plan(new.as_deref().unwrap_or(text), action, d) {
            new = Some(t);
        }
    }
    new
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
                out.push_str(EOL);
            }
            out.push_str(&wanted);
            out.push_str(EOL);
            Some(out)
        }
        Action::Remove => {
            if !is_linked(text, domain) {
                return None;
            }
            // Other lines keep their own line endings.
            Some(
                text.split_inclusive('\n')
                    .filter(|l| l.trim() != wanted)
                    .collect(),
            )
        }
    }
}

/// Write the change directly. Returns Ok(false) when nothing needed changing.
fn apply_direct(action: Action, domains: &[&str]) -> std::io::Result<bool> {
    let path = paths::hosts_file();
    let text = decode(&std::fs::read(&path)?);
    match plan_all(&text, action, domains) {
        None => Ok(false),
        Some(new_text) => {
            std::fs::write(&path, encode(&new_text))?;
            Ok(true)
        }
    }
}

/// Entry point of the hidden elevated helper: `litenv hosts-apply <add|remove> <domain>...`.
/// Only touches lines that end with the litenv marker, and only for .test/.localhost domains.
pub fn apply_elevated(action: &str, domains: &[String]) -> Result<()> {
    let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
    for d in &domains {
        config::check_domain(d)?;
    }
    let action = Action::parse(action)?;
    apply_direct(action, &domains).context("writing hosts file")?;
    Ok(())
}

/// Re-run this executable through UAC (one prompt) for the hosts-file step only.
/// Native `ShellExecuteExW` with the "runas" verb: no PowerShell, same behaviour from cmd, PowerShell and Git Bash.
#[cfg(windows)]
fn elevate(action: Action, domains: &[&str]) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NO_CONSOLE, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    const ERROR_CANCELLED: u32 = 1223;

    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain([0]).collect() };
    let exe = crate::paths::this_exe().context("cannot find litenv.exe path")?;
    // Each domain passed check_domain (letters, digits, '-', '.') and `action` is a fixed word, so no quoting is needed.
    let params = format!("hosts-apply {} {}", action.as_str(), domains.join(" "));
    let (verb, file, params) = (
        wide("runas".as_ref()),
        wide(exe.as_os_str()),
        wide(params.as_ref()),
    );

    // SAFETY: an all-zero SHELLEXECUTEINFOW is valid (null pointers, zero flags); the fields we need are set below.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = 0; // SW_HIDE

    // SAFETY: `info` is fully initialised and the three wide strings outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        // SAFETY: reads the calling thread's last error.
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            bail!("elevation was cancelled or denied (UAC); the hosts file was not changed");
        }
        bail!("could not start the elevated helper (Windows error {code})");
    }
    if info.hProcess.is_null() {
        bail!("the elevated helper did not return a process handle");
    }
    // SAFETY: `hProcess` is a valid handle we own because of SEE_MASK_NOCLOSEPROCESS; it is closed below.
    let (waited, ok, exit) = unsafe {
        let waited = WaitForSingleObject(info.hProcess, 120_000);
        let mut exit = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut exit) != 0;
        CloseHandle(info.hProcess);
        (waited, ok, exit)
    };
    if waited != WAIT_OBJECT_0 {
        bail!("the elevated helper did not finish within 2 minutes");
    }
    if !ok || exit != 0 {
        bail!("the elevated helper failed (exit code {exit}); the hosts file may be unchanged");
    }
    Ok(())
}

/// Re-run this executable through `sudo` for the hosts-file step only.
#[cfg(not(windows))]
fn elevate(action: Action, domains: &[&str]) -> Result<()> {
    let exe = crate::paths::this_exe().context("cannot find the litenv program")?;
    let status = crate::system_tools::sudo()
        .arg(&exe)
        .args(["hosts-apply", action.as_str()])
        .args(domains)
        .status();
    if status.is_ok_and(|s| s.success()) {
        return Ok(());
    }
    bail!(
        "the hosts file needs root and `sudo` did not allow it. Fix: sudo {} hosts-apply {} {}",
        exe.display(),
        action.as_str(),
        domains.join(" ")
    )
}

/// A hosts entry is removed only by the project the domain belongs to.
fn check_unlink(home: &std::path::Path, domain: &str, dir: &std::path::Path) -> Result<()> {
    crate::projects::check_domain_free(home, domain, dir)?;
    if crate::stack::foreign_site(home, domain, dir)? {
        bail!("{domain} is another project's site; its hosts entry stays");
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
    if action == Action::Remove {
        let file = config::find_file().context("project folder")?;
        let dir = file.parent().context("project folder")?;
        check_unlink(&paths::home()?, &domain, dir)?;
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

    apply(action, &[&domain])?;
    println!("{done_msg}");
    Ok(())
}

/// Writes the hosts file, asking for UAC if needed. Prints nothing on stdout.
fn apply(action: Action, domains: &[&str]) -> Result<()> {
    match apply_direct(action, domains) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            eprintln!(
                "{}",
                if cfg!(windows) {
                    "hosts file needs Administrator: asking Windows for permission (UAC)..."
                } else {
                    "hosts file needs root: running sudo..."
                }
            );
            elevate(action, domains)?;
            // The elevated window prints nothing we can see, so verify by reading the file again.
            let after = read_hosts()?;
            if plan_all(&after, action, domains).is_some() {
                bail!("the elevated step finished but the hosts file is unchanged");
            }
        }
        Err(e) => {
            return Err(e).with_context(|| format!("writing {}", paths::hosts_file().display()));
        }
    }
    Ok(())
}

/// Domains LitEnv added to the hosts file (lines carrying our mark).
fn marked_domains(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let (ip, domain) = (words.next()?, words.next()?);
            (ip == "127.0.0.1" && l.trim() == line_for(domain)).then(|| domain.to_string())
        })
        .collect()
}

pub fn linked_domains() -> Result<Vec<String>> {
    Ok(marked_domains(&read_hosts()?))
}

/// Silent link/unlink for `up`/`down`. Returns true if the hosts file had to change.
pub fn ensure(add: bool, domain: &str) -> Result<bool> {
    config::check_domain(domain)?;
    let action = if add { Action::Add } else { Action::Remove };
    if plan(&read_hosts()?, action, domain).is_none() {
        return Ok(false);
    }
    apply(action, &[domain])?;
    Ok(true)
}

/// Links several domains with one UAC prompt. Returns true if the hosts file had to change.
pub fn add_all(domains: &[String]) -> Result<bool> {
    let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
    for d in &domains {
        config::check_domain(d)?;
    }
    if plan_all(&read_hosts()?, Action::Add, &domains).is_none() {
        return Ok(false);
    }
    apply(Action::Add, &domains)?;
    Ok(true)
}

/// Removes several entries with one UAC prompt.
pub fn remove_all(domains: &[String]) -> Result<()> {
    let domains: Vec<&str> = domains.iter().map(String::as_str).collect();
    for d in &domains {
        config::check_domain(d)?;
    }
    if plan_all(&read_hosts()?, Action::Remove, &domains).is_some() {
        apply(Action::Remove, &domains)?;
    }
    Ok(())
}

pub fn link(dry_run: bool) -> Result<()> {
    run(Action::Add, dry_run)
}

pub fn unlink(dry_run: bool) -> Result<()> {
    run(Action::Remove, dry_run)
}

#[cfg(test)]
mod marked_tests {
    use super::*;

    #[test]
    fn another_project_s_entry_is_not_unlinked() {
        let d = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let dir = d.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(config::FILE_NAME), "name='x'\ndomain='x.test'\n").unwrap();
            dir
        };
        let (a, b) = (folder("a"), folder("b"));
        crate::projects::claim_domain(d.path(), "x.test", &a).unwrap();
        assert!(check_unlink(d.path(), "x.test", &a).is_ok());
        assert!(check_unlink(d.path(), "x.test", &b).is_err());
    }

    #[test]
    fn only_our_lines_are_listed() {
        let t = "127.0.0.1 localhost\n127.0.0.1 a.test # litenv\n127.0.0.1 b.test # laragon magic!\n# 127.0.0.1 c.test # litenv\n";
        assert_eq!(marked_domains(t), ["a.test"]);
    }

    #[test]
    fn several_entries_go_in_one_step() {
        let t = "127.0.0.1 a.test # litenv\n10.0.0.1 nas\n127.0.0.1 b.test # litenv\n";
        let all = ["a.test", "b.test", "c.test"];
        let left = plan_all(t, Action::Remove, &all).unwrap();
        assert_eq!(left, "10.0.0.1 nas\n");
        assert!(plan_all(&left, Action::Remove, &all).is_none());
    }

    #[test]
    fn everything_else_in_the_file_stays_byte_for_byte() {
        // a comment in a local code page (not UTF-8), and mixed line endings
        let old = b"# caf\xe9\n10.0.0.1 nas\r\n127.0.0.1 b.test";
        let added = plan(&decode(old), Action::Add, "a.test").unwrap();
        let mut want = old.to_vec();
        want.extend(format!("{EOL}127.0.0.1 a.test # litenv{EOL}").bytes());
        assert_eq!(encode(&added), want);
        assert!(plan(&added, Action::Add, "a.test").is_none());
        let removed = plan(&added, Action::Remove, "a.test").unwrap();
        assert_eq!(encode(&removed), [old.as_slice(), EOL.as_bytes()].concat());
        assert!(plan(&removed, Action::Remove, "a.test").is_none());
    }
}
