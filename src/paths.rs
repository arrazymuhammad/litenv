use anyhow::{Context, Result};
use std::path::PathBuf;

/// A full path without `..` or a trailing separator. A relative home would mean another folder for
/// every folder a command runs in.
fn full(p: &std::ffi::OsStr) -> Result<PathBuf> {
    let p = std::path::absolute(p).context("LITENV_HOME is not a usable path")?;
    Ok(p.components().collect())
}

/// LitEnv home: %USERPROFILE%\.litenv (override with LITENV_HOME; empty counts as not set).
pub fn home() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("LITENV_HOME").filter(|p| !p.is_empty()) {
        return full(&p);
    }
    let base = dirs::home_dir().context("cannot determine user home directory")?;
    Ok(base.join(".litenv"))
}

/// Both paths name the same folder. Windows ignores case, and VS Code opens `d:\` where Explorer says `D:\`,
/// so comparing the text is not enough.
pub fn same(a: &std::path::Path, b: &std::path::Path) -> bool {
    let real = |p: &std::path::Path| {
        let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        normalized(&p.to_string_lossy(), cfg!(windows))
    };
    real(a) == real(b)
}

fn normalized(path: &str, windows: bool) -> String {
    // Elsewhere `Blog` and `blog` are two folders, and a backslash is part of a name.
    if !windows {
        return path.trim_end_matches('/').to_string();
    }
    let p = path.replace('/', "\\");
    p.trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// The path of this program, also after an update replaced it while it runs.
pub fn this_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(without_deleted)
}

/// Linux names the program of a running process `<path> (deleted)` once the file was replaced.
fn without_deleted(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(before) => PathBuf::from(before),
        None => exe,
    }
}

pub fn bin_dir() -> Result<PathBuf> {
    Ok(home()?.join("bin"))
}

/// The file name of a program: `nginx.exe` on Windows, `nginx` elsewhere.
pub fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

pub fn hosts_file() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        PathBuf::from(root).join("System32\\drivers\\etc\\hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}

#[cfg(test)]
mod any_system_tests {
    use super::*;

    #[test]
    fn only_windows_ignores_case_in_paths() {
        assert_eq!(normalized(r"D:\Blog\", true), normalized("d:/blog", true));
        assert_ne!(
            normalized("/home/k/Blog", false),
            normalized("/home/k/blog", false)
        );
        assert_eq!(
            normalized("/home/k/blog/", false),
            normalized("/home/k/blog", false)
        );
    }

    #[test]
    fn a_replaced_program_keeps_its_path() {
        let gone = PathBuf::from("/usr/local/bin/litenv (deleted)");
        assert_eq!(
            without_deleted(gone),
            PathBuf::from("/usr/local/bin/litenv")
        );
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn the_same_folder_can_be_written_in_several_ways() {
        let d = tempfile::tempdir().unwrap();
        let text = d.path().to_string_lossy().into_owned();
        assert!(same(d.path(), text.to_uppercase().as_ref()));
        assert!(same(d.path(), text.replace('\\', "/").as_ref()));
        assert!(!same(d.path(), &d.path().join("x")));
        assert!(same(r"D:\gone\app".as_ref(), "d:/Gone/app/".as_ref()));
    }

    #[test]
    fn a_home_is_a_full_plain_path() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(full(".".as_ref()).unwrap(), cwd);
        assert_eq!(full("x".as_ref()).unwrap(), cwd.join("x"));
        assert_eq!(
            full(r"C:\Users\K\x\..\".as_ref()).unwrap().as_os_str(),
            r"C:\Users\K"
        );
    }
}
