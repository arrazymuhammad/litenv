//! Tool registry: resolves (tool, requested version) to a download URL and a SHA-256 taken from the
//! vendor's own index. Nothing here is hardcoded per version; indexes are read at install time.
//! Every provider must yield a SHA-256, otherwise the tool is not offered (see docs/SOURCES.md).

use crate::runtimes;
use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde_json::Value;
use std::time::Duration;

pub struct Tool {
    pub name: &'static str,
    pub about: &'static str,
    /// Hosts the first URL may point at. Redirects are allowed because the hash is verified.
    pub hosts: &'static [&'static str],
}

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "php",
        about: "PHP, non-thread-safe x64 build (for nginx + php-cgi)",
        hosts: &["downloads.php.net"],
    },
    Tool {
        name: "apache",
        about: "Apache httpd from Apache Lounge, for .htaccess (reviewed, pinned SHA-256: see docs/PINNING.md)",
        hosts: &["www.apachelounge.com"],
    },
    Tool {
        name: "nginx",
        about: "nginx stable (reviewed, pinned SHA-256: see docs/PINNING.md)",
        hosts: &["nginx.org"],
    },
    Tool {
        name: "node",
        about: "Node.js (default: newest LTS)",
        hosts: &["nodejs.org"],
    },
    Tool {
        name: "composer",
        about: "Composer (composer.phar)",
        hosts: &["getcomposer.org"],
    },
    Tool {
        name: "mariadb",
        about: "MariaDB Server (default: newest LTS)",
        hosts: &["downloads.mariadb.org"],
    },
    Tool {
        name: "mysql",
        about: "MySQL 8.4 LTS (reviewed, pinned SHA-256: see docs/PINNING.md)",
        hosts: &["cdn.mysql.com"],
    },
    Tool {
        name: "postgres",
        about: "PostgreSQL (EDB binaries zip, default: newest major)",
        hosts: &["get.enterprisedb.com"],
    },
    Tool {
        name: "phpmyadmin",
        about: "phpMyAdmin, served on https://phpmyadmin.test (needs PHP, nginx and MariaDB or MySQL)",
        hosts: &["files.phpmyadmin.net"],
    },
    Tool {
        name: "mailpit",
        about: "Mailpit local mail catcher",
        hosts: &["github.com"],
    },
    Tool {
        name: "redis",
        about: "Redis for Windows (community build from redis-windows/redis-windows)",
        hosts: &["github.com"],
    },
    Tool {
        name: "meilisearch",
        about: "Meilisearch search engine (community edition)",
        hosts: &["github.com"],
    },
    Tool {
        name: "cloudflared",
        about: "Cloudflare's tunnel client, used by `litenv share`",
        hosts: &["github.com"],
    },
    Tool {
        name: "python",
        about: "Python (python.org build, default: newest stable)",
        hosts: &["www.python.org"],
    },
    Tool {
        name: "go",
        about: "Go (default: newest stable)",
        hosts: &["go.dev"],
    },
    Tool {
        name: "bun",
        about: "Bun",
        hosts: &["github.com"],
    },
    Tool {
        name: "deno",
        about: "Deno",
        hosts: &["dl.deno.land"],
    },
    Tool {
        name: "java",
        about: "Java JDK, Eclipse Temurin (default: newest LTS)",
        hosts: &["github.com"],
    },
    Tool {
        name: "git",
        about: "Git (MinGit, the portable build)",
        hosts: &["github.com"],
    },
];

#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    /// A zip archive; a single top-level folder is stripped.
    Zip,
    /// A .tar.gz with a single top-level folder, which is stripped. What Linux programs come in.
    TarGz,
    /// One file, stored under this name.
    File(&'static str),
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub tool: &'static str,
    pub version: String,
    /// Tried in order (the first may 404 for older releases).
    pub urls: Vec<String>,
    pub sha256: String,
    pub size: Option<u64>,
    pub layout: Layout,
}

pub fn find_tool(name: &str) -> Result<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name).with_context(|| {
        let names: Vec<_> = TOOLS.iter().map(|t| t.name).collect();
        format!(
            "unknown tool '{name}'. Available: {}. Run `litenv install --list`",
            names.join(", ")
        )
    })
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("litenv/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(1800))
        .build()
        .context("building HTTP client")
}

/// Only https, and only a host the tool is allowed to use.
pub fn check_url(url: &str, hosts: &[&str]) -> Result<()> {
    let u = reqwest::Url::parse(url).with_context(|| format!("bad URL {url}"))?;
    if u.scheme() != "https" {
        bail!("refusing non-https URL {url}");
    }
    let host = u.host_str().unwrap_or("");
    if !hosts.contains(&host) {
        bail!("refusing URL {url}: host '{host}' is not an allowed source for this tool");
    }
    Ok(())
}

pub(crate) fn get_text(c: &Client, url: &str) -> Result<String> {
    let resp = c
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?
        .error_for_status()
        .with_context(|| format!("GET {url}"))?;
    // This text supplies the checksums, so nobody on the way may have been able to change it.
    if resp.url().scheme() != "https" {
        bail!("{url} redirects to {}, which is not https", resp.url());
    }
    resp.text().with_context(|| format!("reading {url}"))
}

