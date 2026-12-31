//! `litenv share`: a public address for one site, through a Cloudflare quick tunnel.
//!
//! The site's vhost gets a second server block that answers to the public name only. nginx refuses
//! every other unknown name, so the tunnel can reach this one site and nothing else on the machine.

use crate::error::coded;
use crate::proc::{self, Supervisor};
use crate::{config, install, paths, phpmyadmin, stack, web, webconf};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOOL: &str = "cloudflared";

pub fn service_name(domain: &str) -> String {
    format!("share-{domain}")
}

/// Domains that have a tunnel recorded, running or not.
pub fn shared(sup: &Supervisor) -> Result<Vec<String>> {
    Ok(sup
        .list()?
        .into_iter()
        .filter_map(|(s, _)| s.name.strip_prefix("share-").map(String::from))
        .collect())
}

/// Where the public name of a shared site is remembered, so that `up` keeps the address working.
fn host_file(home: &Path, domain: &str) -> PathBuf {
    home.join("run").join(format!("share-{domain}.host"))
}

/// The first quick-tunnel address in cloudflared's output.
fn public_host(log: &str) -> Option<String> {
    log.split("https://").skip(1).find_map(|rest| {
        let host: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
            .collect();
        // api.trycloudflare.com is where the address is asked for; it shows up in error messages.
        (host.ends_with(".trycloudflare.com") && host != "api.trycloudflare.com").then_some(host)
    })
}

/// The site's server block once more, for the public name, without the certificate. Visitors come
/// in over https, so PHP is told so.
fn with_public_block(vhost: &str, domain: &str, host: &str) -> Result<String> {
    // A site behind Apache has a block per scheme. The last one is passed on over HTTPS when the
    // site has a certificate, which is what a visitor of the public address uses.
    let behind = vhost.contains("\n        proxy_pass https://127.0.0.1:");
    let start = if behind {
        vhost.rfind("\nserver {")
    } else {
        vhost.find("\nserver {")
    }
    .context("the site's config has no server block")?;
    let listen = vhost
        .lines()
        .find(|l| l.trim_start().starts_with("listen "))
        .context("the site's config listens nowhere")?;
    let name = format!("server_name {domain};");
    let mut block = String::new();
    for line in vhost[start..].lines() {
        let t = line.trim_start();
        if behind && t.starts_with("listen ") {
            block.push_str(listen);
            block.push('\n');
            continue;
        }
        let tls = (t.starts_with("listen ") && t.ends_with(" ssl;"))
            || t.starts_with("http2 ")
            || t.starts_with("ssl_");
        if tls {
            continue;
        }
        let line = line.replace("X-Forwarded-Proto $scheme;", "X-Forwarded-Proto https;");
        block.push_str(&line.replace(&name, &format!("server_name {host};")));
        block.push('\n');
        if t.starts_with("fastcgi_param SCRIPT_FILENAME") {
            block.push_str("        fastcgi_param HTTPS on;\n");
        }
    }
    if !block.contains(&format!("server_name {host};")) {
        bail!("the site's config does not name {domain}; run `litenv up` again");
    }
    Ok(format!("{}\n# shared as {host}\n{block}", vhost.trim_end()))
}

/// The vhost as `up` writes it, without the public block.
fn without_public_block(vhost: &str) -> String {
    match vhost.find("\n# shared as ") {
        Some(i) => format!("{}\n", vhost[..i].trim_end()),
        None => vhost.to_string(),
    }
}

/// Called by `up` after it rewrote a vhost: a running share keeps its address.
pub fn restore(home: &Path, sup: &Supervisor, domain: &str, vhost: &Path) -> Result<()> {
    if sup.running(&service_name(domain))?.is_none() {
        return Ok(());
    }
    let Ok(host) = fs::read_to_string(host_file(home, domain)) else {
        return Ok(());
    };
    let text = fs::read_to_string(vhost)?;
    let text = with_public_block(&without_public_block(&text), domain, host.trim())?;
    fs::write(vhost, text).with_context(|| format!("writing {}", vhost.display()))
}

/// Called by `up` before it writes the vhost of `dir`: a tunnel that was opened for another project must
/// not start showing this one.
pub fn drop_foreign(home: &Path, sup: &Supervisor, domain: &str, dir: &Path) -> Result<bool> {
    let owner = webconf::project_of(&web::vhost(home, domain));
    if owner.is_some_and(|p| paths::same(&p, dir)) {
        return Ok(false);
    }
    stop_tunnel(home, sup, domain)
}

