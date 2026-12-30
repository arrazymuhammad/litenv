//! Providers for the runtimes beyond PHP. Each reads the vendor's own index, which publishes the
//! SHA-256 (sources: docs/SOURCES.md).

use crate::registry::{Layout, Resolved, get_text, matches_req, parse_ver, pick_platform};
use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde_json::Value;

fn resolved(tool: &'static str, version: String, url: String, sha256: String) -> Resolved {
    Resolved {
        tool,
        version,
        urls: vec![url],
        sha256,
        size: None,
        layout: Layout::Zip,
    }
}

/// The Linux downloads of these vendors are .tar.gz where Windows gets a zip.
fn tarred(mut r: Resolved) -> Resolved {
    if cfg!(unix) {
        r.layout = Layout::TarGz;
    }
    r
}

fn parse(json: &str, what: &str) -> Result<Value> {
    serde_json::from_str(json).with_context(|| format!("parsing {what}"))
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str> {
    v.as_str()
        .with_context(|| format!("no {what} in the index"))
}

// ---------- Go ----------

/// (version, file name, sha256) from go.dev/dl/?mode=json, which lists newest first.
pub fn pick_go(json: &str, req: Option<&str>) -> Result<(String, String, String)> {
    let v = parse(json, "the Go release list")?;
    for r in v.as_array().context("not a list")? {
        let version = r["version"].as_str().unwrap_or("").trim_start_matches("go");
        if r["stable"] != true || !req.is_none_or(|q| matches_req(version, q)) {
            continue;
        }
        let (os, arch) = (
            pick_platform("windows", "linux", "linux"),
            pick_platform("amd64", "amd64", "arm64"),
        );
        let file = r["files"].as_array().and_then(|f| {
            f.iter()
                .find(|f| f["os"] == os && f["arch"] == arch && f["kind"] == "archive")
        });
        if let Some(f) = file {
            return Ok((
                version.to_string(),
                text(&f["filename"], "filename")?.to_string(),
                text(&f["sha256"], "sha256")?.to_string(),
            ));
        }
    }
    bail!("Go {} not found", req.unwrap_or("stable"))
}

pub fn go(c: &Client, req: Option<&str>) -> Result<Resolved> {
    // Without a request the short list is enough; older versions need the full one.
    let all = if req.is_some() { "&include=all" } else { "" };
    let json = get_text(c, &format!("https://go.dev/dl/?mode=json{all}"))?;
    let (version, file, sha) = pick_go(&json, req)?;
    let url = format!("https://go.dev/dl/{file}");
    Ok(tarred(resolved("go", version, url, sha)))
}

// ---------- GitHub releases (Bun, MinGit) ----------

/// (version, url, sha256) of the first release whose asset `version_of` recognises and that matches `req`.
pub fn pick_github(
    json: &str,
    req: Option<&str>,
    version_of: impl Fn(&str, &str) -> Option<String>,
) -> Result<(String, String, String)> {
    let v = parse(json, "the GitHub release list")?;
    for r in v.as_array().context("not a list of releases")? {
        if r["prerelease"] == true || r["draft"] == true {
            continue;
        }
        let tag = r["tag_name"].as_str().unwrap_or("");
        for a in r["assets"].as_array().into_iter().flatten() {
            let Some(version) = version_of(tag, a["name"].as_str().unwrap_or("")) else {
                continue;
            };
            if !req.is_none_or(|q| matches_req(&version, q)) {
                continue;
            }
            let sha = text(&a["digest"], "digest")?
                .strip_prefix("sha256:")
                .context("digest is not sha256")?;
            let url = text(&a["browser_download_url"], "download url")?;
            return Ok((version, url.to_string(), sha.to_string()));
        }
    }
    bail!(
        "version {} is not in the recent releases",
        req.unwrap_or("(latest)")
    )
}

fn github(
    c: &Client,
    repo: &str,
    tool: &'static str,
    req: Option<&str>,
    version_of: impl Fn(&str, &str) -> Option<String>,
) -> Result<Resolved> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=30");
    let (version, url, sha) = pick_github(&get_text(c, &url)?, req, version_of)
        .with_context(|| format!("looking up {tool}"))?;
    Ok(resolved(tool, version, url, sha))
}

fn bun_version(tag: &str, asset: &str) -> Option<String> {
    let name = pick_platform(
        "bun-windows-x64.zip",
        "bun-linux-x64.zip",
        "bun-linux-aarch64.zip",
    );
    (asset == name).then(|| tag.trim_start_matches("bun-v").to_string())
}

