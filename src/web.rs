//! The web servers. nginx is always the one on ports 80 and 443. A project that needs `.htaccess` is
//! served by Apache behind it: its site has a pair of ports of its own (HTTP and HTTPS), and nginx
//! passes the domain on to them. The nginx config is in `webconf`; the Apache config is here.

use crate::proc::{self, Supervisor, Svc};
use crate::webconf::{self, Site, fwd};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Server {
    Nginx,
    Apache,
}

/// Arguments for our config, for a process running in the server's folder under `run`. Relative on
/// purpose, as for nginx: the path of the LitEnv home may hold letters a command line cannot carry.
const APACHE_ARGS: [&str; 4] = ["-d", ".", "-f", "httpd.conf"];

impl Server {
    pub const ALL: [Server; 2] = [Server::Nginx, Server::Apache];

    pub fn from_name(name: &str) -> Result<Server> {
        match name {
            "nginx" => Ok(Server::Nginx),
            "apache" => Ok(Server::Apache),
            other => bail!("server '{other}' is not known; use \"nginx\" or \"apache\""),
        }
    }

    /// Also the service name and the tool `install` knows.
    pub fn name(self) -> &'static str {
        match self {
            Server::Nginx => "nginx",
            Server::Apache => "apache",
        }
    }

    /// The server's folder under `run`: config, `sites/` and pid file.
    pub fn prefix(self, home: &Path) -> PathBuf {
        home.join("run").join(self.name())
    }

    pub fn sites(self, home: &Path) -> PathBuf {
        self.prefix(home).join("sites")
    }

    /// The program inside an installed version.
    pub fn exe(self, dir: &Path) -> PathBuf {
        match self {
            Server::Nginx => dir.join(crate::paths::exe("nginx")),
            Server::Apache => dir.join("Apache24").join("bin").join("httpd.exe"),
        }
    }

    fn command(self, exe: &Path, home: &Path) -> Command {
        match self {
            Server::Nginx => webconf::nginx_cmd(exe, home),
            Server::Apache => {
                let mut c = Command::new(exe);
                c.args(APACHE_ARGS).current_dir(self.prefix(home));
                c
            }
        }
    }

    pub fn start(self, home: &Path, sup: &Supervisor, exe: &Path, port: u16) -> Result<Svc> {
        let args = match self {
            Server::Nginx => webconf::NGINX_ARGS.map(String::from).to_vec(),
            Server::Apache => APACHE_ARGS.map(String::from).to_vec(),
        };
        sup.start(self.name(), exe, &args, &self.prefix(home), Some(port))
    }

    /// Writes the main config and the site's. Returns the path of the site's.
    pub fn write(self, home: &Path, dir: &Path, site: &Site) -> Result<PathBuf> {
        match self {
            Server::Nginx => Ok(webconf::write_nginx(home, dir, site)?.1),
            Server::Apache => write_apache(home, dir, site),
        }
    }

    /// The server's own check of the generated config, with its message on failure.
    pub fn test(self, exe: &Path, home: &Path) -> Result<()> {
        if self == Server::Nginx {
            return webconf::nginx_test(exe, home);
        }
        let out = self
            .command(exe, home)
            .arg("-t")
            .output()
            .with_context(|| format!("running {}", exe.display()))?;
        if out.status.success() {
            return Ok(());
        }
        bail!(
            "Apache rejected the generated config:\n{}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }

    /// Makes the running server read its config again. Running requests are finished first.
    pub fn reload(self, home: &Path, svc: &Svc) -> Result<()> {
        let exe = Path::new(&svc.exe);
        match self {
            Server::Nginx => {
                let out = self
                    .command(exe, home)
                    .args(["-s", "reload"])
                    .output()
                    .with_context(|| format!("running {}", exe.display()))?;
                if !out.status.success() {
                    bail!(
                        "nginx -s reload failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    );
                }
                Ok(())
            }
            // Apache exits altogether when it reloads a broken config, so it is checked first.
            Server::Apache => {
                self.test(exe, home)?;
                proc::set_event(&format!("ap{}_restart", svc.pid))
            }
        }
    }

    pub fn stop(self, home: &Path, sup: &Supervisor, svc: &Svc) -> Result<bool> {
        let grace = Duration::from_secs(5);
        match self {
            Server::Nginx => {
                let mut quit = self.command(Path::new(&svc.exe), home);
                quit.args(["-s", "quit"]);
                sup.stop(self.name(), Some(quit), grace)
            }
            Server::Apache => {
                if proc::set_event(&format!("ap{}_shutdown", svc.pid)).is_ok() {
                    let end = Instant::now() + grace;
                    while sup.running(self.name())?.is_some() && Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                sup.stop(self.name(), None, Duration::ZERO)?;
                Ok(true)
            }
        }
    }

    /// The text `up` waits for at `/__litenv/ping` is served from this file by Apache.
    fn ping_file(home: &Path, domain: &str) -> PathBuf {
        Server::Apache
            .prefix(home)
            .join("ping")
            .join(format!("{domain}.txt"))
    }
}

/// The server on ports 80 and 443, if it is running.
pub fn running(sup: &Supervisor) -> Result<Option<(Server, Svc)>> {
    Ok(sup
        .running(Server::Nginx.name())?
        .map(|svc| (Server::Nginx, svc)))
}

/// The server a project is served by: the one it names, else nginx.
pub fn wanted(project: &crate::config::Project) -> Result<Server> {
    project
        .server
        .as_deref()
        .map_or(Ok(Server::Nginx), Server::from_name)
}

/// The configs in one server's `sites/` folder.
fn confs(server: Server, home: &Path) -> Vec<PathBuf> {
    fs::read_dir(server.sites(home))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "conf"))
        .collect()
}

/// One per site that is up. Every site has an nginx config, also one Apache serves.
pub fn site_files(home: &Path) -> Vec<PathBuf> {
    confs(Server::Nginx, home)
}

/// The nginx config of `domain`. A path that does not exist when the site is not up.
pub fn vhost(home: &Path, domain: &str) -> PathBuf {
    Server::Nginx.sites(home).join(format!("{domain}.conf"))
}

/// The Apache config of `domain`, which exists when Apache serves it.
pub fn backend_file(home: &Path, domain: &str) -> PathBuf {
    Server::Apache.sites(home).join(format!("{domain}.conf"))
}

/// Takes a site out of both servers.
pub fn remove_site(home: &Path, domain: &str) {
    let _ = fs::remove_file(vhost(home, domain));
    let _ = fs::remove_file(backend_file(home, domain));
}

/// The ports Apache's sites listen on, without those of `except`.
pub fn backend_ports(home: &Path, except: Option<&str>) -> Vec<u16> {
    confs(Server::Apache, home)
        .iter()
        .filter(|f| except.is_none_or(|d| f.file_stem().is_none_or(|s| s != d)))
        .filter_map(|f| fs::read_to_string(f).ok())
        .flat_map(|text| listen_ports(&text))
        .collect()
}

/// The ports of the `Listen` lines of a generated site config.
fn listen_ports(text: &str) -> Vec<u16> {
    text.lines()
        .filter_map(|l| l.strip_prefix("Listen 127.0.0.1:"))
        .filter_map(|l| l.split(' ').next()?.parse().ok())
        .collect()
}

/// The HTTP and HTTPS port `domain` has now, so that a second `up` keeps them.
pub fn ports_of(home: &Path, domain: &str) -> Vec<u16> {
    fs::read_to_string(backend_file(home, domain))
        .map(|t| listen_ports(&t))
        .unwrap_or_default()
}

/// Brings Apache in line with its configs: stopped when it has no site, else reloaded.
pub fn settle_apache(home: &Path, sup: &Supervisor) -> Result<bool> {
    let Some(svc) = sup.running(Server::Apache.name())? else {
        return Ok(false);
    };
    if confs(Server::Apache, home).is_empty() {
        Server::Apache.stop(home, sup, &svc)?;
        return Ok(true);
    }
    Server::Apache.reload(home, &svc)?;
    Ok(false)
}

/// An Apache started by an earlier LitEnv holds port 80 itself (its main config listens). It is
/// stopped, and its sites have to be brought up again.
pub fn retire_front_apache(home: &Path, sup: &Supervisor) -> Result<bool> {
    let Some(svc) = sup.running(Server::Apache.name())? else {
        return Ok(false);
    };
    let conf = Server::Apache.prefix(home).join("httpd.conf");
    if !fs::read_to_string(conf).is_ok_and(|t| !listen_ports(&t).is_empty()) {
        return Ok(false);
    }
    Server::Apache.stop(home, sup, &svc)?;
    for file in confs(Server::Apache, home) {
        let _ = fs::remove_file(file);
    }
    Ok(true)
}

// ---------- Apache config ----------

/// `check_value` for Apache: it expands `${NAME}` and `%{NAME}` even inside quotes.
fn value(what: &str, p: &Path) -> Result<String> {
    let v = fwd(p);
    if v.chars()
        .any(|c| matches!(c, '"' | '$' | '%' | '<' | '>' | '\n' | '\r' | '\0'))
    {
        bail!(
            "{what} '{v}' contains a character that is not allowed in an Apache config (one of \" $ % < > or a line break). Rename the folder"
        );
    }
    Ok(v)
}

fn main_conf(apache_dir: &Path, home: &Path) -> Result<String> {
    let root = value("Apache folder", &apache_dir.join("Apache24"))?;
    let prefix = value("LitEnv home", &Server::Apache.prefix(home))?;
    let logs = value("LitEnv home", &home.join("logs"))?;
    Ok(CONF
        .replace("@ROOT@", &root)
        .replace("@LOGS@", &logs)
        .replace("@PREFIX@", &prefix))
}

const CONF: &str = r#"# Generated by litenv. Edits are overwritten the next time `litenv up` runs.
ServerRoot "@ROOT@"
PidFile "@PREFIX@/httpd.pid"
ServerName localhost
ServerTokens Prod
ErrorLog "@LOGS@/apache-error.log"
LogLevel warn
ThreadsPerChild 64
AcceptFilter http none
AcceptFilter https none
EnableSendfile Off
EnableMMAP Off
# No limit here: PHP's post_max_size and upload_max_filesize decide, and a project can raise them.
LimitRequestBody 0

LoadModule authz_core_module modules/mod_authz_core.so
LoadModule authz_host_module modules/mod_authz_host.so
LoadModule access_compat_module modules/mod_access_compat.so
LoadModule auth_basic_module modules/mod_auth_basic.so
LoadModule authn_core_module modules/mod_authn_core.so
LoadModule authn_file_module modules/mod_authn_file.so
LoadModule authz_user_module modules/mod_authz_user.so
LoadModule dir_module modules/mod_dir.so
LoadModule mime_module modules/mod_mime.so
LoadModule autoindex_module modules/mod_autoindex.so
LoadModule negotiation_module modules/mod_negotiation.so
LoadModule log_config_module modules/mod_log_config.so
LoadModule env_module modules/mod_env.so
LoadModule setenvif_module modules/mod_setenvif.so
LoadModule headers_module modules/mod_headers.so
LoadModule expires_module modules/mod_expires.so
LoadModule deflate_module modules/mod_deflate.so
LoadModule filter_module modules/mod_filter.so
LoadModule rewrite_module modules/mod_rewrite.so
LoadModule alias_module modules/mod_alias.so
LoadModule proxy_module modules/mod_proxy.so
LoadModule proxy_http_module modules/mod_proxy_http.so
LoadModule proxy_fcgi_module modules/mod_proxy_fcgi.so
LoadModule proxy_balancer_module modules/mod_proxy_balancer.so
LoadModule lbmethod_bybusyness_module modules/mod_lbmethod_bybusyness.so
LoadModule slotmem_shm_module modules/mod_slotmem_shm.so
LoadModule ssl_module modules/mod_ssl.so
LoadModule socache_shmcb_module modules/mod_socache_shmcb.so
LoadModule http2_module modules/mod_http2.so

TypesConfig conf/mime.types
CustomLog "@LOGS@/apache-access.log" "%h %l %u %t \"%r\" %>s %b"
SSLSessionCache "shmcb:@PREFIX@/ssl_cache(512000)"

<Directory />
    AllowOverride None
    Require all denied
</Directory>

# Each site listens on its own ports, so that none can be reached by another's name.
IncludeOptional "@PREFIX@/sites/*.conf"
"#;

/// The config of one site: its ports, and a virtual host on each.
pub fn apache_vhost(site: &Site, home: &Path) -> Result<String> {
    crate::config::check_domain(site.domain)?;
    if site.php_ports.is_empty() {
        bail!("a site needs at least one php-cgi port");
    }
    let root = value("web root", site.docroot)?;
    value("project folder", site.project)?;
    let ping = value("LitEnv home", &Server::ping_file(home, site.domain))?;
    let ping_dir = value("LitEnv home", &Server::Apache.prefix(home).join("ping"))?;
    let members: String = site
        .php_ports
        .iter()
        .map(|p| format!("    BalancerMember \"fcgi://127.0.0.1:{p}\" max=1\n"))
        .collect();
    // `scheme` is what a program behind the proxy is told the visitor used.
    let body = |scheme: &str| {
        let template = if site.app.is_some() {
            APP_BODY
        } else {
            SITE_BODY
        };
        let address = site.app.map(|a| a.to_string()).unwrap_or_default();
        template
            .replace("@SCHEME@", scheme)
            .replace("@ADDRESS@", &address)
            .replace("@DOMAIN@", site.domain)
            .replace("@ROOT@", &root)
            .replace("@PINGDIR@", &ping_dir)
            .replace("@PING@", &ping)
    };
    let https = match site.tls {
        None => String::new(),
        Some((port, leaf)) => format!(
            "Listen 127.0.0.1:{port} https\n<VirtualHost 127.0.0.1:{port}>\n{body}    SSLEngine on\n    SSLCertificateFile \"{}\"\n    SSLCertificateKeyFile \"{}\"\n    Protocols h2 http/1.1\n    SetEnv HTTPS on\n</VirtualHost>\n",
            value("certificate", &leaf.cert)?,
            value("certificate key", &leaf.key)?,
            body = body("https"),
        ),
    };
    let members = if site.app.is_some() {
        String::new()
    } else {
        format!(
            "<Proxy \"balancer://litenv-{}\">\n{members}    ProxySet lbmethod=bybusyness\n</Proxy>\n",
            site.domain
        )
    };
    Ok(format!(
        "# Generated by litenv for {domain}\n{project}\n{members}Listen 127.0.0.1:{listen} http\n<VirtualHost 127.0.0.1:{listen}>\n{body}    # nginx says so for a shared site that has no certificate of its own.\n    SetEnvIf X-Forwarded-Proto https HTTPS=on\n</VirtualHost>\n{https}",
        domain = site.domain,
        project = webconf::project_line(site.project),
        listen = site.listen_port,
        body = body("http"),
    ))
}

const APP_BODY: &str = r#"    ServerName @DOMAIN@
    # `litenv up` polls this to know the new config is live.
    Alias /__litenv/ping "@PING@"
    <Directory "@PINGDIR@">
        AllowOverride None
        Require all granted
        ForceType text/plain
    </Directory>
    ProxyPreserveHost On
    ProxyTimeout 3600
    RequestHeader set X-Forwarded-Proto "@SCHEME@"
    ProxyPass /__litenv/ping !
    ProxyPass / http://@ADDRESS@/ upgrade=websocket retry=0
    ProxyPassReverse / http://@ADDRESS@/
"#;

const SITE_BODY: &str = r#"    ServerName @DOMAIN@
    DocumentRoot "@ROOT@"
    # `litenv up` polls this to know the new config is live.
    Alias /__litenv/ping "@PING@"
    <Directory "@PINGDIR@">
        AllowOverride None
        Require all granted
        ForceType text/plain
    </Directory>
    ProxyFCGIBackendType GENERIC
    # Apache sends /C:/... as the script, and a PATH_TRANSLATED that php-cgi would run instead.
    ProxyFCGISetEnvIf "reqenv('SCRIPT_FILENAME') =~ m#^/([A-Za-z]:/.+)$#" SCRIPT_FILENAME "$1"
    ProxyFCGISetEnvIf "true" !PATH_TRANSLATED
    ProxyTimeout 3600
    <Directory "@ROOT@">
        AllowOverride All
        CGIPassAuth On
        Options FollowSymLinks
        Require all granted
        DirectoryIndex index.php index.html
    </Directory>
    <FilesMatch "\.php$">
        <If "-f %{REQUEST_FILENAME}">
            SetHandler "proxy:balancer://litenv-@DOMAIN@/"
        </If>
    </FilesMatch>
    <LocationMatch "/\.(?!well-known(/|$))">
        Require all denied
    </LocationMatch>
    <FilesMatch "(?i)^litenv\.toml$">
        Require all denied
    </FilesMatch>
"#;

fn write_apache(home: &Path, apache_dir: &Path, site: &Site) -> Result<PathBuf> {
    let server = Server::Apache;
    let prefix = server.prefix(home);
    for dir in ["sites", "ping", "empty"] {
        fs::create_dir_all(prefix.join(dir))?;
    }
    fs::create_dir_all(home.join("logs"))?;
    fs::write(prefix.join("httpd.conf"), main_conf(apache_dir, home)?)?;
    fs::write(
        Server::ping_file(home, site.domain),
        format!(
            "litenv-site {} {}",
            site.domain,
            webconf::stamp(site.php_ports)
        ),
    )?;
    let vhost = server.sites(home).join(site.file_name());
    fs::write(&vhost, apache_vhost(site, home)?)?;
    Ok(vhost)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site<'a>(root: &'a Path) -> Site<'a> {
        Site {
            domain: "a.test",
            project: Path::new("D:/a"),
            docroot: root,
            php_ports: &[9000, 9001],
            listen_port: 80,
            nginx_dir: Path::new("C:/unused"),
            tls: None,
            app: None,
            backend: None,
        }
    }

    #[test]
    fn an_apache_site_has_its_pool_and_its_guards() {
        let home = Path::new("C:/h");
        let v = apache_vhost(&site(Path::new("D:/a/public")), home).unwrap();
        assert!(v.contains("# project: D:/a"), "{v}");
        assert!(v.contains("BalancerMember \"fcgi://127.0.0.1:9001\" max=1"));
        assert!(v.contains("SetHandler \"proxy:balancer://litenv-a.test/\""));
        assert!(v.contains("AllowOverride All") && v.contains("litenv\\.toml"));
        assert!(!v.contains("SSLEngine"));
        assert!(apache_vhost(&site(Path::new("D:/a/${HOME}")), home).is_err());
    }

    #[test]
    fn only_a_site_listens_and_its_ports_can_be_read_back() {
        let c = main_conf(Path::new("C:/apache"), Path::new("C:/h")).unwrap();
        assert!(listen_ports(&c).is_empty() && !c.contains('@'), "{c}");
        let v = apache_vhost(&site(Path::new("D:/a/public")), Path::new("C:/h")).unwrap();
        assert_eq!(listen_ports(&v), [80]);
    }

    #[test]
    fn server_names() {
        for s in Server::ALL {
            assert_eq!(Server::from_name(s.name()).unwrap(), s);
        }
        assert!(Server::from_name("caddy").is_err());
    }
}
