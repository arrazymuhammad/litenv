//! `litenv install`: download (in parallel when the server allows it), verify SHA-256, extract safely,
//! publish atomically.

use crate::registry::{self, Layout, Resolved};
use crate::{config, paths, phpmyadmin};
use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_RANGE, RANGE};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Refuse archives that claim to expand past this (zip-bomb guard).
const MAX_UNPACKED: u64 = 8 * 1024 * 1024 * 1024;

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn install_dir(tool: &str, version: &str) -> Result<PathBuf> {
    Ok(paths::bin_dir()?.join(tool).join(version))
}

pub fn list(json: bool) -> Result<()> {
    if json {
        let tools: Vec<_> = registry::TOOLS
            .iter()
            .map(|t| serde_json::json!({ "name": t.name, "about": t.about, "verified_by": "sha256" }))
            .collect();
        println!("{}", serde_json::json!({ "ok": true, "tools": tools }));
    } else {
        for t in registry::TOOLS {
            println!("{:<10} {}", t.name, t.about);
        }
        println!(
            "\nUsage: litenv install <tool> [version]   (--dry-run shows the source without downloading)"
        );
    }
    Ok(())
}

pub fn run(tool: &str, version: Option<&str>, dry_run: bool, link: bool, json: bool) -> Result<()> {
    // phpMyAdmin is started right away, which needs a database server: said before downloading.
    if tool == phpmyadmin::NAME && !dry_run {
        phpmyadmin::engine()?;
    }
    let client = registry::client()?;
    // A project's pinned PHP version is the default for `litenv install php`.
    let from_project = (tool == "php" && version.is_none())
        .then(|| config::find_file().and_then(|p| config::load(&p).ok()))
        .flatten()
        .and_then(|p| p.php.map(|x| x.version));
    let req = version.or(from_project.as_deref());
    #[cfg(unix)]
    if !crate::system_tools::downloads(tool) {
        if dry_run {
            bail!("--dry-run shows a download; on Linux {tool} comes from your distribution");
        }
        let (found, dir, already) = crate::system_tools::adopt(tool, req)?;
        if json {
            println!(
                "{}",
                serde_json::json!({ "ok": true, "tool": tool, "version": found, "path": dir,
                    "already_installed": already, "dry_run": false, "source": "system package",
                    "sha256": "", "downloaded_bytes": 0 })
            );
        } else {
            println!("using {tool} {found} from your distribution");
        }
        let _ = link;
        return Ok(());
    }
    #[allow(unreachable_code)]
    let r = registry::resolve(&client, tool, req)?;
    let dest = install_dir(r.tool, &r.version)?;
    let archive =
        paths::home()?
            .join("cache")
            .join(format!("{}-{}-{}", r.tool, r.version, &r.sha256[..12]));
    let already = dest.is_dir();

    let mut downloaded = 0u64;
    if !dry_run && !already {
        downloaded = fetch_verified(&client, &r, &archive)?;
        publish(&r, &archive, &dest)?;
        composer_changed(r.tool);
    }
    let site = (r.tool == phpmyadmin::NAME && !dry_run)
        .then(|| phpmyadmin::start(&dest, link))
        .transpose()?;

    if json {
        let mut out = serde_json::json!({
            "ok": true,
            "tool": r.tool,
            "version": r.version,
            "path": dest,
            "already_installed": already,
            "dry_run": dry_run,
            "source": r.urls[0],
            "sha256": r.sha256,
            "downloaded_bytes": downloaded,
        });
        if let Some((url, hosts)) = &site {
            out["url"] = url.as_str().into();
            out["hosts"] = hosts.as_str().into();
        }
        println!("{out}");
    } else if let Some((url, hosts)) = &site {
        println!(
            "phpMyAdmin {} is up: {url}\n  hosts: {hosts}\n  stop it with `litenv down --all`; run this command again to start it",
            r.version
        );
    } else if dry_run {
        println!(
            "would install {} {} to {}\n  from {}\n  sha256 {}",
            r.tool,
            r.version,
            dest.display(),
            r.urls[0],
            r.sha256
        );
    } else if already {
        println!(
            "{} {} is already installed at {}",
            r.tool,
            r.version,
            dest.display()
        );
    } else {
        println!(
            "installed {} {} at {} (sha256 verified)",
            r.tool,
            r.version,
            dest.display()
        );
    }
    Ok(())
}

