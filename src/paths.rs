use anyhow::{Context, Result};
use std::path::PathBuf;

/// LitEnv home: %USERPROFILE%\.litenv (override with LITENV_HOME).
pub fn home() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("LITENV_HOME") {
        return Ok(PathBuf::from(p));
    }
    let base = dirs::home_dir().context("cannot determine user home directory")?;
    Ok(base.join(".litenv"))
}

pub fn bin_dir() -> Result<PathBuf> {
    Ok(home()?.join("bin"))
}

pub fn hosts_file() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        PathBuf::from(root).join("System32\\drivers\\etc\\hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}