fn mingit_version(_tag: &str, asset: &str) -> Option<String> {
    // The busybox and 32-bit variants have other names.
    let v = asset.strip_prefix("MinGit-")?.strip_suffix("-64-bit.zip")?;
    v.chars()
        .all(|c| c.is_ascii_digit() || c == '.')
        .then(|| v.to_string())
}

pub fn bun(c: &Client, req: Option<&str>) -> Result<Resolved> {
    github(c, "oven-sh/bun", "bun", req, bun_version)
}

pub fn git(c: &Client, req: Option<&str>) -> Result<Resolved> {
    github(c, "git-for-windows/git", "git", req, mingit_version)
}

// ---------- Deno ----------

/// Deno publishes the latest version number and a checksum file per release, but no list of versions.
pub fn deno(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let exact = req.filter(|r| r.split('.').count() == 3);
    let version = match exact {
        Some(v) => v.to_string(),
        None => {
            let latest = get_text(c, "https://dl.deno.land/release-latest.txt")?;
            let latest = latest.trim().trim_start_matches('v').to_string();
            if let Some(r) = req
                && !matches_req(&latest, r)
            {
                bail!("Deno {r}: give the exact version, like 2.9.1 (the latest is {latest})");
            }
            latest
        }
    };
    if !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        bail!("'{version}' is not a Deno version");
    }
    let target = pick_platform(
        "x86_64-pc-windows-msvc",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    );
    let url = format!("https://dl.deno.land/release/v{version}/deno-{target}.zip");
    let sum = get_text(c, &format!("{url}.sha256sum"))?;
    let sha = sum
        .split_whitespace()
        .next()
        .context("empty sha256sum")?
        .to_lowercase();
    Ok(resolved("deno", version, url, sha))
}

// ---------- Java (Eclipse Temurin) ----------

/// (version, url, sha256). The version is dotted all the way (`25.0.5.1.2`) so it sorts and matches.
pub fn pick_temurin(json: &str) -> Result<(String, String, String)> {
    let v = parse(json, "the Adoptium answer")?;
    let first = v.get(0).context("Adoptium lists no such JDK")?;
    let version = text(&first["version"]["openjdk_version"], "version")?;
    let version = version.trim_end_matches("-LTS").replace('+', ".");
    let package = &first["binary"]["package"];
    Ok((
        version,
        text(&package["link"], "link")?.to_string(),
        text(&package["checksum"], "checksum")?.to_string(),
    ))
}

pub fn java(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let major = match req {
        Some(r) => r.split('.').next().unwrap_or(r).to_string(),
        None => {
            let info = get_text(c, "https://api.adoptium.net/v3/info/available_releases")?;
            parse(&info, "the Adoptium release info")?["most_recent_lts"]
                .as_u64()
                .context("no most_recent_lts")?
                .to_string()
        }
    };
    if major.is_empty() || !major.chars().all(|c| c.is_ascii_digit()) {
        bail!("give a Java version like 21 or 25");
    }
    let arch = pick_platform("x64", "x64", "aarch64");
    let os = pick_platform("windows", "linux", "linux");
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?architecture={arch}&image_type=jdk&os={os}&vendor=eclipse"
    );
    let (version, url, sha) = pick_temurin(&get_text(c, &url)?)?;
    if let Some(r) = req
        && !matches_req(&version, r)
    {
        bail!("Temurin only offers the newest build of each major: that is {version}");
    }
    Ok(tarred(resolved("java", version, url, sha)))
}

// ---------- Python ----------

/// The 64-bit standard builds of the python.org install manager index: (version, url, sha256) and the
/// next page. Pre-releases only when asked for exactly.
/// Version, url and sha256 of a build.
type Build = (String, String, String);

pub fn pick_python(json: &str, req: Option<&str>) -> Result<(Option<Build>, Option<String>)> {
    let v = parse(json, "the Python index")?;
    let mut best: Option<Build> = None;
    for e in v["versions"].as_array().context("no versions")? {
        let id = e["id"].as_str().unwrap_or("");
        let version = e["sort-version"].as_str().unwrap_or("");
        let standard = e["company"] == "PythonCore"
            && id.ends_with("-64")
            && !id.trim_end_matches("-64").ends_with('t');
        let stable = version.chars().all(|c| c.is_ascii_digit() || c == '.');
        let wanted = match req {
            None => stable,
            Some(r) => version == r || (stable && matches_req(version, r)),
        };
        if !standard || !wanted {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|b| parse_ver(version) > parse_ver(&b.0))
        {
            best = Some((
                version.to_string(),
                text(&e["url"], "url")?.to_string(),
                text(&e["hash"]["sha256"], "sha256")?.to_string(),
            ));
        }
    }
    let next = v["next"].as_str().filter(|n| !n.is_empty());
    Ok((best, next.map(String::from)))
}