/// Install `tool` unless a version matching `req` is already there. Prints nothing on stdout, for
/// callers that report in their own format. Returns the version and whether it was downloaded now.
pub fn ensure(tool: &str, req: Option<&str>) -> Result<(String, bool)> {
    if let Some(v) = installed_newest(tool, req)? {
        return Ok((v, false));
    }
    #[cfg(unix)]
    if !crate::system_tools::downloads(tool) {
        let (version, _, already) = crate::system_tools::adopt(tool, req)?;
        return Ok((version, !already));
    }
    #[allow(unreachable_code)]
    let client = registry::client()?;
    let r = registry::resolve(&client, tool, req)?;
    let dest = install_dir(r.tool, &r.version)?;
    let archive =
        paths::home()?
            .join("cache")
            .join(format!("{}-{}-{}", r.tool, r.version, &r.sha256[..12]));
    fetch_verified(&client, &r, &archive)?;
    publish(&r, &archive, &dest)?;
    composer_changed(r.tool);
    Ok((r.version, true))
}

/// `composer` on PATH exists only while there is a composer to run. The install stands either way.
fn composer_changed(tool: &str) {
    if tool == "composer"
        && let Err(e) = crate::globalphp::refresh()
    {
        eprintln!("warning: the `composer` command was not updated: {e:#}");
    }
}

/// Installed versions of a tool (folder names under `bin/<tool>`), ignoring half-finished `.tmp-*` installs.
fn installed_versions(root: &Path, tool: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(root.join(tool))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    v.sort_by_key(|n| std::cmp::Reverse(registry::parse_ver(n)));
    v
}

/// Newest installed version of `tool` (matching `req` if given), or None.
pub fn installed_newest(tool: &str, req: Option<&str>) -> Result<Option<String>> {
    Ok(installed_versions(&paths::bin_dir()?, tool)
        .into_iter()
        .find(|v| req.is_none_or(|r| registry::matches_req(v, r))))
}

/// Every installed version of `tool`, newest first.
pub fn installed_all(tool: &str) -> Result<Vec<String>> {
    Ok(installed_versions(&paths::bin_dir()?, tool))
}

/// Installed versions of `tool` that match a version or series.
pub fn installed_matching(tool: &str, req: &str) -> Result<Vec<String>> {
    let all = installed_versions(&paths::bin_dir()?, tool);
    Ok(all
        .into_iter()
        .filter(|v| registry::matches_req(v, req))
        .collect())
}