pub fn resolve(c: &Client, tool: &str, req: Option<&str>) -> Result<Resolved> {
    let t = find_tool(tool)?;
    let r = match t.name {
        "php" => resolve_php(c, req)?,
        "apache" => resolve_apache(req)?,
        "nginx" => resolve_nginx(req)?,
        "node" => resolve_node(c, req)?,
        "composer" => resolve_composer(c, req)?,
        "mariadb" => resolve_mariadb(c, req)?,
        "mysql" => resolve_mysql(req)?,
        "phpmyadmin" => resolve_phpmyadmin(c, req)?,
        "mailpit" => resolve_mailpit(c, req)?,
        "redis" => resolve_redis(c, req)?,
        "meilisearch" => resolve_meilisearch(c, req)?,
        "cloudflared" => resolve_cloudflared(c, req)?,
        "postgres" => resolve_postgres(c, req)?,
        "python" => runtimes::python(c, req)?,
        "go" => runtimes::go(c, req)?,
        "bun" => runtimes::bun(c, req)?,
        "deno" => runtimes::deno(c, req)?,
        "java" => runtimes::java(c, req)?,
        "git" => runtimes::git(c, req)?,
        other => bail!("no provider for '{other}'"),
    };
    if r.sha256.len() != 64 || !r.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("{}: vendor index gave no valid SHA-256; refusing", t.name);
    }
    check_url(&r.urls[0], t.hosts)?;
    Ok(r)
}

// ---------- platform ----------

/// Which of a vendor's file names is for this PC: Windows x64, Linux x64 or Linux arm64.
pub(crate) fn pick_platform(
    windows: &'static str,
    x64: &'static str,
    arm64: &'static str,
) -> &'static str {
    if cfg!(windows) {
        windows
    } else if cfg!(target_arch = "aarch64") {
        arm64
    } else {
        x64
    }
}

// ---------- version helpers ----------

pub fn parse_ver(s: &str) -> Vec<u64> {
    s.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// "22" matches 22.24.0; "22.24" matches 22.24.0; "22.2" does not match 22.24.0.
pub fn matches_req(version: &str, req: &str) -> bool {
    version == req || version.starts_with(&format!("{req}."))
}

// ---------- PHP ----------

pub fn pick_php(json: &str, req: Option<&str>) -> Result<(String, String, String)> {
    let v: Value = serde_json::from_str(json).context("parsing PHP releases.json")?;
    let obj = v.as_object().context("releases.json is not an object")?;
    let is_branch = |k: &str| {
        let p: Vec<_> = k.split('.').collect();
        p.len() == 2 && p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit()))
    };
    let mut branches: Vec<&String> = obj.keys().filter(|k| is_branch(k)).collect();
    branches.sort_by_key(|k| parse_ver(k));
    let branch = match req {
        None => branches.last().copied(),
        Some(r) => {
            let b: String = r.split('.').take(2).collect::<Vec<_>>().join(".");
            if r.split('.').count() == 1 {
                branches
                    .iter()
                    .rev()
                    .find(|k| k.starts_with(&format!("{r}.")))
                    .copied()
            } else {
                branches.iter().find(|k| **k == &b).copied()
            }
        }
    }
    .with_context(|| {
        let all: Vec<_> = branches.iter().map(|b| b.as_str()).collect();
        format!(
            "PHP {} not found. Available branches: {}",
            req.unwrap_or("?"),
            all.join(", ")
        )
    })?;
    let entry = &obj[branch.as_str()];
    let version = entry["version"].as_str().context("no version field")?;
    if let Some(r) = req
        && r.split('.').count() > 2
        && r != version
    {
        bail!(
            "PHP {r} is not offered: only the newest patch of each branch is indexed (PHP {branch} is {version})"
        );
    }
    let build = entry
        .as_object()
        .and_then(|o| {
            o.iter()
                .find(|(k, _)| k.starts_with("nts-vs") && k.ends_with("-x64"))
        })
        .map(|(_, v)| v)
        .with_context(|| format!("no NTS x64 build listed for PHP {version}"))?;
    let zip = &build["zip"];
    let path = zip["path"].as_str().context("no zip path")?;
    let sha = zip["sha256"].as_str().context("no sha256")?;
    Ok((version.to_string(), path.to_string(), sha.to_string()))
}