/// `share --stop`: ends the tunnels of the project in `dir`.
fn stop_shares(home: &Path, sup: &Supervisor, domain: &str, dir: &Path) -> Result<bool> {
    // Also under a domain the project had before `domain` in its litenv.toml was changed.
    let mut domains = stack::other_domains(home, dir, domain);
    domains.push(domain.to_string());
    let (mut stopped, mut changed) = (false, false);
    for domain in domains {
        stopped |= stop_tunnel(home, sup, &domain)?;
        let vhost = web::vhost(home, &domain);
        if webconf::project_of(&vhost).is_some_and(|p| paths::same(&p, dir)) {
            let text = fs::read_to_string(&vhost)?;
            fs::write(&vhost, without_public_block(&text))?;
            changed = true;
        }
    }
    if changed {
        stack::reload_server(home, sup)?;
    }
    Ok(stopped)
}

/// Ends the tunnel of one site. The vhost is the caller's business.
pub fn stop_tunnel(home: &Path, sup: &Supervisor, domain: &str) -> Result<bool> {
    let _ = fs::remove_file(host_file(home, domain));
    sup.stop(&service_name(domain), None, Duration::from_secs(1))
}

/// Laravel's error page shows settings and passwords to whoever causes an error.
fn warnings(dir: &Path) -> Vec<String> {
    let env = fs::read_to_string(dir.join(".env")).unwrap_or_default();
    let debug = env.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| {
            k.trim() == "APP_DEBUG" && v.trim().trim_matches('"').eq_ignore_ascii_case("true")
        })
    });
    debug
        .then(|| {
            "APP_DEBUG=true in .env: an error page would show your settings to visitors".into()
        })
        .into_iter()
        .collect()
}

pub fn run(stop: bool, json_out: bool) -> Result<()> {
    let file = config::find_file().context("there is no litenv.toml here or above")?;
    let dir = file.parent().context("project folder")?;
    let domain = config::load(&file)?.domain;
    // It logs in to the database without a password.
    if domain.eq_ignore_ascii_case(phpmyadmin::DOMAIN) && !stop {
        bail!(
            "phpMyAdmin is not shared: it would give the whole database to anyone with the address"
        );
    }
    let home = paths::home()?;
    let _lock = proc::lock(&home)?;
    let sup = Supervisor::new(&home);
    let name = service_name(&domain);
    let vhost = web::vhost(&home, &domain);
    let ours = webconf::project_of(&vhost).is_some_and(|p| paths::same(&p, dir));

    if stop {
        let stopped = stop_shares(&home, &sup, &domain, dir)?;
        if json_out {
            println!(
                "{}",
                json!({ "ok": true, "domain": domain, "stopped": stopped })
            );
        } else if stopped {
            println!("{domain} is not shared any more");
        } else {
            println!("{domain} was not shared");
        }
        return Ok(());
    }

    if !ours || !stack::site_up(&sup, &domain)? {
        bail!("{domain} is not up. Run `litenv up` first");
    }
    let already = sup.running(&name)?.is_some();
    let host = match fs::read_to_string(host_file(&home, &domain)) {
        Ok(host) if already => host.trim().to_string(),
        _ => {
            if already {
                stop_tunnel(&home, &sup, &domain)?;
            }
            start_tunnel(&home, &sup, &name)?
        }
    };

    let text = fs::read_to_string(&vhost)?;
    let plain = without_public_block(&text);
    let (server, svc) =
        web::running(&sup)?.context("the web server is not running; run `litenv up`")?;
    let applied = with_public_block(&plain, &domain, &host).and_then(|shared| {
        fs::write(&vhost, shared)?;
        server.test(Path::new(&svc.exe), &home)?;
        fs::write(host_file(&home, &domain), &host)?;
        stack::reload_server(&home, &sup)
    });
    if let Err(e) = applied {
        fs::write(&vhost, plain)?;
        stop_tunnel(&home, &sup, &domain)?;
        return Err(e);
    }

    let public = format!("https://{host}");
    let warnings = warnings(dir);
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "domain": domain, "public_url": public, "warnings": warnings })
        );
    } else {
        println!(
            "{domain} is public at {public}\n  anyone with this address can open it; stop with `litenv share --stop`\n  the address takes a few seconds to start working, and changes every time"
        );
        for w in &warnings {
            println!("  warning: {w}");
        }
    }
    Ok(())
}