/// Maps a requested version ("8.3" or "8.3.38") to exactly one installed version.
fn pick_installed(installed: &[String], tool: &str, req: &str) -> Result<String> {
    let hits: Vec<&String> = installed
        .iter()
        .filter(|v| registry::matches_req(v, req))
        .collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "{tool} {req} is not installed (installed: {})",
            if installed.is_empty() {
                "none".to_string()
            } else {
                installed.join(", ")
            }
        ),
        many => bail!(
            "{tool} {req} matches several installed versions ({}); give the exact version",
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The service whose program lies in `dir`, if one is running. `root` is the `bin` folder of the home.
fn runs_from(root: &Path, dir: &Path) -> Result<Option<String>> {
    let Some(home) = root.parent() else {
        return Ok(None);
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let dir_real = real(dir);
    Ok(crate::proc::Supervisor::new(home)
        .list()?
        .into_iter()
        .find(|(s, up)| {
            *up && (Path::new(&s.exe).starts_with(dir)
                || real(Path::new(&s.exe)).starts_with(&dir_real))
        })
        .map(|(s, _)| s.name))
}

/// Removes `root/<tool>/<version>`. The version string is never used as a path until it has been matched
/// against the folder names that actually exist, so `..` or path separators cannot escape `root`.
pub fn uninstall_in(
    root: &Path,
    tool: &str,
    req: &str,
    dry_run: bool,
) -> Result<(String, PathBuf)> {
    let tool = registry::find_tool(tool)?.name;
    let installed = installed_versions(root, tool);
    let version = pick_installed(&installed, tool, req)?;
    let dir = root.join(tool).join(&version);
    if !dry_run {
        let in_use = format!(
            "could not remove {}. If a {tool} process is running, stop it first (`litenv down --all`); nothing was removed",
            dir.display()
        );
        if let Some(name) = runs_from(root, &dir)? {
            bail!("{name} is running. {in_use}");
        }
        // All or nothing: a folder that can be moved aside has no file held open.
        let aside = root
            .join(tool)
            .join(format!(".tmp-remove-{version}-{}", std::process::id()));
        fs::rename(&dir, &aside).context(in_use)?;
        fs::remove_dir_all(&aside)
            .with_context(|| format!("removed, but {} is left over", aside.display()))?;
        // drop the now-empty tool folder so `status` stays tidy
        let _ = fs::remove_dir(root.join(tool));
    }
    Ok((version, dir))
}

pub fn uninstall(tool: &str, version: &str, dry_run: bool, json: bool) -> Result<()> {
    if tool == phpmyadmin::NAME && !dry_run {
        let (_, dir) = uninstall_in(&paths::bin_dir()?, tool, version, true)?;
        phpmyadmin::check_not_running(&dir)?;
    }
    let (version, dir) = uninstall_in(&paths::bin_dir()?, tool, version, dry_run)?;
    if !dry_run {
        composer_changed(tool);
    }
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "tool": tool,
                "version": version,
                "path": dir,
                "dry_run": dry_run,
                "removed": !dry_run,
            })
        );
    } else if dry_run {
        println!("would remove {tool} {version} ({})", dir.display());
    } else {
        println!(
            "removed {tool} {version} ({}). The download cache is kept, so reinstalling is instant",
            dir.display()
        );
    }
    Ok(())
}

/// Downloads at least this large are split into parallel range requests when the server supports them.
/// Many mirrors throttle each connection, so several connections finish much sooner.
const PARALLEL_MIN: u64 = 1024 * 1024;
const SEGMENTS: u64 = 8;
const RETRIES: u32 = 4;

enum Probe {
    NotFound,
    /// Server honours Range requests. `url` is the final URL after redirects, so every segment hits the same mirror.
    Ranged {
        url: String,
        total: u64,
    },
    Plain,
}

/// Where a download is collected. One per process: two installs of the same tool would otherwise write
/// into one file, possibly after the other one has checked its hash.
fn part_file(archive: &Path) -> PathBuf {
    let mut name = archive.as_os_str().to_owned();
    name.push(format!(".{}.part", std::process::id()));
    name.into()
}

/// Ensure `archive` exists with the expected hash. Returns bytes downloaded (0 on cache hit).
pub(crate) fn fetch_verified(client: &Client, r: &Resolved, archive: &Path) -> Result<u64> {
    if archive.is_file() && sha256_file(archive).is_ok_and(|h| h == r.sha256) {
        eprintln!("using cached {}", archive.display());
        return Ok(0);
    }
    fs::create_dir_all(archive.parent().context("cache path")?)?;
    let part = part_file(archive);
    let label = format!("{} {}", r.tool, r.version);
    let got = match download(client, &r.urls, &part, r.size, &label) {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    };
    let actual = sha256_file(&part)?;
    if actual != r.sha256 {
        let _ = fs::remove_file(&part);
        bail!(
            "checksum mismatch for {}\n  expected {}\n  got      {actual}\nthe download was discarded and nothing was installed",
            r.urls[0],
            r.sha256
        );
    }
    fs::rename(&part, archive)?;
    Ok(got)
}

