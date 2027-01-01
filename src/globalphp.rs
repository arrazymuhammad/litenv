//! `php` and `composer` for every terminal. `litenv path enable` puts two copies of this program, named
//! php.exe and composer.exe, into a folder on the user's PATH. Run under such a name, LitEnv starts the
//! version the project of the current folder pins, like a virtual environment with nothing to activate.

use anyhow::{Result, bail};

/// What `litenv path` does.
#[derive(clap::Subcommand)]
pub enum Action {
    /// Make `php` and `composer` work in any terminal; they follow the project's litenv.toml
    Enable {
        /// Behind a PHP that is on PATH already, which then stays the one that runs
        #[arg(long)]
        last: bool,
        /// Only renew the two programs, if they are there (after an update)
        #[arg(long, conflicts_with = "last")]
        refresh: bool,
    },
    /// Take `php` and `composer` off PATH again
    Disable,
    /// Which `php` and `composer` a new terminal runs
    Status,
}

#[cfg(windows)]
pub use windows::{disable_if_enabled, enabled, refresh, run, shim, shim_name};

#[cfg(not(windows))]
pub fn shim_name() -> Option<&'static str> {
    None
}

#[cfg(not(windows))]
pub fn shim(_tool: &str) -> ! {
    unreachable!("no shim is made on this system")
}