fn start_tunnel(home: &Path, sup: &Supervisor, name: &str) -> Result<String> {
    let Some(version) = install::installed_newest(TOOL, None)? else {
        coded!(
            NOT_INSTALLED,
            "cloudflared is not installed. Fix: litenv install cloudflared"
        );
    };
    let exe = install::install_dir(TOOL, &version)?.join(paths::exe("cloudflared"));
    let log = sup.log_path(name);
    // The log is appended to: only what this run writes may name the address.
    let before = fs::metadata(&log).map_or(0, |m| m.len() as usize);
    let args = ["tunnel", "--no-autoupdate", "--url", "http://127.0.0.1:80"].map(String::from);
    sup.start(name, &exe, &args, home, None)?;
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let all = fs::read(&log).unwrap_or_default();
        let new = String::from_utf8_lossy(all.get(before..).unwrap_or_default()).into_owned();
        if let Some(host) = public_host(&new) {
            return Ok(host);
        }
        if sup.running(name)?.is_none() || Instant::now() > deadline {
            let _ = sup.stop(name, None, Duration::from_secs(1));
            bail!(
                "cloudflared gave no address. Log {}:\n{}",
                log.display(),
                stack::tail_lines(&log, 10)
            );
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_read_from_the_log() {
        let log = "INF see https://developers.cloudflare.com/x\nERR https://api.trycloudflare.com/tunnel\nINF |  https://ab-cd-12.trycloudflare.com   |";
        assert_eq!(public_host(log).unwrap(), "ab-cd-12.trycloudflare.com");
        assert!(public_host("nothing https://example.com").is_none());
    }

    #[test]
    fn the_public_block_has_its_own_name_and_no_certificate() {
        let vhost = "# x\nupstream u {\n    server 127.0.0.1:9000;\n}\n\nserver {\n    listen 127.0.0.1:80;\n    listen 127.0.0.1:443 ssl;\n    http2 on;\n    ssl_certificate \"c\";\n    server_name a.test;\n    location ~ \\.php$ {\n        fastcgi_param SCRIPT_FILENAME $x;\n    }\n}\n";
        let shared = with_public_block(vhost, "a.test", "p.trycloudflare.com").unwrap();
        let public = &shared[shared.find("# shared as").unwrap()..];
        assert!(public.contains("server_name p.trycloudflare.com;"));
        assert!(public.contains("fastcgi_param HTTPS on;"));
        assert!(
            !public.contains("ssl") && !public.contains("a.test"),
            "{public}"
        );
        assert_eq!(without_public_block(&shared), vhost);
        assert!(with_public_block(vhost, "b.test", "p.trycloudflare.com").is_err());
    }

    #[test]
    fn a_site_behind_apache_is_shared_through_its_https_port() {
        let vhost = "# x\n\nserver {\n    listen 127.0.0.1:80;\n    server_name a.test;\n    location / {\n        proxy_pass http://127.0.0.1:9100;\n    }\n}\n\nserver {\n    listen 127.0.0.1:443 ssl;\n    http2 on;\n    ssl_certificate \"c\";\n    server_name a.test;\n    location / {\n        proxy_pass https://127.0.0.1:9101;\n        proxy_set_header X-Forwarded-Proto $scheme;\n    }\n}\n";
        let shared = with_public_block(vhost, "a.test", "p.trycloudflare.com").unwrap();
        let public = &shared[shared.find("# shared as").unwrap()..];
        assert!(public.contains("listen 127.0.0.1:80;"), "{public}");
        assert!(public.contains("proxy_pass https://127.0.0.1:9101;"));
        assert!(public.contains("X-Forwarded-Proto https;") && !public.contains("ssl"));
        assert_eq!(without_public_block(&shared), vhost);
    }

    #[cfg(windows)]
    #[test]
    fn a_tunnel_does_not_pass_to_another_project() {
        let d = tempfile::tempdir().unwrap();
        let (home, a, b) = (d.path(), d.path().join("a"), d.path().join("b"));
        let sup = Supervisor::new(home);
        let vhost = web::vhost(home, "x.test");
        fs::create_dir_all(vhost.parent().unwrap()).unwrap();
        fs::write(&vhost, webconf::project_line(&a)).unwrap();
        // Stands in for cloudflared.
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE");
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        let name = service_name("x.test");
        sup.start(&name, &ping, &args, &std::env::temp_dir(), None)
            .unwrap();
        assert!(!drop_foreign(home, &sup, "x.test", &a).unwrap());
        assert!(
            sup.running(&name).unwrap().is_some(),
            "its own tunnel stays"
        );
        let dropped = drop_foreign(home, &sup, "x.test", &b).unwrap();
        let alive = sup.running(&name).unwrap().is_some();
        sup.stop(&name, None, Duration::from_secs(1)).unwrap();
        assert!(dropped && !alive, "another project must not inherit it");
    }

    #[cfg(windows)]
    #[test]
    fn stopping_a_share_finds_the_tunnel_of_the_old_domain() {
        let d = tempfile::tempdir().unwrap();
        let (home, a) = (d.path(), d.path().join("a"));
        let sup = Supervisor::new(home);
        let vhost = web::vhost(home, "old.test");
        fs::create_dir_all(vhost.parent().unwrap()).unwrap();
        fs::write(&vhost, webconf::project_line(&a)).unwrap();
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE");
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        let name = service_name("old.test");
        sup.start(&name, &ping, &args, &std::env::temp_dir(), None)
            .unwrap();
        let stopped = stop_shares(home, &sup, "new.test", &a).unwrap();
        let alive = sup.running(&name).unwrap().is_some();
        sup.stop(&name, None, Duration::from_secs(1)).unwrap();
        assert!(stopped && !alive);
    }
}