fn download(
    client: &Client,
    urls: &[String],
    part: &Path,
    size_hint: Option<u64>,
    label: &str,
) -> Result<u64> {
    let mut last = None;
    for url in urls {
        match probe(client, url)? {
            Probe::NotFound => last = Some(format!("{url}: 404")),
            Probe::Ranged { url: fin, total } if total >= PARALLEL_MIN => {
                eprintln!(
                    "downloading {label} ({:.1} MB, {SEGMENTS} connections)",
                    total as f64 / 1e6
                );
                match download_parallel(client, &fin, total, part) {
                    Ok(()) => return Ok(total),
                    Err(e) => eprintln!("parallel download failed ({e:#}); using one connection"),
                }
                return download_single(client, url, part, Some(total), label, false);
            }
            Probe::Ranged { total, .. } => {
                return download_single(client, url, part, Some(total), label, true);
            }
            Probe::Plain => return download_single(client, url, part, size_hint, label, true),
        }
    }
    bail!(
        "download failed: {}",
        last.unwrap_or_else(|| "no URL".into())
    )
}

/// Asks for one byte to learn whether Range works, the total size and the post-redirect URL.
fn probe(client: &Client, url: &str) -> Result<Probe> {
    let resp = client
        .get(url)
        .header(RANGE, "bytes=0-0")
        .send()
        .with_context(|| format!("GET {url}"))?;
    match resp.status() {
        StatusCode::NOT_FOUND => Ok(Probe::NotFound),
        StatusCode::PARTIAL_CONTENT => {
            let total = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|n| n.parse::<u64>().ok());
            Ok(match total {
                Some(total) if total > 0 => Probe::Ranged {
                    url: resp.url().to_string(),
                    total,
                },
                _ => Probe::Plain,
            })
        }
        s if s.is_success() => Ok(Probe::Plain),
        _ => {
            resp.error_for_status()
                .with_context(|| format!("GET {url}"))?;
            Ok(Probe::Plain)
        }
    }
}

fn progress_line(label: &str, got: u64, total: Option<u64>) {
    if let Some(t) = total {
        eprint!("\r  {label}: {:>3}%", got * 100 / t.max(1));
    }
}

fn download_single(
    client: &Client,
    url: &str,
    part: &Path,
    size_hint: Option<u64>,
    label: &str,
    announce: bool,
) -> Result<u64> {
    let mut resp = client
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?
        .error_for_status()
        .with_context(|| format!("GET {url}"))?;
    let total = resp.content_length().or(size_hint);
    if announce {
        eprintln!(
            "downloading {label} ({})",
            total.map_or("size unknown".into(), |t| format!(
                "{:.1} MB",
                t as f64 / 1e6
            ))
        );
    }
    let tty = io::stderr().is_terminal();
    let mut out = File::create(part)?;
    let mut buf = vec![0u8; 256 * 1024];
    let (mut got, mut shown) = (0u64, 0u64);
    loop {
        let n = resp.read(&mut buf).context("download interrupted")?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        got += n as u64;
        if tty && got - shown > 2_000_000 {
            shown = got;
            progress_line(label, got, total);
        }
    }
    out.flush()?;
    if tty {
        eprintln!();
    }
    if let Some(t) = total
        && got != t
    {
        bail!(
            "download truncated: got {got} of {t} bytes (connection closed early); run the command again"
        );
    }
    Ok(got)
}

fn download_parallel(client: &Client, url: &str, total: u64, part: &Path) -> Result<()> {
    File::create(part)?.set_len(total)?;
    let seg = total.div_ceil(SEGMENTS);
    let progress = AtomicU64::new(0);
    let abort = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let tty = io::stderr().is_terminal();
    let (progress, abort, done) = (&progress, &abort, &done);

    std::thread::scope(|s| {
        let handles: Vec<_> = (0..SEGMENTS)
            .filter(|i| i * seg < total)
            .map(|i| {
                let (start, end) = (i * seg, ((i + 1) * seg).min(total) - 1);
                s.spawn(move || {
                    let r = fetch_range(client, url, part, start, end, progress, abort);
                    if r.is_err() {
                        abort.store(true, Ordering::Relaxed);
                    }
                    r
                })
            })
            .collect();
        let printer = s.spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if tty {
                    progress_line("", progress.load(Ordering::Relaxed), Some(total));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        let mut result = Ok(());
        for h in handles {
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    if result.is_ok() {
                        result = Err(e);
                    }
                }
                Err(_) => result = Err(anyhow::anyhow!("a download thread panicked")),
            }
        }
        done.store(true, Ordering::Relaxed);
        let _ = printer.join();
        if tty {
            eprintln!();
        }
        result
    })
}