#[cfg(not(windows))]
pub fn refresh() -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn enabled() -> Result<bool> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn disable_if_enabled() -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn run(_action: Action, _json: bool) -> Result<()> {
    bail!(
        "`litenv path` is for Windows. Here, `litenv run php` or `eval \"$(litenv env --shell bash)\"` uses the project's PHP"
    )
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::error::coded;
    use crate::{config, install, paths, runtime, selfupdate, webconf};
    use anyhow::Context;
    use serde_json::json;
    use std::fs;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, RRF_NOEXPAND,
        RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };

    const TOOLS: [&str; 2] = ["php", "composer"];
    const USER_KEY: &str = "Environment";
    const MACHINE_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

    /// `php` or `composer`, when this program runs under that name.
    pub fn shim_name() -> Option<&'static str> {
        let exe = std::env::current_exe().ok()?;
        let stem = exe.file_stem()?.to_str()?;
        TOOLS.into_iter().find(|t| stem.eq_ignore_ascii_case(t))
    }

    /// Runs the real program and ends with its exit code.
    pub fn shim(tool: &str) -> ! {
        match forward(tool) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("litenv ({tool}): {e:#}");
                std::process::exit(1);
            }
        }
    }

    /// The version `tool` runs: the project's pin, else the newest installed.
    fn version_of(tool: &str, want: Option<&str>) -> Result<String> {
        if let Some(v) = install::installed_newest(tool, want)? {
            return Ok(v);
        }
        match want {
            // Another version in its place would run the project on something it did not ask for.
            Some(v) => coded!(
                NOT_INSTALLED,
                "this project wants {tool} {v}, which is not installed. Fix: litenv install {tool} {v}"
            ),
            None => coded!(
                NOT_INSTALLED,
                "no {tool} is installed. Fix: litenv install {tool}"
            ),
        }
    }

    fn forward(tool: &str) -> Result<i32> {
        let project = config::find_file_from(&std::env::current_dir()?)
            .map(|p| config::load(&p))
            .transpose()?;
        let project = project.as_ref();
        let home = paths::home()?;
        let want = project
            .and_then(|p| p.php.as_ref())
            .map(|p| p.version.as_str());
        let php = version_of("php", want)?;
        let dir = install::install_dir("php", &php)?;
        let mut command = Command::new(dir.join("php.exe"));
        if tool == "composer" {
            let want = project.and_then(|p| p.tools.get("composer"));
            let composer = version_of("composer", want.map(String::as_str))?;
            command.arg(install::install_dir("composer", &composer)?.join("composer.phar"));
        }
        let ini = webconf::write_php_ini(&home, &dir, &php, project)?.path;
        if let Some(conf) = ini.parent() {
            command.env("PHPRC", conf);
        }
        command
            .args(std::env::args_os().skip(1))
            // A script that calls `php` again gets the same one.
            .env("PATH", runtime::joined_path(&[dir])?);
        wait(command)
    }

    /// Ctrl+C is the program's to handle: it gets the key too, and this one waits for it.
    unsafe extern "system" fn leave_to_child(event: u32) -> i32 {
        // 0: Ctrl+C, 1: Ctrl+Break.
        i32::from(event <= 1)
    }

    /// The program ends when this one is ended, as it would without a program in between. An editor
    /// that stops `php` would otherwise leave it running.
    fn wait(mut command: Command) -> Result<i32> {
        // SAFETY: the handler only looks at its argument; the job calls get a handle we just made and
        // a structure of the size we pass.
        let job = unsafe {
            SetConsoleCtrlHandler(Some(leave_to_child), 1);
            let job = CreateJobObjectW(null(), null());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            // Breakaway: what the program itself starts in the background stays.
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            );
            job
        };
        let mut child = command.spawn().context("starting PHP")?;
        // SAFETY: both handles are open.
        unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) };
        Ok(child.wait()?.code().unwrap_or(1))
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The `Path` of a registry key as it is written there, with its type.
    fn read_path(root: HKEY, key: &str) -> Result<(String, u32)> {
        let (key, name) = (wide(key), wide("Path"));
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let (mut kind, mut size) = (REG_EXPAND_SZ, 0u32);
        // SAFETY: the names are zero-terminated; without a buffer only the size is returned.
        let code = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                &mut kind,
                null_mut(),
                &mut size,
            )
        };
        // 2: there is no Path yet.
        if code == 2 {
            return Ok((String::new(), REG_EXPAND_SZ));
        }
        if code != 0 {
            bail!("reading PATH from the registry failed (error {code})");
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        // SAFETY: `size` is what the buffer holds at least.
        let code = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                flags,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if code != 0 {
            bail!("reading PATH from the registry failed (error {code})");
        }
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Ok((String::from_utf16_lossy(&buf[..end]), kind))
    }

    /// Writes the user's PATH and tells Explorer, so that new terminals see it without a new login.
    fn write_user_path(value: &str, kind: u32) -> Result<()> {
        let (key, name, data) = (wide(USER_KEY), wide("Path"), wide(value));
        // SAFETY: zero-terminated strings, and the size of `data` in bytes.
        let code = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if code != 0 {
            bail!("writing your PATH failed (error {code})");
        }
        // SAFETY: the text lives through the call; a hung window is skipped after the timeout.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                key.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5000,
                null_mut(),
            );
        }
        Ok(())
    }

    /// `%NAME%` replaced by the variable; an unknown one stays as written.
    fn expand(entry: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
        let mut out = String::new();
        let mut rest = entry;
        while let Some((before, after)) = rest.split_once('%') {
            out.push_str(before);
            match after.split_once('%') {
                Some((name, tail)) => {
                    match var(name) {
                        Some(v) => out.push_str(&v),
                        None => out.push_str(&format!("%{name}%")),
                    }
                    rest = tail;
                }
                None => {
                    out.push('%');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn dirs_of(raw: &str) -> impl Iterator<Item = PathBuf> {
        raw.split(';')
            .map(|p| p.trim().trim_matches('"'))
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(expand(p, &|n| std::env::var(n).ok())))
    }

    fn is(entry: &str, dir: &Path) -> bool {
        dirs_of(entry).next().is_some_and(|e| paths::same(&e, dir))
    }

    fn contains(raw: &str, dir: &Path) -> bool {
        raw.split(';').any(|e| is(e, dir))
    }

    fn without(raw: &str, dir: &Path) -> String {
        let keep: Vec<&str> = raw
            .split(';')
            .filter(|e| !e.is_empty() && !is(e, dir))
            .collect();
        keep.join(";")
    }

    /// `first`: ahead of the other entries. Else at the end, unless the person has it somewhere already.
    fn with(raw: &str, dir: &Path, first: bool) -> String {
        if !first && contains(raw, dir) {
            return raw.to_string();
        }
        let (rest, dir) = (without(raw, dir), dir.display().to_string());
        match (rest.is_empty(), first) {
            (true, _) => dir,
            (false, true) => format!("{dir};{rest}"),
            (false, false) => format!("{rest};{dir}"),
        }
    }

    /// The file a new terminal runs for `name`: Windows searches the system's PATH, then the user's.
    fn found(name: &str, machine: &str, user: &str) -> Option<PathBuf> {
        dirs_of(machine).chain(dirs_of(user)).find_map(|d| {
            ["com", "exe", "bat", "cmd"]
                .iter()
                .map(|ext| d.join(format!("{name}.{ext}")))
                .find(|f| f.is_file())
        })
    }

    fn shim_dir() -> Result<PathBuf> {
        let exe = paths::this_exe().context("where this program is")?;
        Ok(exe
            .parent()
            .context("the folder of litenv.exe")?
            .join("shims"))
    }

    /// Renews the two programs, if they were made: after an update, or when composer came or went.
    pub fn refresh() -> Result<()> {
        let dir = shim_dir()?;
        if dir.join(paths::exe("php")).is_file() {
            write_shims(&dir)?;
        }
        Ok(())
    }

    fn remove(file: &Path) -> Result<()> {
        if file.exists() && fs::remove_file(file).is_err() {
            // Running: it can be moved aside, not removed.
            let mut old = file.as_os_str().to_owned();
            old.push(format!(".{}.old", std::process::id()));
            fs::rename(file, old).with_context(|| format!("removing {}", file.display()))?;
        }
        Ok(())
    }

    /// Copies this program to `<dir>/php.exe`, and to `composer.exe` while LitEnv has a composer.
    fn write_shims(dir: &Path) -> Result<()> {
        let exe = paths::this_exe()?;
        let bytes = fs::read(&exe).with_context(|| format!("reading {}", exe.display()))?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        for tool in TOOLS {
            let file = dir.join(paths::exe(tool));
            // Without one of its own, it would only hide a composer that works.
            if tool == "composer" && install::installed_newest(tool, None)?.is_none() {
                remove(&file)?;
                continue;
            }
            if fs::read(&file).is_ok_and(|old| old == bytes) {
                continue;
            }
            let mut new = file.clone().into_os_string();
            new.push(".new");
            let new = PathBuf::from(new);
            fs::write(&new, &bytes).with_context(|| format!("writing {}", new.display()))?;
            if file.exists() {
                // One that is running can be moved aside, not overwritten.
                selfupdate::replace(&file, &new)?;
            } else {
                fs::rename(&new, &file)?;
            }
        }
        Ok(())
    }

    /// Takes the entry off PATH and removes the two programs.
    fn disable(dir: &Path) -> Result<()> {
        let (user, kind) = read_path(HKEY_CURRENT_USER, USER_KEY)?;
        if contains(&user, dir) {
            write_user_path(&without(&user, dir), kind)?;
        }
        for tool in TOOLS {
            remove(&dir.join(paths::exe(tool)))?;
        }
        // What an update moved aside while it ran.
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().ends_with(".old") {
                let _ = fs::remove_file(entry.path());
            }
        }
        // Fails while something else is in it, which is then not ours to remove.
        let _ = fs::remove_dir(dir);
        Ok(())
    }

    /// The two programs are made and their folder is on the user's PATH.
    pub fn enabled() -> Result<bool> {
        let dir = shim_dir()?;
        Ok(contains(&read_path(HKEY_CURRENT_USER, USER_KEY)?.0, &dir)
            && dir.join(paths::exe("php")).is_file())
    }

    /// For `purge`: nothing is left to run afterwards.
    pub fn disable_if_enabled() -> Result<()> {
        if enabled()? {
            disable(&shim_dir()?)?;
        }
        Ok(())
    }

    pub fn run(action: Action, json_out: bool) -> Result<()> {
        let dir = shim_dir()?;
        match action {
            Action::Enable { refresh: true, .. } => refresh()?,
            Action::Enable { last, .. } => {
                write_shims(&dir)?;
                let (user, kind) = read_path(HKEY_CURRENT_USER, USER_KEY)?;
                let new = with(&user, &dir, !last);
                if new != user {
                    write_user_path(&new, kind)?;
                }
            }
            Action::Disable => disable(&dir)?,
            Action::Status => {}
        }
        let machine = read_path(HKEY_LOCAL_MACHINE, MACHINE_KEY)?.0;
        let user = read_path(HKEY_CURRENT_USER, USER_KEY)?.0;
        let enabled = enabled()?;
        let (php, composer) = (
            found("php", &machine, &user),
            found("composer", &machine, &user),
        );
        let ours = |p: &Option<PathBuf>| {
            p.as_deref()
                .and_then(Path::parent)
                .is_some_and(|d| paths::same(d, &dir))
        };
        let has_composer = dir.join(paths::exe("composer")).is_file();
        let wins = enabled && ours(&php) && (!has_composer || ours(&composer));
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "enabled": enabled, "wins": wins, "dir": dir,
                        "php": php, "composer": composer })
            );
            return Ok(());
        }
        if enabled {
            println!("`php` and `composer` are on your PATH and follow each project's litenv.toml");
        } else {
            println!("LitEnv's `php` and `composer` are not on your PATH (`litenv path enable`)");
        }
        if enabled && !has_composer {
            println!("  `composer` follows it too once LitEnv has one: `litenv install composer`");
        }
        for (name, file) in [("php", &php), ("composer", &composer)] {
            let Some(file) = file else { continue };
            if enabled && name == "composer" && !has_composer {
                continue;
            }
            if !enabled {
                println!("  {name}: {}", file.display());
            } else if !file.parent().is_some_and(|d| paths::same(d, &dir)) {
                let system =
                    dirs_of(&machine).any(|d| file.parent().is_some_and(|p| paths::same(p, &d)));
                println!(
                    "  but `{name}` is still {}{}",
                    file.display(),
                    if system {
                        ", from the system PATH, which Windows searches first: remove it there to use LitEnv's"
                    } else {
                        ", which comes first; `litenv path enable` puts LitEnv's ahead of it"
                    }
                );
            }
        }
        if !matches!(
            action,
            Action::Status | Action::Enable { refresh: true, .. }
        ) {
            println!(
                "open a new terminal for this to take effect (restart VS Code for its terminals)"
            );
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_entry_goes_last_or_first_and_only_once() {
            let dir = Path::new(r"C:\LitEnv\shims");
            let raw = r"C:\php;%USERPROFILE%\bin";
            let last = with(raw, dir, false);
            assert_eq!(last, format!(r"{raw};C:\LitEnv\shims"));
            assert_eq!(with(&last, dir, false), last);
            assert_eq!(with(&last, dir, true), format!(r"C:\LitEnv\shims;{raw}"));
            assert_eq!(without(&with(raw, dir, true), dir), raw);
            assert_eq!(with("", dir, true), r"C:\LitEnv\shims");
            // Written another way, it is still the same folder; a person's order stays.
            let own = r"c:\litenv\SHIMS\;C:\php";
            assert_eq!(with(own, dir, false), own);
            assert_eq!(without(own, dir), r"C:\php");
        }

        #[test]
        fn variables_expand_and_unknown_ones_stay() {
            let var = |n: &str| (n == "HOME").then(|| r"C:\u".to_string());
            assert_eq!(expand(r"%HOME%\bin", &var), r"C:\u\bin");
            assert_eq!(expand(r"%NOPE%\bin", &var), r"%NOPE%\bin");
            assert_eq!(expand("100%", &var), "100%");
        }

        #[test]
        fn the_system_path_is_searched_first() {
            let d = tempfile::tempdir().unwrap();
            let (system, own) = (d.path().join("system"), d.path().join("own"));
            for dir in [&system, &own] {
                fs::create_dir_all(dir).unwrap();
            }
            fs::write(own.join("php.exe"), "").unwrap();
            let raw = |p: &Path| p.display().to_string();
            assert_eq!(
                found("php", &raw(&system), &raw(&own)),
                Some(own.join("php.exe"))
            );
            fs::write(system.join("php.bat"), "").unwrap();
            assert_eq!(
                found("php", &raw(&system), &raw(&own)),
                Some(system.join("php.bat"))
            );
        }
    }
}
