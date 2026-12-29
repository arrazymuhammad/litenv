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
    if vhost.contains("\n# http-begin\n") {
        return with_apache_block(vhost, domain, host);
    }
    let start = vhost
        .find("\nserver {")
        .context("the site's config has no server block")?;
    let name = format!("server_name {domain};");
    let mut block = String::new();
    for line in vhost[start..].lines() {
        let t = line.trim_start();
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

/// The same for Apache, whose config marks the plain HTTP virtual host.
fn with_apache_block(vhost: &str, domain: &str, host: &str) -> Result<String> {
    let block = vhost
        .split_once("\n# http-begin\n")
        .and_then(|(_, rest)| rest.split_once("# http-end"))
        .map(|(block, _)| block)
        .context("the site's config has no http block")?;
    let name = format!("ServerName {domain}\n");
    if !block.contains(&name) {
        bail!("the site's config does not name {domain}; run `litenv up` again");
    }
    let block = block
        .replace(&name, &format!("ServerName {host}\n"))
        .replace("X-Forwarded-Proto \"http\"", "X-Forwarded-Proto \"https\"")
        .replace("</VirtualHost>", "    SetEnv HTTPS on\n</VirtualHost>");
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
        let stopped = stop_tunnel(&home, &sup, &domain)?;
        if ours {
            let text = fs::read_to_string(&vhost)?;
            fs::write(&vhost, without_public_block(&text))?;
            stack::reload_server(&home, &sup)?;
        }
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
    let exe = install::install_dir(TOOL, &version)?.join("cloudflared.exe");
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
    fn the_apache_public_block_is_a_plain_copy_under_the_public_name() {
        let vhost = "# x\n# http-begin\n<VirtualHost 127.0.0.1:80>\n    ServerName a.test\n</VirtualHost>\n# http-end\n<VirtualHost 127.0.0.1:443>\n    ServerName a.test\n    SSLEngine on\n</VirtualHost>\n";
        let shared = with_public_block(vhost, "a.test", "p.trycloudflare.com").unwrap();
        let public = &shared[shared.find("# shared as").unwrap()..];
        assert!(
            public.contains("ServerName p.trycloudflare.com\n"),
            "{public}"
        );
        assert!(public.contains("SetEnv HTTPS on") && !public.contains("SSLEngine"));
        assert_eq!(without_public_block(&shared), vhost);
        assert!(with_public_block(vhost, "b.test", "p.trycloudflare.com").is_err());
    }
}