/// One segment, with its own file handle, retries and resume from the last byte written.
fn fetch_range(
    client: &Client,
    url: &str,
    part: &Path,
    start: u64,
    end: u64,
    progress: &AtomicU64,
    abort: &AtomicBool,
) -> Result<()> {
    let file = fs::OpenOptions::new().write(true).open(part)?;
    let mut pos = start;
    let mut attempt = 0;
    loop {
        match range_once(client, url, &file, &mut pos, end, progress, abort) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempt += 1;
                if attempt >= RETRIES || abort.load(Ordering::Relaxed) {
                    return Err(e.context(format!("segment {start}-{end} failed")));
                }
                std::thread::sleep(Duration::from_millis(400 * u64::from(attempt)));
            }
        }
    }
}

fn range_once(
    client: &Client,
    url: &str,
    file: &File,
    pos: &mut u64,
    end: u64,
    progress: &AtomicU64,
    abort: &AtomicBool,
) -> Result<()> {
    let mut resp = client
        .get(url)
        .header(RANGE, format!("bytes={}-{end}", *pos))
        .send()?
        .error_for_status()?;
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        bail!("server stopped honouring Range requests");
    }
    let mut buf = vec![0u8; 128 * 1024];
    while *pos <= end {
        if abort.load(Ordering::Relaxed) {
            bail!("aborted");
        }
        let n = resp.read(&mut buf)?;
        if n == 0 {
            bail!("connection closed early at byte {}", *pos);
        }
        let n = n.min((end - *pos + 1) as usize);
        write_all_at(file, &buf[..n], *pos)?;
        *pos += n as u64;
        progress.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], off: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, off)
}

/// Extract into a temp folder next to the destination, then rename: an install is all or nothing.
fn publish(r: &Resolved, archive: &Path, dest: &Path) -> Result<()> {
    let parent = dest.parent().context("dest has no parent")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".tmp-{}-{}", r.version, std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let res = match &r.layout {
        Layout::Zip => extract_zip(archive, &tmp),
        #[cfg(unix)]
        Layout::TarGz => extract_tar_gz(archive, &tmp),
        #[cfg(not(unix))]
        Layout::TarGz => bail!("this kind of archive is only used on Linux"),
        Layout::File(name) => fs::copy(archive, tmp.join(name))
            .map_err(anyhow::Error::from)
            .and_then(|_| make_executable(&tmp.join(name))),
    };
    if let Err(e) = res {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_dir_all(&tmp);
        if dest.is_dir() {
            return Ok(()); // another process finished first
        }
        return Err(e).context("moving the extracted files into place");
    }
    Ok(())
}

/// Windows runs a program for its name; elsewhere it also has to be marked as one.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<()> {
    Ok(())
}

/// Unpacks a .tar.gz, stripping the top folder if everything is in one. Links are made last, so nothing is ever written through
/// one, and a link may not point outside `dest`.
#[cfg(unix)]
pub fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let open = || -> Result<_> {
        Ok(tar::Archive::new(flate2::read::GzDecoder::new(File::open(
            archive,
        )?)))
    };
    // Some archives have a top folder, some (Mailpit) do not.
    let mut names = Vec::new();
    for entry in open()?.entries().context("not a valid .tar.gz archive")? {
        names.push(plain(&entry?.path()?));
    }
    names.retain(|n| !n.as_os_str().is_empty());
    let skip = usize::from(common_root(&names));
    let gz = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut tar = tar::Archive::new(gz);
    let (mut links, mut total) = (Vec::new(), 0u64);
    for entry in tar.entries().context("not a valid .tar.gz archive")? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let rel: PathBuf = plain(&path).components().skip(skip).collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            bail!("unsafe path in archive: {}", path.display());
        }
        total += entry.size();
        if total > MAX_UNPACKED {
            bail!("archive unpacks to more than {MAX_UNPACKED} bytes; refusing");
        }
        let kind = entry.header().entry_type();
        let target = dest.join(&rel);
        if kind.is_symlink() {
            let to = entry.link_name()?.context("a link without a target")?;
            if !stays_inside(&rel, &to) {
                bail!("unsafe link in archive: {}", path.display());
            }
            links.push((to.into_owned(), target));
        } else if kind.is_dir() {
            fs::create_dir_all(&target)?;
        } else if kind.is_file() {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            entry.unpack(&target)?;
        } else {
            bail!("unexpected entry in archive: {}", path.display());
        }
    }
    for (to, link) in links {
        if let Some(p) = link.parent() {
            fs::create_dir_all(p)?;
        }
        std::os::unix::fs::symlink(to, &link)
            .with_context(|| format!("linking {}", link.display()))?;
    }
    Ok(())
}

