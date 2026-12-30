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
        let p = p.to_string_lossy().replace('/', "\\");
        p.trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    real(a) == real(b)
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
