//! `php` and `composer` for every terminal. `litenv path enable` puts two copies of this program, named
//! php.exe and composer.exe, into a folder on the user's PATH (Windows), or symlinks of the two names
//! into `<home>/shims` plus a marked PATH line in the shell's own rc files (Linux). Run under such a
//! name, LitEnv starts the version the project of the current folder pins, like a virtual environment
//! with nothing to activate.

// Picked up by `windows` below through its `use super::*;`.
#[cfg(windows)]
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

#[cfg(unix)]
pub use unix::{disable_if_enabled, enabled, refresh, run, shim, shim_name};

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

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::error::coded;
    use crate::{config, install, paths, runtime, webconf};
    use anyhow::{Context, Result};
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const TOOLS: [&str; 2] = ["php", "composer"];
    /// Tags a PATH line this program owns, so it alone is removed on `disable` (matches the hosts file's
    /// own `# litenv` marker).
    const MARK: &str = "# litenv";

    /// `php` or `composer`, when this program runs under that name. A symlink keeps the target's own
    /// path, so `current_exe` would only ever show the real `litenv`; the invoked name is in `argv[0]`.
    pub fn shim_name() -> Option<&'static str> {
        let arg0 = std::env::args().next()?;
        let stem = Path::new(&arg0).file_name()?.to_str()?;
        TOOLS.into_iter().find(|t| *t == stem)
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
        let mut command = Command::new(dir.join("php"));
        if tool == "composer" {
            let want = project.and_then(|p| p.tools.get("composer"));
            let composer = version_of("composer", want.map(String::as_str))?;
            command.arg(install::install_dir("composer", &composer)?.join("composer.phar"));
        }
        let ini = webconf::write_php_ini(&home, &dir, &php, project)?.path;
        if let Some(conf) = ini.parent() {
            command.env("PHPRC", conf);
        }
        // A terminal's Ctrl+C already reaches the whole foreground group, PHP included; ignored here
        // so this process survives to report PHP's real exit code instead of dying first on it.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        let status = command
            .args(std::env::args_os().skip(1))
            // A script that calls `php` again gets the same one.
            .env("PATH", runtime::joined_path(&[dir])?)
            .status()
            .context("starting PHP")?;
        Ok(status.code().unwrap_or(1))
    }

    fn shim_dir(home: &Path) -> PathBuf {
        home.join("shims")
    }

    fn relink(target: &Path, link: &Path) -> Result<()> {
        if fs::symlink_metadata(link).is_ok() {
            fs::remove_file(link).with_context(|| format!("removing {}", link.display()))?;
        }
        symlink(target, link).with_context(|| format!("linking {}", link.display()))
    }

    /// Symlinks the two programs into `dir`, so an update to this program (same path) is picked up with
    /// no refresh needed. Composer only while LitEnv has one, so it does not hide a composer that works.
    fn write_shims(dir: &Path) -> Result<()> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let exe = paths::this_exe()?;
        for tool in TOOLS {
            let link = dir.join(tool);
            if tool == "composer" && install::installed_newest(tool, None)?.is_none() {
                let _ = fs::remove_file(&link);
                continue;
            }
            relink(&exe, &link)?;
        }
        Ok(())
    }

    /// Renews the two links, if they were made: after composer came or went.
    pub fn refresh() -> Result<()> {
        let dir = shim_dir(&paths::home()?);
        if dir.join("php").is_file() {
            write_shims(&dir)?;
        }
        Ok(())
    }

    fn line_for(dir: &Path, last: bool) -> String {
        let d = dir.display();
        if last {
            format!("export PATH=\"$PATH:{d}\" {MARK}")
        } else {
            format!("export PATH=\"{d}:$PATH\" {MARK}")
        }
    }

    fn fish_line_for(dir: &Path, last: bool) -> String {
        let (d, flag) = (dir.display(), if last { "--append" } else { "--prepend" });
        format!("fish_add_path {flag} {d} {MARK}\n")
    }

    /// bash's rc always; zsh's only if the person already has one, so someone who has never used zsh
    /// does not suddenly get one.
    fn posix_rc_files(real_home: &Path) -> Vec<PathBuf> {
        let mut files = vec![real_home.join(".bashrc")];
        let zshrc = real_home.join(".zshrc");
        if zshrc.is_file() {
            files.push(zshrc);
        }
        files
    }

    /// Only if fish has been used here before (its config folder exists); its own file, not a line in
    /// one shared with the person.
    fn fish_file(real_home: &Path) -> Option<PathBuf> {
        let dir = real_home.join(".config/fish");
        dir.is_dir().then(|| dir.join("conf.d/litenv-path.fish"))
    }

    fn set_marked_line(file: &Path, line: &str) -> Result<()> {
        let existing = fs::read_to_string(file).unwrap_or_default();
        let mut kept: Vec<&str> = existing
            .lines()
            .filter(|l| !l.trim_end().ends_with(MARK))
            .collect();
        kept.push(line);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(file, format!("{}\n", kept.join("\n")))
            .with_context(|| format!("writing {}", file.display()))
    }

    fn remove_marked_line(file: &Path) -> Result<()> {
        let Ok(existing) = fs::read_to_string(file) else {
            return Ok(());
        };
        let kept: Vec<&str> = existing
            .lines()
            .filter(|l| !l.trim_end().ends_with(MARK))
            .collect();
        if kept.len() == existing.lines().count() {
            return Ok(());
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        fs::write(file, body).with_context(|| format!("writing {}", file.display()))
    }

    fn has_marked_line(file: &Path) -> bool {
        fs::read_to_string(file)
            .map(|s| s.lines().any(|l| l.trim_end().ends_with(MARK)))
            .unwrap_or(false)
    }

    /// Adds the PATH line to every rc file it belongs in; returns which ones.
    fn enable_rc(real_home: &Path, dir: &Path, last: bool) -> Result<Vec<PathBuf>> {
        let mut touched = Vec::new();
        for file in posix_rc_files(real_home) {
            set_marked_line(&file, &line_for(dir, last))?;
            touched.push(file);
        }
        if let Some(file) = fish_file(real_home) {
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&file, fish_line_for(dir, last))
                .with_context(|| format!("writing {}", file.display()))?;
            touched.push(file);
        }
        Ok(touched)
    }

    /// Removes the line from every rc file it could be in, and fish's own file entirely.
    fn disable_rc(real_home: &Path) -> Result<()> {
        for file in posix_rc_files(real_home) {
            remove_marked_line(&file)?;
        }
        if let Some(file) = fish_file(real_home) {
            let _ = fs::remove_file(file);
        }
        Ok(())
    }

    fn rc_enabled(real_home: &Path) -> bool {
        posix_rc_files(real_home).iter().any(|f| has_marked_line(f))
    }

    /// The two programs are linked and a new shell's rc points it at them.
    pub fn enabled() -> Result<bool> {
        let home = paths::home()?;
        let real_home = dirs::home_dir().context("cannot determine user home directory")?;
        Ok(shim_dir(&home).join("php").is_file() && rc_enabled(&real_home))
    }

    /// For `purge`: nothing is left to run afterwards.
    pub fn disable_if_enabled() -> Result<()> {
        if enabled()? {
            let home = paths::home()?;
            let real_home = dirs::home_dir().context("cannot determine user home directory")?;
            disable(&home, &real_home)?;
        }
        Ok(())
    }

    /// Takes the line off every rc file and removes the two links.
    fn disable(home: &Path, real_home: &Path) -> Result<()> {
        disable_rc(real_home)?;
        let dir = shim_dir(home);
        for tool in TOOLS {
            let _ = fs::remove_file(dir.join(tool));
        }
        let _ = fs::remove_dir(&dir);
        Ok(())
    }

    /// The first file named `name` that `path` makes runnable, the way a shell would find it.
    fn found_on(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
        let runs = |p: &PathBuf| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        std::env::split_paths(path).map(|d| d.join(name)).find(runs)
    }

    fn found(name: &str) -> Option<PathBuf> {
        found_on(name, &std::env::var_os("PATH").unwrap_or_default())
    }

    pub fn run(action: Action, json_out: bool) -> Result<()> {
        let home = paths::home()?;
        let real_home = dirs::home_dir().context("cannot determine user home directory")?;
        let dir = shim_dir(&home);
        let mut touched = Vec::new();
        match action {
            Action::Enable { refresh: true, .. } => refresh()?,
            Action::Enable { last, .. } => {
                write_shims(&dir)?;
                touched = enable_rc(&real_home, &dir, last)?;
            }
            Action::Disable => disable(&home, &real_home)?,
            Action::Status => {}
        }
        let enabled = enabled()?;
        let (php, composer) = (found("php"), found("composer"));
        let ours = |p: &Option<PathBuf>| {
            p.as_deref()
                .and_then(Path::parent)
                .is_some_and(|d| paths::same(d, &dir))
        };
        let has_composer = dir.join("composer").is_file();
        let wins = enabled && ours(&php) && (!has_composer || ours(&composer));
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "enabled": enabled, "wins": wins, "dir": dir,
                        "php": php, "composer": composer, "rc": touched })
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
                println!(
                    "  but `{name}` is still {}, which comes first on your PATH",
                    file.display()
                );
            }
        }
        if !matches!(
            action,
            Action::Status | Action::Enable { refresh: true, .. }
        ) {
            println!("open a new terminal for this to take effect");
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_path_line_is_replaced_not_duplicated() {
            let dir = tempfile::tempdir().unwrap();
            let rc = dir.path().join(".bashrc");
            fs::write(&rc, "export EDITOR=vim\n").unwrap();
            let shims = Path::new("/home/x/.litenv/shims");

            set_marked_line(&rc, &line_for(shims, false)).unwrap();
            let text = fs::read_to_string(&rc).unwrap();
            assert!(text.contains("export EDITOR=vim"));
            assert!(text.contains(&format!("{}:$PATH", shims.display())));
            assert_eq!(text.matches(MARK).count(), 1);

            // Enabling again, now with --last, replaces the one line, keeps the rest.
            set_marked_line(&rc, &line_for(shims, true)).unwrap();
            let text = fs::read_to_string(&rc).unwrap();
            assert!(text.contains("export EDITOR=vim"));
            assert!(text.contains(&format!("$PATH:{}", shims.display())));
            assert_eq!(text.matches(MARK).count(), 1);
            assert!(has_marked_line(&rc));

            remove_marked_line(&rc).unwrap();
            let text = fs::read_to_string(&rc).unwrap();
            assert_eq!(text, "export EDITOR=vim\n");
            assert!(!has_marked_line(&rc));

            // A file that does not exist yet: nothing to remove, not an error.
            remove_marked_line(&dir.path().join("nope")).unwrap();
        }

        #[test]
        fn zsh_and_fish_are_only_touched_if_already_in_use() {
            let home = tempfile::tempdir().unwrap();
            assert_eq!(posix_rc_files(home.path()), [home.path().join(".bashrc")]);
            assert!(fish_file(home.path()).is_none());

            fs::write(home.path().join(".zshrc"), "").unwrap();
            fs::create_dir_all(home.path().join(".config/fish")).unwrap();
            assert_eq!(
                posix_rc_files(home.path()),
                [home.path().join(".bashrc"), home.path().join(".zshrc")]
            );
            assert_eq!(
                fish_file(home.path()),
                Some(home.path().join(".config/fish/conf.d/litenv-path.fish"))
            );
        }

        #[test]
        fn found_on_skips_what_cannot_run() {
            let dir = tempfile::tempdir().unwrap();
            let (a, b) = (dir.path().join("a"), dir.path().join("b"));
            for d in [&a, &b] {
                fs::create_dir_all(d).unwrap();
            }
            fs::write(a.join("php"), "").unwrap(); // not executable
            fs::write(b.join("php"), "").unwrap();
            fs::set_permissions(b.join("php"), fs::Permissions::from_mode(0o755)).unwrap();
            let path = std::env::join_paths([&a, &b]).unwrap();
            assert_eq!(found_on("php", &path), Some(b.join("php")));
        }

        #[test]
        fn shims_are_linked_and_removed_together() {
            let home = tempfile::tempdir().unwrap();
            let exe = home.path().join("fake-litenv");
            fs::write(&exe, "").unwrap();
            let dir = home.path().join("shims");
            fs::create_dir_all(&dir).unwrap();

            relink(&exe, &dir.join("php")).unwrap();
            assert_eq!(fs::read_link(dir.join("php")).unwrap(), exe);
            // Replacing an existing link does not error.
            relink(&exe, &dir.join("php")).unwrap();
            assert_eq!(fs::read_link(dir.join("php")).unwrap(), exe);
        }
    }
}