/// The path without its `./` parts.
#[cfg(unix)]
fn plain(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// Whether a link at `rel` pointing to `to` stays in the folder `rel` is relative to.
#[cfg(unix)]
fn stays_inside(rel: &Path, to: &Path) -> bool {
    let mut depth = rel.components().count() - 1;
    to.components().all(|c| match c {
        Component::Normal(_) => {
            depth += 1;
            true
        }
        Component::ParentDir => depth.checked_sub(1).map(|d| depth = d).is_some(),
        Component::CurDir => true,
        _ => false,
    })
}

pub fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    let mut z = zip::ZipArchive::new(File::open(archive)?).context("not a valid zip archive")?;
    let mut names = Vec::with_capacity(z.len());
    let mut total = 0u64;
    for i in 0..z.len() {
        let f = z.by_index(i)?;
        total += f.size();
        let p = f.enclosed_name().with_context(|| {
            format!(
                "unsafe path in archive: {}",
                String::from_utf8_lossy(f.name_raw())
            )
        })?;
        names.push(p);
    }
    if total > MAX_UNPACKED {
        bail!("archive claims {total} bytes unpacked; refusing");
    }
    let strip = common_root(&names);
    for (i, rel) in names.iter().enumerate() {
        let rel: PathBuf = if strip {
            rel.components().skip(1).collect()
        } else {
            rel.clone()
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            bail!("unsafe path in archive: {}", rel.display());
        }
        let target = dest.join(&rel);
        let mut f = z.by_index(i)?;
        if f.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            io::copy(&mut f, &mut File::create(&target)?)?;
            if f.unix_mode().is_some_and(|m| m & 0o111 != 0) {
                make_executable(&target)?;
            }
        }
    }
    Ok(())
}