pub fn python(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let base = reqwest::Url::parse("https://www.python.org/ftp/python/index-windows.json")?;
    let mut page = base.clone();
    for _ in 0..6 {
        let (found, next) = pick_python(&get_text(c, page.as_str())?, req)?;
        if let Some((version, url, sha)) = found {
            return Ok(resolved("python", version, url, sha));
        }
        let Some(next) = next else { break };
        page = base.join(&next)?;
        if page.host_str() != base.host_str() || page.scheme() != "https" {
            bail!("the Python index points outside python.org: {page}");
        }
    }
    bail!("Python {} not found", req.unwrap_or("stable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn go_takes_the_windows_zip_of_a_stable_release() {
        let j = r#"[{"version":"go1.28rc1","stable":false,"files":[]},
          {"version":"go1.27.5","stable":true,"files":[
            {"filename":"go1.27.5.windows-amd64.msi","os":"windows","arch":"amd64","kind":"installer","sha256":"1"},
            {"filename":"go1.27.5.windows-amd64.zip","os":"windows","arch":"amd64","kind":"archive","sha256":"2"}]}]"#;
        let got = pick_go(j, None).unwrap();
        assert_eq!(
            got,
            (
                "1.27.5".into(),
                "go1.27.5.windows-amd64.zip".into(),
                "2".into()
            )
        );
        assert!(pick_go(j, Some("1.26")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn github_picks_the_plain_windows_assets() {
        let j = r#"[{"tag_name":"v2.57.0-rc0.windows.1","prerelease":true,"assets":[{"name":"MinGit-2.57.0-64-bit.zip","digest":"sha256:00","browser_download_url":"u0"}]},
          {"tag_name":"v2.56.1.windows.2","prerelease":false,"assets":[
            {"name":"MinGit-2.56.1.2-busybox-64-bit.zip","digest":"sha256:11","browser_download_url":"u1"},
            {"name":"MinGit-2.56.1.2-64-bit.zip","digest":"sha256:22","browser_download_url":"u2"}]}]"#;
        let got = pick_github(j, Some("2.56"), mingit_version).unwrap();
        assert_eq!(got, ("2.56.1.2".into(), "u2".into(), "22".into()));
        assert_eq!(
            bun_version("bun-v1.5.0", "bun-windows-x64.zip").as_deref(),
            Some("1.5.0")
        );
        assert_eq!(bun_version("bun-v1.5.0", "bun-linux-x64.zip"), None);
    }

    #[test]
    fn temurin_versions_are_dotted() {
        let j = r#"[{"version":{"openjdk_version":"25.0.5.1+2-LTS"},"binary":{"package":{"link":"u","checksum":"c"}}}]"#;
        assert_eq!(pick_temurin(j).unwrap().0, "25.0.5.1.2");
        assert!(pick_temurin("[]").is_err());
    }

    #[test]
    fn python_skips_prereleases_and_free_threaded_builds() {
        let e = |id: &str, v: &str| {
            format!(
                r#"{{"id":"{id}","sort-version":"{v}","company":"PythonCore","url":"u-{v}","hash":{{"sha256":"s"}}}}"#
            )
        };
        let j = format!(
            r#"{{"next":"more.json","versions":[{},{},{},{}]}}"#,
            e("pythoncore-3.16-64", "3.16.0a3"),
            e("pythoncore-3.15t-64", "3.15.9"),
            e("pythoncore-3.14-64", "3.14.11"),
            e("pythoncore-3.15-64", "3.15.3")
        );
        let (best, next) = pick_python(&j, None).unwrap();
        assert_eq!(best.unwrap().0, "3.15.3");
        assert_eq!(next.as_deref(), Some("more.json"));
        assert_eq!(
            pick_python(&j, Some("3.14")).unwrap().0.unwrap().0,
            "3.14.11"
        );
        assert_eq!(
            pick_python(&j, Some("3.16.0a3")).unwrap().0.unwrap().0,
            "3.16.0a3"
        );
    }
}
