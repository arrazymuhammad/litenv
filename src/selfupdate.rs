//! `litenv self-update` (alias `upgrade`): replaces this program with the newest release from GitHub.
//! Only when asked; nothing checks for updates on its own.

use crate::registry::{self, Layout, Resolved};
use crate::{install, paths};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const RELEASES: &str = "https://api.github.com/repos/arrazymuhammad/litenv/releases";
/// Where the release files may come from.
const HOSTS: &[&str] = &["github.com"];

#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    zip: String,
    sum: String,
}

/// Reads one release of the GitHub API, or a list of them (the newest first).
fn pick(json: &str) -> Result<Release> {
    let v: Value = serde_json::from_str(json).context("parsing the release list")?;
    let release = match v.as_array() {
        Some(list) => list.first().context("there is no LitEnv release yet")?,
        None => &v,
    };
    let tag = release["tag_name"]
        .as_str()
        .context("the release has no tag")?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    // It becomes part of a file name.
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        bail!("the release tag '{tag}' is not a version");
    }
    let zip_name = package_name(version);
    let asset = |name: &str| -> Result<String> {
        release["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == name)
            .and_then(|a| a["browser_download_url"].as_str())
            .map(String::from)
            .with_context(|| format!("release {tag} has no {name}"))
    };
    Ok(Release {
        version: version.to_string(),
        zip: asset(&zip_name)?,
        sum: asset(&format!("{zip_name}.sha256"))?,
    })
}