fn resolve_php(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let json = get_text(
        c,
        "https://downloads.php.net/~windows/releases/releases.json",
    )?;
    let (version, path, sha256) = pick_php(&json, req)?;
    Ok(Resolved {
        tool: "php",
        version,
        urls: vec![
            format!("https://downloads.php.net/~windows/releases/{path}"),
            format!("https://downloads.php.net/~windows/releases/archives/{path}"),
        ],
        sha256,
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- nginx (pinned) ----------

/// nginx publishes only a PGP signature, no SHA-256, so we pin hashes that were reviewed by hand:
/// the zip was downloaded from nginx.org and its `.asc` verified with gpg against nginx's published
/// signing keys. Procedure to add a version: docs/PINNING.md. Newest first; the first entry is the default.
pub const NGINX_PINNED: &[(&str, &str)] = &[(
    "1.30.9",
    "db2abd0f1a9fcee92a07ecaeb929a721fe40efe1171ea8cecb3317297791559a",
)];

pub fn pick_nginx<'a>(
    pinned: &'a [(&'a str, &'a str)],
    req: Option<&str>,
) -> Result<(&'a str, &'a str)> {
    pinned
        .iter()
        .find(|(v, _)| req.is_none_or(|r| matches_req(v, r)))
        .copied()
        .with_context(|| {
            let all: Vec<_> = pinned.iter().map(|(v, _)| *v).collect();
            format!(
                "nginx {} is not available: only reviewed versions can be installed ({}). See docs/PINNING.md",
                req.unwrap_or("?"),
                all.join(", ")
            )
        })
}

fn resolve_nginx(req: Option<&str>) -> Result<Resolved> {
    let (version, sha256) = pick_nginx(NGINX_PINNED, req)?;
    Ok(Resolved {
        tool: "nginx",
        version: version.to_string(),
        urls: vec![format!("https://nginx.org/download/nginx-{version}.zip")],
        sha256: sha256.to_string(),
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- Apache (pinned) ----------

/// The Apache project publishes no Windows build; Apache Lounge is where its documentation points first.
/// Pinned after checking their PGP signature: version, build, SHA-256.
pub const APACHE_PINNED: &[(&str, &str, &str)] = &[(
    "2.4.72",
    "261209-Win64-VS18",
    "12940ba85884332b3cbf6c0e3b03dd74819087df6bc42032b4105b7d847c61a2",
)];

fn resolve_apache(req: Option<&str>) -> Result<Resolved> {
    let (version, build, sha256) = APACHE_PINNED
        .iter()
        .find(|(v, _, _)| req.is_none_or(|r| matches_req(v, r)))
        .with_context(|| {
            let all: Vec<_> = APACHE_PINNED.iter().map(|(v, _, _)| *v).collect();
            format!(
                "Apache {} is not available: only reviewed versions can be installed ({}). See docs/PINNING.md",
                req.unwrap_or("?"),
                all.join(", ")
            )
        })?;
    let series = build.rsplit('-').next().unwrap_or_default();
    Ok(Resolved {
        tool: "apache",
        version: version.to_string(),
        urls: vec![format!(
            "https://www.apachelounge.com/download/{series}/binaries/httpd-{version}-{build}.zip"
        )],
        sha256: sha256.to_string(),
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- MySQL (pinned) ----------

/// MySQL publishes MD5 and a PGP signature, no SHA-256: pinned after review, like nginx.
pub const MYSQL_PINNED: &[(&str, &str)] = &[(
    "8.4.13.1",
    "b96b13299bd0e74deaf543ae77d7aea5dac57bfae24ae30902d8899912a43382",
)];

fn resolve_mysql(req: Option<&str>) -> Result<Resolved> {
    let (version, sha256) = MYSQL_PINNED
        .iter()
        .find(|(v, _)| req.is_none_or(|r| matches_req(v, r)))
        .with_context(|| {
            let all: Vec<_> = MYSQL_PINNED.iter().map(|(v, _)| *v).collect();
            format!(
                "MySQL {} is not available: only reviewed versions can be installed ({}). See docs/PINNING.md",
                req.unwrap_or("?"),
                all.join(", ")
            )
        })?;
    let series: Vec<&str> = version.split('.').take(2).collect();
    Ok(Resolved {
        tool: "mysql",
        version: version.to_string(),
        urls: vec![format!(
            "https://cdn.mysql.com/Downloads/MySQL-{}/mysql-{version}-winx64.zip",
            series.join(".")
        )],
        sha256: sha256.to_string(),
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- WordPress (pinned) ----------

/// WordPress publishes SHA-1 and MD5 only: pinned after review (docs/PINNING.md). Not a tool that
/// `install` offers; `new wordpress` unpacks it into the new project.
const WORDPRESS_PINNED: (&str, &str) = (
    "7.2",
    "1c2cc8b25bf47aedc0bf5efcdd3188280cadab326ef40f2f90f84940517889a7",
);

pub fn wordpress() -> Resolved {
    let (version, sha256) = WORDPRESS_PINNED;
    Resolved {
        tool: "wordpress",
        version: version.to_string(),
        urls: vec![format!("https://wordpress.org/wordpress-{version}.zip")],
        sha256: sha256.to_string(),
        size: None,
        layout: Layout::Zip,
    }
}

// ---------- phpMyAdmin ----------

/// The newest release, or an exact older one; each has its `.sha256` next to the zip.
fn resolve_phpmyadmin(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let exact = req.filter(|r| r.split('.').count() == 3);
    let version = match exact {
        Some(v) => v.to_string(),
        None => {
            let json = get_text(c, "https://www.phpmyadmin.net/home_page/version.json")?;
            let v: Value = serde_json::from_str(&json).context("parsing version.json")?;
            let latest = v["version"].as_str().context("no version field")?;
            if let Some(r) = req
                && !matches_req(latest, r)
            {
                bail!(
                    "phpMyAdmin {r}: the newest is {latest}; give an older one in full, like 5.2.2"
                );
            }
            latest.to_string()
        }
    };
    // It becomes part of a URL and of a folder name.
    if !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        bail!("'{version}' is not a phpMyAdmin version");
    }
    let url = format!(
        "https://files.phpmyadmin.net/phpMyAdmin/{version}/phpMyAdmin-{version}-all-languages.zip"
    );
    let sums = get_text(c, &format!("{url}.sha256"))?;
    let sha256 = sums.split_whitespace().next().unwrap_or_default();
    Ok(Resolved {
        tool: "phpmyadmin",
        version,
        sha256: sha256.to_string(),
        urls: vec![url],
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- Node.js ----------

/// What index.json calls the build for this PC, and what that file's name ends in.
fn node_build() -> (&'static str, &'static str) {
    (
        pick_platform("win-x64-zip", "linux-x64", "linux-arm64"),
        pick_platform("win-x64.zip", "linux-x64.tar.gz", "linux-arm64.tar.gz"),
    )
}

pub fn pick_node(index: &str, req: Option<&str>) -> Result<String> {
    let v: Value = serde_json::from_str(index).context("parsing Node index.json")?;
    let list = v.as_array().context("index.json is not an array")?;
    for e in list {
        let ver = e["version"].as_str().unwrap_or("").trim_start_matches('v');
        let has_zip = e["files"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == node_build().0));
        if ver.is_empty() || ver.contains('-') || !has_zip {
            continue;
        }
        let ok = match req {
            None => e["lts"].is_string(),
            Some(r) => matches_req(ver, r),
        };
        if ok {
            return Ok(ver.to_string());
        }
    }
    bail!(
        "Node.js {} not found in the official index",
        req.unwrap_or("LTS")
    )
}

/// Finds `<file>` in a SHASUMS256.txt body ("<hash>  <file>").
pub fn find_shasum(text: &str, file: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let (h, f) = (it.next()?, it.next()?);
        (f.trim_start_matches('*') == file).then(|| h.to_string())
    })
}

fn resolve_node(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let index = get_text(c, "https://nodejs.org/dist/index.json")?;
    let version = pick_node(&index, req)?;
    let file = format!("node-v{version}-{}", node_build().1);
    let sums = get_text(
        c,
        &format!("https://nodejs.org/dist/v{version}/SHASUMS256.txt"),
    )?;
    let sha256 =
        find_shasum(&sums, &file).with_context(|| format!("{file} not in SHASUMS256.txt"))?;
    Ok(Resolved {
        tool: "node",
        urls: vec![format!("https://nodejs.org/dist/v{version}/{file}")],
        version,
        sha256,
        size: None,
        layout: if cfg!(windows) {
            Layout::Zip
        } else {
            Layout::TarGz
        },
    })
}

// ---------- Composer ----------

pub fn pick_composer(json: &str, req: Option<&str>) -> Result<(String, String)> {
    let v: Value = serde_json::from_str(json).context("parsing composer versions")?;
    let list = v["stable"].as_array().context("no stable list")?;
    for e in list {
        let ver = e["version"].as_str().unwrap_or("");
        let ok = req.is_none_or(|r| matches_req(ver, r));
        if ok && let Some(p) = e["path"].as_str() {
            return Ok((ver.to_string(), p.to_string()));
        }
    }
    bail!("Composer {} not found", req.unwrap_or("stable"))
}

fn resolve_composer(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let json = get_text(c, "https://getcomposer.org/versions")?;
    let (version, path) = pick_composer(&json, req)?;
    let sum = get_text(c, &format!("https://getcomposer.org{path}.sha256sum"))?;
    let sha256 = sum
        .split_whitespace()
        .next()
        .context("empty sha256sum")?
        .to_string();
    Ok(Resolved {
        tool: "composer",
        urls: vec![format!("https://getcomposer.org{path}")],
        version,
        sha256,
        size: None,
        layout: Layout::File("composer.phar"),
    })
}

// ---------- MariaDB ----------

/// Picks the major series id (e.g. "12.3") from /rest-api/mariadb/.
pub fn pick_mariadb_major(json: &str, req: Option<&str>) -> Result<String> {
    let v: Value = serde_json::from_str(json).context("parsing MariaDB release list")?;
    let list = v["major_releases"]
        .as_array()
        .context("no major_releases")?;
    for e in list {
        let id = e["release_id"].as_str().unwrap_or("");
        let ok = match req {
            None => {
                e["release_status"] == "Stable" && e["release_support_type"] == "Long Term Support"
            }
            Some(r) => matches_req(id, r) || matches_req(r, id),
        };
        if ok {
            return Ok(id.to_string());
        }
    }
    bail!("MariaDB {} not found", req.unwrap_or("LTS"))
}

/// Picks (version, url, sha256) for the Windows zip from /rest-api/mariadb/<major>/.
pub fn pick_mariadb_file(json: &str, req: Option<&str>) -> Result<(String, String, String)> {
    let v: Value = serde_json::from_str(json).context("parsing MariaDB releases")?;
    let rels = v["releases"].as_object().context("no releases")?;
    let mut keys: Vec<&String> = rels
        .keys()
        .filter(|k| req.is_none_or(|r| matches_req(k, r)))
        .collect();
    keys.sort_by_key(|k| parse_ver(k));
    for k in keys.iter().rev() {
        let files = rels[k.as_str()]["files"].as_array();
        let f = files.and_then(|fs| {
            fs.iter().find(|f| {
                f["os"] == "Windows"
                    && f["file_name"]
                        .as_str()
                        .is_some_and(|n| n.ends_with("-winx64.zip"))
            })
        });
        if let Some(f) = f {
            let url = f["file_download_url"].as_str().context("no download url")?;
            let sha = f["checksum"]["sha256sum"].as_str().context("no sha256")?;
            return Ok((
                k.to_string(),
                url.replacen("http://", "https://", 1),
                sha.to_string(),
            ));
        }
    }
    bail!(
        "no Windows zip for MariaDB {}",
        req.unwrap_or("(newest LTS)")
    )
}

fn resolve_mariadb(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let majors = get_text(c, "https://downloads.mariadb.org/rest-api/mariadb/")?;
    let major = pick_mariadb_major(&majors, req)?;
    let rel = get_text(
        c,
        &format!("https://downloads.mariadb.org/rest-api/mariadb/{major}/"),
    )?;
    let (version, url, sha256) = pick_mariadb_file(&rel, req)?;
    Ok(Resolved {
        tool: "mariadb",
        version,
        urls: vec![url],
        sha256,
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- PostgreSQL (EDB binaries) ----------

const EDB_PAGE: &str = "https://www.enterprisedb.com/download-postgresql-binaries";
const EDB_BASE: &str = "https://get.enterprisedb.com/postgresql";

/// Finds every `postgresql-<version>-<build>-windows-x64-binaries.zip` named on the EDB binaries page
/// (it links the `.sha256` of each supported major). Returns (version, build), newest first.
/// The page has no machine-readable index, so this is a narrow scan; if EDB changes the page the
/// result is empty and the caller fails with a clear error instead of guessing.
pub fn scan_edb_page(html: &str) -> Vec<(String, String)> {
    const PRE: &str = "postgresql-";
    const POST: &str = "-windows-x64-binaries.zip";
    let mut found: Vec<(String, String)> = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find(PRE) {
        rest = &rest[i + PRE.len()..];
        let Some(end) = rest.find(POST) else { break };
        let mid = &rest[..end];
        // Only entries that link a `.sha256` (unsupported old majors do not), so nothing is offered unverifiable.
        let has_sum = rest[end + POST.len()..].starts_with(".sha256");
        // mid looks like "19.0-4": digits and dots, a dash, digits
        if has_sum
            && let Some((ver, build)) = mid.split_once('-')
            && !ver.is_empty()
            && !build.is_empty()
            && ver.chars().all(|c| c.is_ascii_digit() || c == '.')
            && build.chars().all(|c| c.is_ascii_digit())
            && ver.split('.').count() >= 2
            && !found.iter().any(|(v, _)| v == ver)
        {
            found.push((ver.to_string(), build.to_string()));
        }
    }
    found.sort_by_key(|(v, _)| std::cmp::Reverse(parse_ver(v)));
    found
}

pub fn pick_postgres(found: &[(String, String)], req: Option<&str>) -> Result<(String, String)> {
    found
        .iter()
        .find(|(v, _)| req.is_none_or(|r| matches_req(v, r)))
        .cloned()
        .with_context(|| {
            let all: Vec<_> = found.iter().map(|(v, _)| v.as_str()).collect();
            format!(
                "PostgreSQL {} not found on the EDB binaries page. Available: {}",
                req.unwrap_or("?"),
                if all.is_empty() {
                    "none (the page layout may have changed)".to_string()
                } else {
                    all.join(", ")
                }
            )
        })
}

fn resolve_postgres(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let found = scan_edb_page(&get_text(c, EDB_PAGE)?);
    let (version, build) = pick_postgres(&found, req)?;
    let file = format!("postgresql-{version}-{build}-windows-x64-binaries.zip");
    let sum = get_text(c, &format!("{EDB_BASE}/{file}.sha256"))?;
    let mut it = sum.split_whitespace();
    let sha256 = it.next().context("empty .sha256 file")?.to_string();
    if let Some(name) = it.next()
        && name.trim_start_matches('*') != file
    {
        bail!("EDB .sha256 names '{name}', expected '{file}'; refusing");
    }
    Ok(Resolved {
        tool: "postgres",
        version,
        urls: vec![format!("{EDB_BASE}/{file}")],
        sha256,
        size: None,
        layout: Layout::Zip,
    })
}

// ---------- Redis (community Windows build) ----------

/// Redis has no official Windows build. The MSYS2 zip of redis-windows is used; GitHub lists the
/// SHA-256 of every asset.
pub fn pick_redis(json: &str) -> Result<(String, String, String, u64)> {
    let v: Value = serde_json::from_str(json).context("parsing GitHub release")?;
    let tag = v["tag_name"].as_str().context("no tag_name")?;
    // It becomes part of a folder name.
    if !tag.chars().all(|c| c.is_ascii_digit() || c == '.') {
        bail!("unexpected release name '{tag}'");
    }
    let name = format!("Redis-{tag}-Windows-x64-msys2.zip");
    let a = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == name.as_str()))
        .with_context(|| format!("{name} not in release assets"))?;
    let digest = a["digest"].as_str().context("asset has no digest")?;
    let sha = digest
        .strip_prefix("sha256:")
        .context("digest is not sha256")?;
    Ok((
        tag.to_string(),
        a["browser_download_url"]
            .as_str()
            .context("no download url")?
            .to_string(),
        sha.to_string(),
        a["size"].as_u64().unwrap_or(0),
    ))
}

fn resolve_redis(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let base = "https://api.github.com/repos/redis-windows/redis-windows/releases";
    let url = match req {
        None => format!("{base}/latest"),
        Some(r) => format!("{base}/tags/{r}"),
    };
    let (version, dl, sha256, size) = pick_redis(&get_text(c, &url)?)?;
    Ok(Resolved {
        tool: "redis",
        version,
        urls: vec![dl],
        sha256,
        size: Some(size).filter(|s| *s > 0),
        layout: Layout::Zip,
    })
}

// ---------- Meilisearch ----------

/// The community binary. `meilisearch-enterprise-*` is under another license and is not taken.
pub fn pick_meilisearch(json: &str) -> Result<(String, String, String, u64)> {
    let v: Value = serde_json::from_str(json).context("parsing GitHub release")?;
    let tag = v["tag_name"].as_str().context("no tag_name")?;
    let version = tag.trim_start_matches('v');
    // It becomes part of a folder name.
    if !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        bail!("unexpected release name '{tag}'");
    }
    let name = pick_platform(
        "meilisearch-windows-amd64.exe",
        "meilisearch-linux-amd64",
        "meilisearch-linux-aarch64",
    );
    let a = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == name))
        .with_context(|| format!("{name} not in release assets"))?;
    let digest = a["digest"].as_str().context("asset has no digest")?;
    let sha = digest
        .strip_prefix("sha256:")
        .context("digest is not sha256")?;
    Ok((
        version.to_string(),
        a["browser_download_url"]
            .as_str()
            .context("no download url")?
            .to_string(),
        sha.to_string(),
        a["size"].as_u64().unwrap_or(0),
    ))
}

fn resolve_meilisearch(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let base = "https://api.github.com/repos/meilisearch/meilisearch/releases";
    let url = match req {
        None => format!("{base}/latest"),
        Some(r) => format!("{base}/tags/v{}", r.trim_start_matches('v')),
    };
    let (version, dl, sha256, size) = pick_meilisearch(&get_text(c, &url)?)?;
    Ok(Resolved {
        tool: "meilisearch",
        version,
        urls: vec![dl],
        sha256,
        size: Some(size).filter(|s| *s > 0),
        layout: Layout::File(pick_platform(
            "meilisearch.exe",
            "meilisearch",
            "meilisearch",
        )),
    })
}

// ---------- cloudflared ----------

fn resolve_cloudflared(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let base = "https://api.github.com/repos/cloudflare/cloudflared/releases";
    let url = match req {
        None => format!("{base}/latest"),
        Some(r) => format!("{base}/tags/{r}"),
    };
    let v: Value = serde_json::from_str(&get_text(c, &url)?).context("parsing GitHub release")?;
    let tag = v["tag_name"].as_str().context("no tag_name")?;
    if !tag.chars().all(|c| c.is_ascii_digit() || c == '.') {
        bail!("unexpected release name '{tag}'");
    }
    let name = pick_platform(
        "cloudflared-windows-amd64.exe",
        "cloudflared-linux-amd64",
        "cloudflared-linux-arm64",
    );
    let a = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == name))
        .with_context(|| format!("{name} not in release assets"))?;
    let sha = a["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .context("asset has no sha256 digest")?;
    Ok(Resolved {
        tool: "cloudflared",
        version: tag.to_string(),
        urls: vec![
            a["browser_download_url"]
                .as_str()
                .context("no download url")?
                .to_string(),
        ],
        sha256: sha.to_string(),
        size: a["size"].as_u64().filter(|s| *s > 0),
        layout: Layout::File(pick_platform(
            "cloudflared.exe",
            "cloudflared",
            "cloudflared",
        )),
    })
}

// ---------- Mailpit ----------

pub fn pick_mailpit(json: &str) -> Result<(String, String, String, u64)> {
    let v: Value = serde_json::from_str(json).context("parsing GitHub release")?;
    let tag = v["tag_name"].as_str().context("no tag_name")?;
    let name = pick_platform(
        "mailpit-windows-amd64.zip",
        "mailpit-linux-amd64.tar.gz",
        "mailpit-linux-arm64.tar.gz",
    );
    let a = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == name))
        .with_context(|| format!("{name} not in release assets"))?;
    let digest = a["digest"].as_str().context("asset has no digest")?;
    let sha = digest
        .strip_prefix("sha256:")
        .context("digest is not sha256")?;
    Ok((
        tag.trim_start_matches('v').to_string(),
        a["browser_download_url"]
            .as_str()
            .context("no download url")?
            .to_string(),
        sha.to_string(),
        a["size"].as_u64().unwrap_or(0),
    ))
}

fn resolve_mailpit(c: &Client, req: Option<&str>) -> Result<Resolved> {
    let url = match req {
        None => "https://api.github.com/repos/axllent/mailpit/releases/latest".to_string(),
        Some(r) => format!(
            "https://api.github.com/repos/axllent/mailpit/releases/tags/v{}",
            r.trim_start_matches('v')
        ),
    };
    let (version, dl, sha256, size) = pick_mailpit(&get_text(c, &url)?)?;
    Ok(Resolved {
        tool: "mailpit",
        version,
        urls: vec![dl],
        sha256,
        size: Some(size).filter(|s| *s > 0),
        layout: if cfg!(windows) {
            Layout::Zip
        } else {
            Layout::TarGz
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matching() {
        assert!(matches_req("22.24.0", "22"));
        assert!(matches_req("22.24.0", "22.24"));
        assert!(matches_req("22.24.0", "22.24.0"));
        assert!(!matches_req("22.24.0", "22.2"));
        assert!(!matches_req("122.1.0", "22"));
    }

    #[test]
    fn checksums_are_never_read_over_plain_http() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sums", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let _ = s.read(&mut [0; 2048]);
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let e = get_text(&client().unwrap(), &url).unwrap_err();
        assert!(format!("{e:#}").contains("not https"), "{e:#}");
    }

    #[test]
    fn url_policy() {
        let h = ["nodejs.org"];
        assert!(check_url("https://nodejs.org/dist/x.zip", &h).is_ok());
        assert!(check_url("http://nodejs.org/dist/x.zip", &h).is_err());
        assert!(check_url("https://evil.example/x.zip", &h).is_err());
        assert!(check_url("https://nodejs.org.evil.example/x.zip", &h).is_err());
    }

    const PHP: &str = r#"{
      "8.3": {"version":"8.3.38","ts-vs16-x64":{"zip":{"path":"php-8.3.38-Win32-vs16-x64.zip","sha256":"aa"}},
              "nts-vs16-x64":{"zip":{"path":"php-8.3.38-nts-Win32-vs16-x64.zip","sha256":"bb"}},
              "nts-vs16-x86":{"zip":{"path":"x86.zip","sha256":"cc"}}},
      "8.4": {"version":"8.4.29","nts-vs17-x64":{"zip":{"path":"php-8.4.29-nts-Win32-vs17-x64.zip","sha256":"dd"}}},
      "8.10": {"version":"8.10.1","nts-vs18-x64":{"zip":{"path":"php-8.10.1-nts-Win32-vs18-x64.zip","sha256":"ee"}}}
    }"#;

    #[test]
    fn php_picks_nts_x64() {
        let (v, p, s) = pick_php(PHP, Some("8.3")).unwrap();
        assert_eq!(
            (v.as_str(), p.as_str(), s.as_str()),
            ("8.3.38", "php-8.3.38-nts-Win32-vs16-x64.zip", "bb")
        );
    }

    #[test]
    fn php_default_is_newest_numeric_branch() {
        // 8.10 is newer than 8.4 numerically, not alphabetically
        assert_eq!(pick_php(PHP, None).unwrap().0, "8.10.1");
        assert_eq!(pick_php(PHP, Some("8")).unwrap().0, "8.10.1");
    }

    #[test]
    fn php_exact_patch_only_if_it_is_latest() {
        assert!(pick_php(PHP, Some("8.3.38")).is_ok());
        assert!(pick_php(PHP, Some("8.3.1")).is_err());
        assert!(pick_php(PHP, Some("9.0")).is_err());
    }

    #[test]
    fn node_skips_prereleases_and_picks_lts() {
        let idx = r#"[
          {"version":"v27.0.0-alpha.1","files":["win-x64-zip"],"lts":false},
          {"version":"v26.15.1","files":["win-x64-zip"],"lts":"Lithium"},
          {"version":"v22.24.0","files":["win-x64-zip"],"lts":"Jod"},
          {"version":"v22.23.0","files":["win-x64-zip"],"lts":"Jod"},
          {"version":"v21.0.0","files":["osx-x64-tar"],"lts":false}]"#
            .replace("win-x64-zip", node_build().0);
        let idx = idx.as_str();
        assert_eq!(pick_node(idx, None).unwrap(), "26.15.1");
        assert_eq!(pick_node(idx, Some("22")).unwrap(), "22.24.0");
        assert_eq!(pick_node(idx, Some("22.23")).unwrap(), "22.23.0");
        assert!(pick_node(idx, Some("21")).is_err());
    }

    #[test]
    fn shasums_lookup() {
        let t = "abc123  node-v22.24.0-win-x64.7z\n4263b6  node-v22.24.0-win-x64.zip\n";
        assert_eq!(
            find_shasum(t, "node-v22.24.0-win-x64.zip").as_deref(),
            Some("4263b6")
        );
        assert_eq!(find_shasum(t, "missing.zip"), None);
    }

    #[test]
    fn composer_latest_and_pinned() {
        let j = r#"{"stable":[{"version":"2.11.4","path":"/download/2.11.4/composer.phar"},
                              {"version":"2.2.34","path":"/download/2.2.34/composer.phar"}]}"#;
        assert_eq!(pick_composer(j, None).unwrap().0, "2.11.4");
        assert_eq!(pick_composer(j, Some("2.2")).unwrap().0, "2.2.34");
        assert!(pick_composer(j, Some("1")).is_err());
    }

    #[test]
    fn mariadb_lts_and_file() {
        let majors = r#"{"major_releases":[
          {"release_id":"13.1","release_status":"Stable","release_support_type":"Rolling"},
          {"release_id":"12.3","release_status":"Stable","release_support_type":"Long Term Support"},
          {"release_id":"11.8","release_status":"Stable","release_support_type":"Long Term Support"}]}"#;
        assert_eq!(pick_mariadb_major(majors, None).unwrap(), "12.3");
        assert_eq!(pick_mariadb_major(majors, Some("11")).unwrap(), "11.8");
        assert_eq!(pick_mariadb_major(majors, Some("12.3.4")).unwrap(), "12.3");

        let rel = r#"{"releases":{
          "12.3.3":{"files":[{"os":"Windows","file_name":"mariadb-12.3.3-winx64.zip","file_download_url":"http://d/12.3.3.zip","checksum":{"sha256sum":"11"}}]},
          "12.3.4":{"files":[{"os":"Linux","file_name":"x.tar.gz"},
                             {"os":"Windows","file_name":"mariadb-12.3.4-winx64.zip","file_download_url":"http://d/12.3.4.zip","checksum":{"sha256sum":"22"}}]}}}"#;
        let (v, url, sha) = pick_mariadb_file(rel, None).unwrap();
        assert_eq!(
            (v.as_str(), url.as_str(), sha.as_str()),
            ("12.3.4", "https://d/12.3.4.zip", "22")
        );
        assert_eq!(pick_mariadb_file(rel, Some("12.3.3")).unwrap().0, "12.3.3");
    }

    #[test]
    fn nginx_only_pinned_versions() {
        let pins = [("1.30.9", "aa"), ("1.28.3", "bb")];
        assert_eq!(pick_nginx(&pins, None).unwrap(), ("1.30.9", "aa"));
        assert_eq!(pick_nginx(&pins, Some("1.28")).unwrap(), ("1.28.3", "bb"));
        assert!(pick_nginx(&pins, Some("1.31")).is_err());
        // the shipped table must hold well-formed hashes
        for (v, h) in NGINX_PINNED {
            assert!(!v.is_empty() && h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn postgres_scans_edb_page_and_picks() {
        let html = r#"<a href="https://get.enterprisedb.com/postgresql/postgresql-9.2.24-1-linux-binaries.tar.gz?x=1">old</a>
          <a href="//get.enterprisedb.com/postgresql/postgresql-18.7-4-windows-x64-binaries.zip.sha256">s</a>
          <a href="//get.enterprisedb.com/postgresql/postgresql-19.0-4-windows-x64-binaries.zip.sha256\">s</a>
          <a href="//get.enterprisedb.com/postgresql/postgresql-9.4.26-1-windows-x64-binaries.zip?ls=1">old</a>
          <a href="//get.enterprisedb.com/postgresql/postgresql-18.7-4-windows-x64-binaries.zip.sha256">dup</a>"#;
        let found = scan_edb_page(html);
        let vers: Vec<_> = found.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(vers, ["19.0", "18.7"]);
        assert_eq!(pick_postgres(&found, None).unwrap().0, "19.0");
        assert_eq!(
            pick_postgres(&found, Some("18")).unwrap(),
            ("18.7".into(), "4".into())
        );
        assert!(pick_postgres(&found, Some("17")).is_err());
        assert!(pick_postgres(&[], None).is_err());
        assert!(scan_edb_page("<html>nothing here</html>").is_empty());
    }

    #[test]
    fn redis_digest() {
        let j = r#"{"tag_name":"8.12.2","assets":[
          {"name":"Redis-8.12.2-Windows-x64-cygwin.zip","digest":"sha256:00"},
          {"name":"Redis-8.12.2-Windows-x64-msys2.zip","digest":"sha256:885b","size":16070695,
           "browser_download_url":"https://example.invalid/r.zip"}]}"#;
        let (v, _, sha, size) = pick_redis(j).unwrap();
        assert_eq!(
            (v.as_str(), sha.as_str(), size),
            ("8.12.2", "885b", 16070695)
        );
        assert!(pick_redis(r#"{"tag_name":"../x","assets":[]}"#).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn mailpit_digest() {
        let j = r#"{"tag_name":"v1.35.1","assets":[
          {"name":"mailpit-linux-amd64.tar.gz","digest":"sha256:00"},
          {"name":"mailpit-windows-amd64.zip","digest":"sha256:9d2c","size":11399149,
           "browser_download_url":"https://github.com/axllent/mailpit/releases/download/v1.35.1/mailpit-windows-amd64.zip"}]}"#;
        let (v, _, sha, size) = pick_mailpit(j).unwrap();
        assert_eq!(
            (v.as_str(), sha.as_str(), size),
            ("1.35.1", "9d2c", 11399149)
        );
        assert!(pick_mailpit(r#"{"tag_name":"v1","assets":[]}"#).is_err());
    }
}