/// True when every entry sits under one shared top-level folder (e.g. node-v22-win-x64/...).
fn common_root(names: &[PathBuf]) -> bool {
    let mut root: Option<&std::ffi::OsStr> = None;
    let mut has_file_inside = false;
    for n in names {
        let mut c = n.components();
        let Some(Component::Normal(first)) = c.next() else {
            return false;
        };
        if root.is_some_and(|r| r != first) {
            return false;
        }
        root = Some(first);
        if c.next().is_some() {
            has_file_inside = true;
        }
    }
    root.is_some() && has_file_inside
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_zip(path: &Path, entries: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            w.start_file(*name, o).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn strips_single_root_folder() {
        let d = tempfile::tempdir().unwrap();
        let z = d.path().join("a.zip");
        make_zip(&z, &[("tool-1/bin/x.exe", "x"), ("tool-1/readme.txt", "r")]);
        let out = d.path().join("out");
        extract_zip(&z, &out).unwrap();
        assert!(out.join("bin/x.exe").is_file());
        assert!(out.join("readme.txt").is_file());
    }

    #[test]
    fn keeps_flat_archives_flat() {
        let d = tempfile::tempdir().unwrap();
        let z = d.path().join("a.zip");
        make_zip(&z, &[("php.exe", "x"), ("ext/a.dll", "y")]);
        let out = d.path().join("out");
        extract_zip(&z, &out).unwrap();
        assert!(out.join("php.exe").is_file());
        assert!(out.join("ext/a.dll").is_file());
    }

    #[test]
    fn rejects_path_traversal() {
        let d = tempfile::tempdir().unwrap();
        let z = d.path().join("evil.zip");
        make_zip(&z, &[("../escape.txt", "boom")]);
        let out = d.path().join("out");
        fs::create_dir_all(&out).unwrap();
        assert!(extract_zip(&z, &out).is_err());
        assert!(!d.path().join("escape.txt").exists());
    }

    // ---- download tests against a tiny local HTTP server ----

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Ranges,
        NoRanges,
        /// Announces the full length but sends only half, then closes.
        Truncates,
    }

    fn body(len: usize) -> Vec<u8> {
        let mut x = 12345u32;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect()
    }

    fn serve(data: Vec<u8>, mode: Mode) -> String {
        use std::net::TcpListener;
        use std::sync::Arc;
        let data = Arc::new(data);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let data = data.clone();
                std::thread::spawn(move || {
                    let mut s = s;
                    let mut req = Vec::new();
                    let mut b = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = s.read(&mut b).unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        req.extend_from_slice(&b[..n]);
                    }
                    let text = String::from_utf8_lossy(&req).to_lowercase();
                    let range = text
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|v| {
                            let (a, b) = v.trim().split_once('-')?;
                            Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))
                        });
                    let total = data.len();
                    let (head, payload): (String, &[u8]) = match (mode, range) {
                        (Mode::Ranges, Some((a, b))) => {
                            let b = b.min(total - 1);
                            (
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {a}-{b}/{total}\r\nConnection: close\r\n\r\n",
                                    b - a + 1
                                ),
                                &data[a..=b],
                            )
                        }
                        (Mode::Truncates, _) => (
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                            ),
                            &data[..total / 2],
                        ),
                        _ => (
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                            ),
                            &data[..],
                        ),
                    };
                    let _ = s.write_all(head.as_bytes());
                    let _ = s.write_all(payload);
                });
            }
        });
        format!("http://127.0.0.1:{port}/f.zip")
    }

    fn resolved(url: String, sha256: String) -> Resolved {
        Resolved {
            tool: "test",
            version: "1".into(),
            urls: vec![url],
            sha256,
            size: None,
            layout: Layout::Zip,
        }
    }

    fn sha_of(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    #[test]
    fn parallel_download_reassembles_the_file() {
        let data = body(9 * 1024 * 1024 + 123);
        let url = serve(data.clone(), Mode::Ranges);
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("a.bin");
        let c = registry::client().unwrap();
        let n = fetch_verified(&c, &resolved(url, sha_of(&data)), &archive).unwrap();
        assert_eq!(n, data.len() as u64);
        assert_eq!(fs::read(&archive).unwrap(), data);
        assert!(!part_file(&archive).exists());
    }

    #[test]
    fn versions_do_not_share_a_download_file() {
        let part = |name: &str| part_file(Path::new(name));
        assert_ne!(part("php-8.3.38-aa"), part("php-8.3.40-bb"));
        let own = part("php-8.3.38-aa");
        assert!(
            own.to_string_lossy()
                .contains(&std::process::id().to_string())
        );
    }

    #[test]
    fn falls_back_to_a_single_connection_without_range_support() {
        let data = body(9 * 1024 * 1024);
        let url = serve(data.clone(), Mode::NoRanges);
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("a.bin");
        let c = registry::client().unwrap();
        fetch_verified(&c, &resolved(url, sha_of(&data)), &archive).unwrap();
        assert_eq!(fs::read(&archive).unwrap(), data);
    }

    #[test]
    fn checksum_mismatch_discards_the_download() {
        let data = body(9 * 1024 * 1024);
        let url = serve(data, Mode::Ranges);
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("a.bin");
        let c = registry::client().unwrap();
        let err = fetch_verified(&c, &resolved(url, "0".repeat(64)), &archive).unwrap_err();
        assert!(format!("{err:#}").contains("checksum mismatch"), "{err:#}");
        assert!(!archive.exists());
        assert!(!part_file(&archive).exists());
    }

    #[test]
    fn truncated_download_is_detected() {
        let data = body(1024 * 1024);
        let url = serve(data.clone(), Mode::Truncates);
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("a.bin");
        let c = registry::client().unwrap();
        let err = fetch_verified(&c, &resolved(url, sha_of(&data)), &archive).unwrap_err();
        assert!(!archive.exists(), "{err:#}");
        assert!(!part_file(&archive).exists());
    }

    fn fake_install(root: &Path, tool: &str, ver: &str) {
        fs::create_dir_all(root.join(tool).join(ver).join("bin")).unwrap();
        fs::write(root.join(tool).join(ver).join("bin/x.exe"), "x").unwrap();
    }

    #[test]
    fn uninstall_removes_one_version_and_keeps_others() {
        let d = tempfile::tempdir().unwrap();
        fake_install(d.path(), "php", "8.3.38");
        fake_install(d.path(), "php", "8.4.29");
        let (v, _) = uninstall_in(d.path(), "php", "8.3", false).unwrap();
        assert_eq!(v, "8.3.38");
        assert!(!d.path().join("php/8.3.38").exists());
        assert!(d.path().join("php/8.4.29").is_dir());
        // last one gone: the empty tool folder is tidied away
        uninstall_in(d.path(), "php", "8.4.29", false).unwrap();
        assert!(!d.path().join("php").exists());
    }

    #[test]
    fn uninstall_dry_run_touches_nothing() {
        let d = tempfile::tempdir().unwrap();
        fake_install(d.path(), "node", "22.24.0");
        uninstall_in(d.path(), "node", "22", true).unwrap();
        assert!(d.path().join("node/22.24.0").is_dir());
    }

    #[test]
    fn uninstall_rejects_ambiguous_missing_and_unsafe_input() {
        let d = tempfile::tempdir().unwrap();
        fake_install(d.path(), "php", "8.3.38");
        fake_install(d.path(), "php", "8.3.40");
        let e = uninstall_in(d.path(), "php", "8.3", false).unwrap_err();
        assert!(format!("{e:#}").contains("several"), "{e:#}");
        assert!(uninstall_in(d.path(), "php", "7.4", false).is_err());
        assert!(uninstall_in(d.path(), "nope", "1", false).is_err());
        // traversal attempts never match a real folder name, and nothing is deleted
        fs::write(d.path().join("keep.txt"), "k").unwrap();
        for bad in ["..", "../..", "8.3.38/../8.3.40", "..\\php"] {
            assert!(uninstall_in(d.path(), "php", bad, false).is_err(), "{bad}");
        }
        assert!(d.path().join("keep.txt").is_file());
        assert!(d.path().join("php/8.3.38").is_dir());
        assert!(d.path().join("php/8.3.40").is_dir());
    }

    #[test]
    fn hashes_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        fs::write(&p, "abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_running_tool_is_not_uninstalled_halfway() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("bin");
        let dir = root.join("nginx").join("1.0.0");
        fs::create_dir_all(dir.join("conf")).unwrap();
        fs::write(dir.join("conf/mime.types"), "x").unwrap();
        let exe = dir.join("nginx.exe");
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE");
        fs::copy(ping, &exe).unwrap();
        let sup = crate::proc::Supervisor::new(home.path());
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        sup.start("nginx", &exe, &args, &std::env::temp_dir(), None)
            .unwrap();
        let out = uninstall_in(&root, "nginx", "1.0.0", false);
        let whole = dir.join("conf/mime.types").is_file();
        sup.stop("nginx", None, std::time::Duration::from_secs(1))
            .unwrap();
        assert!(out.is_err() && whole, "whole: {whole}");
    }
}

#[cfg(all(test, unix))]
mod tar_tests {
    use super::*;

    #[test]
    fn links_may_not_leave_the_folder() {
        let at = Path::new("bin/npm");
        assert!(stays_inside(at, Path::new("../lib/npm-cli.js")));
        assert!(!stays_inside(at, Path::new("../../etc/passwd")));
        assert!(!stays_inside(at, Path::new("/etc/passwd")));
    }
}