/// What the release file for this PC is called.
fn package_name(version: &str) -> String {
    let (os, kind) = if cfg!(windows) {
        ("windows", "zip")
    } else {
        ("linux", "tar.gz")
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    format!("litenv-{version}-{os}-{arch}.{kind}")
}

fn newer(latest: &str, current: &str) -> bool {
    registry::parse_ver(latest) > registry::parse_ver(current)
}

fn latest(client: &reqwest::blocking::Client) -> Result<Release> {
    // "latest" leaves out pre-releases, and there may be nothing else yet.
    let found = client.get(format!("{RELEASES}/latest")).send()?;
    let text = if found.status() == reqwest::StatusCode::NOT_FOUND {
        registry::get_text(client, &format!("{RELEASES}?per_page=1"))
            .context("there is no published LitEnv release yet")?
    } else {
        registry::get_text(client, &format!("{RELEASES}/latest"))?
    };
    pick(&text)
}

fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Removes what earlier updates moved aside. One that is still running stays until a later time.
fn sweep(exe: &Path) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry
            .file_name()
            .to_str()
            .is_some_and(|f| f.starts_with(name) && f.ends_with(".old"));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Puts `new` where `exe` is. Windows does not let a running program be overwritten, but it can be
/// renamed, so the old one is moved aside; it is removed by a later update.
pub(crate) fn replace(exe: &Path, new: &Path) -> Result<()> {
    sweep(exe);
    let mut old = beside(exe, ".old");
    // Still running since the update before this one.
    if old.exists() && fs::remove_file(&old).is_err() {
        old = beside(exe, &format!(".{}.old", std::process::id()));
    }
    fs::rename(exe, &old).with_context(|| format!("moving {} aside", exe.display()))?;
    if let Err(e) = fs::rename(new, exe) {
        let _ = fs::rename(&old, exe);
        return Err(e).with_context(|| format!("writing {}", exe.display()));
    }
    let _ = fs::remove_file(&old);
    Ok(())
}

/// Takes `litenv`, and nothing else, out of the release archive.
#[cfg(unix)]
fn extract_exe(archive: &Path, to: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let gz = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().context("opening the release archive")? {
        let mut entry = entry?;
        let wanted = entry.header().entry_type().is_file()
            && entry.path()?.file_name().is_some_and(|n| n == "litenv");
        if wanted {
            let mut out = File::create(to)
                .with_context(|| format!("writing {} (is the folder writable?)", to.display()))?;
            io::copy(&mut entry, &mut out)?;
            out.set_permissions(fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }
    }
    bail!("the release archive has no litenv")
}

/// Takes `litenv.exe`, and nothing else, out of the release zip.
#[cfg(windows)]
fn extract_exe(archive: &Path, to: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?).context("opening the release zip")?;
    let mut entry = zip
        .by_name("litenv.exe")
        .context("the release zip has no litenv.exe")?;
    let mut out = File::create(to)
        .with_context(|| format!("writing {} (is the folder writable?)", to.display()))?;
    io::copy(&mut entry, &mut out)?;
    Ok(())
}

pub fn run(check: bool, json_out: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let exe = crate::paths::this_exe().context("where this program is")?;
    let client = registry::client()?;
    let release = latest(&client).context("could not ask GitHub for the newest release")?;
    let available = newer(&release.version, current);
    let update = available && !check;

    if update {
        registry::check_url(&release.zip, HOSTS)?;
        registry::check_url(&release.sum, HOSTS)?;
        let sums = registry::get_text(&client, &release.sum)?;
        let sha256 = sums
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("the published checksum is not a SHA-256 hash");
        }
        let archive = paths::home()?.join("cache").join(format!(
            "litenv-{}-{}",
            release.version,
            &sha256[..12]
        ));
        let resolved = Resolved {
            tool: "litenv",
            version: release.version.clone(),
            urls: vec![release.zip.clone()],
            sha256,
            size: None,
            layout: Layout::Zip,
        };
        install::fetch_verified(&client, &resolved, &archive)?;
        let new = beside(&exe, ".new");
        extract_exe(&archive, &new)?;
        // A program that does not start must not take the place of one that does.
        let starts = Command::new(&new)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        let done = if starts {
            replace(&exe, &new)
        } else {
            Err(anyhow::anyhow!(
                "the downloaded litenv.exe does not start; nothing was changed"
            ))
        };
        if done.is_err() {
            let _ = fs::remove_file(&new);
        }
        done?;
        // The new program carries its own skill; copies an agent already reads must not stay behind.
        let _ = Command::new(&exe)
            .args(["skill", "install", "--refresh"])
            .stdout(std::process::Stdio::null())
            .status();
        // `php` and `composer` on PATH are copies of the old program.
        #[cfg(windows)]
        let _ = Command::new(&exe)
            .args(["path", "enable", "--refresh"])
            .stdout(std::process::Stdio::null())
            .status();
    }

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true, "current": current, "latest": release.version,
                "update_available": available, "updated": update, "path": exe,
            })
        );
    } else if update {
        println!(
            "updated {current} -> {}\n  `litenv tray` and `litenv ui` use it after they are started again; sites keep running",
            release.version
        );
    } else if available {
        println!(
            "LitEnv {} is available (this is {current}). Run `litenv self-update`",
            release.version
        );
    } else {
        println!("LitEnv {current} is up to date");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one() -> String {
        let zip = package_name("0.2.0");
        format!(
            r#"{{"tag_name":"v0.2.0","assets":[
        {{"name":"{zip}","browser_download_url":"https://github.com/z"}},
        {{"name":"{zip}.sha256","browser_download_url":"https://github.com/s"}}]}}"#
        )
    }

    #[test]
    fn a_release_is_read_alone_or_first_of_a_list() {
        let one = one();
        let r = pick(&one).unwrap();
        assert_eq!(
            (r.version.as_str(), r.zip.as_str()),
            ("0.2.0", "https://github.com/z")
        );
        assert_eq!(pick(&format!("[{one}]")).unwrap(), r);
        assert!(pick("[]").is_err());
        assert!(pick(r#"{"tag_name":"v0.2.0","assets":[]}"#).is_err());
        assert!(pick(&one.replace("v0.2.0\"", "v../x\"")).is_err());
    }

    #[test]
    fn only_a_higher_version_is_an_update() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(!newer("0.1.0", "0.1.0") && !newer("0.1.0", "0.2.0"));
    }

    #[test]
    fn the_program_is_swapped_and_nothing_is_left_over() {
        let d = tempfile::tempdir().unwrap();
        let (exe, new) = (d.path().join("litenv.exe"), d.path().join("litenv.exe.new"));
        fs::write(&exe, "old").unwrap();
        fs::write(&new, "new").unwrap();
        fs::write(d.path().join("litenv.exe.7.old"), "older").unwrap();
        replace(&exe, &new).unwrap();
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
        assert!(replace(&exe, &new).is_err(), "nothing to put there");
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new", "put back");
    }
}
