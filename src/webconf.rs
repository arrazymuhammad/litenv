//! Generated configuration for the web stack: `php.ini`, the shared `nginx.conf`, and one vhost per project.
//! Everything here is rebuilt by `litenv up`, so nothing generated is meant to be edited by hand.
//!
//! Values that end up inside a config file come from `litenv.toml` or from the filesystem, so they are
//! checked first (`docroot`, `Site::vhost`): a stray quote or `$` must not be able to change what nginx does.

use anyhow::{Context, Result, bail};
use sha2::Digest;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Extensions we enable when the PHP build ships them as `ext/php_<name>.dll`.
/// Laravel's required ones that are NOT compiled in (verified on the PHP 8.3.38 NTS zip): curl, fileinfo,
/// mbstring, openssl. The rest are the database drivers and common extras.
pub const WANTED_EXTENSIONS: &[&str] = &[
    "curl",
    "exif",
    "fileinfo",
    "gd",
    "intl",
    "mbstring",
    "mysqli",
    "openssl",
    "pdo_mysql",
    "pdo_pgsql",
    "pdo_sqlite",
    "pgsql",
    "sockets",
    "sodium",
    "sqlite3",
    "zip",
];

/// Path as nginx and php want it on Windows: forward slashes, no `\\?\` prefix.
pub fn fwd(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.replace('\\', "/")
}

/// Characters that could change the meaning of a quoted value in an nginx or php.ini file.
fn check_value(what: &str, v: &str) -> Result<()> {
    if v.chars()
        .any(|c| matches!(c, '"' | '$' | '\n' | '\r' | '\0' | ';' | '{' | '}'))
    {
        bail!(
            "{what} '{v}' contains a character that is not allowed in generated config (one of \" $ ; {{ }} or a line break). Rename the folder"
        );
    }
    Ok(())
}

// ---------- the PHP program ----------

const VC_FIX: &str = "install Microsoft's Visual C++ runtime (x64) from https://aka.ms/vc14/vc_redist.x64.exe, then try again";

/// Why this PHP cannot run on this PC, if it cannot. The PHP builds for Windows need Microsoft's Visual C++
/// runtime, which a fresh Windows may not have. `system32` is looked at first: starting a program that
/// misses a DLL makes Windows show a dialog, and we would wait for someone to close it.
pub fn php_problem(php_dir: &Path, system32: &Path) -> Option<String> {
    // A distribution's package brings what it needs.
    if !cfg!(windows) {
        return None;
    }
    let dll = "vcruntime140.dll";
    if !system32.join(dll).is_file() && !php_dir.join(dll).is_file() {
        return Some(format!(
            "PHP needs {dll}, which is not on this PC; {VC_FIX}"
        ));
    }
    match Command::new(php_dir.join("php.exe"))
        .args(["-n", "-v"])
        .output()
    {
        Ok(out) if out.status.success() => None,
        // An old runtime is one reason, and PHP says so itself.
        Ok(out) => Some(format!(
            "php.exe does not run ({}) {}{}; {VC_FIX}",
            out.status,
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Some(format!("php.exe does not start: {e}")),
    }
}

// ---------- php.ini ----------

/// Extensions from `WANTED_EXTENSIONS` that this PHP actually ships.
pub fn available_extensions(php_dir: &Path) -> Vec<&'static str> {
    WANTED_EXTENSIONS
        .iter()
        .copied()
        .filter(|e| php_dir.join("ext").join(format!("php_{e}.dll")).is_file())
        .collect()
}

/// Where the CA bundle lives. cURL and OpenSSL in the PHP zip have no CA store, so every
/// HTTPS call from PHP fails with "unable to get local issuer certificate" without this.
pub fn ca_bundle_path(home: &Path) -> PathBuf {
    home.join("conf").join("cacert.pem")
}

const CA_URL: &str = "https://curl.se/ca/cacert.pem";
const CA_SHA_URL: &str = "https://curl.se/ca/cacert.pem.sha256";

/// First field of a `sha256sum`-style line, lowercased, only if it is 64 hex digits.
fn parse_sha256_line(text: &str) -> Result<String> {
    let h = text.split_whitespace().next().unwrap_or("").to_lowercase();
    if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(h)
    } else {
        bail!("the published checksum is not a SHA-256 hash")
    }
}

/// Make sure the Mozilla CA bundle (as published by curl.se) is on disk. Verified against the
/// `.sha256` file curl.se publishes next to it; a bad download is never written to its final path.
/// Returns the path and the bytes downloaded (0 if it was already there).
pub fn ensure_ca_bundle(home: &Path) -> Result<(PathBuf, u64)> {
    let path = ca_bundle_path(home);
    if path.is_file() {
        return Ok((path, 0));
    }
    let client = crate::registry::client()?;
    let sha = client
        .get(CA_SHA_URL)
        .send()?
        .error_for_status()?
        .text()
        .context("reading the CA checksum")?;
    let want = parse_sha256_line(&sha)?;
    let body = client
        .get(CA_URL)
        .send()?
        .error_for_status()?
        .bytes()
        .context("downloading the CA bundle")?;
    let got = crate::install::hex(&sha2::Sha256::digest(&body));
    if got != want {
        bail!("CA bundle checksum mismatch: expected {want}, got {got}");
    }
    let dir = path.parent().context("CA bundle path")?;
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("pem.part");
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &path)?;
    Ok((path, body.len() as u64))
}

pub fn php_ini(php_dir: &Path, extensions: &[&str], ca: Option<&Path>) -> Result<String> {
    let dir = fwd(php_dir);
    check_value("PHP folder", &dir)?;
    let mut s = String::new();
    s.push_str(
        "; Generated by litenv. Edits are overwritten the next time `litenv up` runs.\n[PHP]\n",
    );
    // PHP cannot load DLLs from a full path that is not ASCII. A relative one is looked up next to
    // php.exe first, but then also in the current folder, so it is only used when needed.
    let ext = if dir.is_ascii() {
        format!("{dir}/ext")
    } else {
        "ext".into()
    };
    // A distribution's PHP knows its own folder, and loads extensions from its conf.d.
    if cfg!(windows) {
        s.push_str(&format!("extension_dir = \"{ext}\"\n"));
    }
    s.push_str(
        "memory_limit = 512M\nmax_execution_time = 120\nerror_reporting = E_ALL\n\
display_errors = On\nlog_errors = On\npost_max_size = 64M\nupload_max_filesize = 64M\n\
date.timezone = UTC\ndefault_charset = \"UTF-8\"\ncgi.fix_pathinfo = 0\n\n",
    );
    for e in extensions {
        s.push_str(&format!("extension={e}\n"));
    }
    if let Some(ca) = ca {
        let ca = fwd(ca);
        check_value("CA bundle", &ca)?;
        s.push_str(&format!(
            "\n[curl]\ncurl.cainfo = \"{ca}\"\n[openssl]\nopenssl.cafile = \"{ca}\"\n"
        ));
    }
    Ok(s)
}

// ---------- nginx ----------

/// Folder nginx uses as its prefix: holds the generated conf, `sites/`, the pid file and temp dirs.
pub fn nginx_prefix(home: &Path) -> PathBuf {
    home.join("run").join("nginx")
}

/// `https`: the port, if any site is served over HTTPS.
pub fn nginx_conf(nginx_dir: &Path, home: &Path, http: u16, https: Option<u16>) -> Result<String> {
    let (nd, prefix, logs) = (
        fwd(nginx_dir),
        fwd(&nginx_prefix(home)),
        fwd(&home.join("logs")),
    );
    for (w, v) in [("nginx folder", &nd), ("LitEnv home", &prefix)] {
        check_value(w, v)?;
    }
    let https = https.map_or(String::new(), |p| {
        NGINX_CONF_HTTPS.replace("@PORT@", &p.to_string())
    });
    Ok(NGINX_CONF
        .replace("@HTTP@", &http.to_string())
        .replace("@HTTPS@", &https)
        .replace("@LOGS@", &logs)
        .replace("@PREFIX@", &prefix)
        .replace("@NGINX@", &nd)
        .replace("@TOP@", NGINX_TOP)
        .replace("@TEMP@", &nginx_temp(&prefix)))
}

/// nginx outside Windows moves itself to the background unless told not to, and we would lose it.
const NGINX_TOP: &str = if cfg!(windows) { "" } else { "daemon off;\n" };

/// A distribution's nginx keeps its temporary files under /var/lib, where a user may not write.
fn nginx_temp(prefix: &str) -> String {
    if cfg!(windows) {
        return String::new();
    }
    ["client_body", "proxy", "fastcgi", "uwsgi", "scgi"]
        .iter()
        .map(|kind| format!("    {kind}_temp_path \"{prefix}/temp-{kind}\";\n"))
        .collect()
}

const NGINX_CONF: &str = r#"# Generated by litenv. Edits are overwritten the next time `litenv up` runs.
@TOP@worker_processes 1;
error_log "@LOGS@/nginx-error.log";
pid "@PREFIX@/nginx.pid";

events {
    worker_connections 1024;
}

http {
    include "@NGINX@/conf/mime.types";
    default_type application/octet-stream;
@TEMP@    access_log "@LOGS@/nginx-access.log";
    sendfile off;
    # No limit here: PHP's post_max_size and upload_max_filesize decide, and a project can raise them.
    client_max_body_size 0;
    # Keeps WebSocket upgrades working for sites that are passed on to a program.
    map $http_upgrade $litenv_connection {
        default upgrade;
        "" close;
    }
    # A shared site has a long public name, more than the default hash bucket holds.
    server_names_hash_bucket_size 128;

    # A domain that is not up. Without this, nginx answers it with the first site it finds.
    server {
        listen 127.0.0.1:@HTTP@ default_server;
        default_type text/plain;
        return 404 "No running LitEnv site for $host. Start it with: litenv up\n";
    }
@HTTPS@
    include "@PREFIX@/sites/*.conf";
}
"#;

/// The same for HTTPS. There is no certificate for an unknown name, so the connection is refused.
const NGINX_CONF_HTTPS: &str = r#"
    server {
        listen 127.0.0.1:@PORT@ ssl default_server;
        ssl_reject_handshake on;
    }
"#;

/// Names a pool in the ping answer, so `up` can tell the new config from the one still being replaced.
pub fn stamp(ports: &[u16]) -> String {
    ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

const PROJECT_MARK: &str = "# project: ";

/// The vhost line that says which project folder a site belongs to.
pub fn project_line(dir: &Path) -> String {
    format!("{PROJECT_MARK}{}", fwd(dir))
}

/// The project folder a generated vhost belongs to.
pub fn project_of(vhost: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(vhost).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix(PROJECT_MARK))
        .map(PathBuf::from)
}

pub struct Site<'a> {
    pub domain: &'a str,
    /// The folder with litenv.toml.
    pub project: &'a Path,
    pub docroot: &'a Path,
    /// One php-cgi per port. php-cgi on Windows serves one request at a time (measured: two parallel
    /// 2-second requests took 4.0 s against one process), so a pool is spread over these ports.
    pub php_ports: &'a [u16],
    pub listen_port: u16,
    pub nginx_dir: &'a Path,
    /// Also serve HTTPS: port and certificate.
    pub tls: Option<(u16, &'a crate::tls::Leaf)>,
    /// A program with its own port instead of PHP; `php_ports` then holds that port, for the stamp.
    pub app: Option<std::net::SocketAddr>,
    /// Apache serves this site: nginx passes it on to these HTTP and HTTPS ports of 127.0.0.1.
    pub backend: Option<(u16, u16)>,
}

impl Site<'_> {
    /// File name of the vhost inside `sites/`. The domain is already restricted to letters, digits, `-` and `.`.
    pub fn file_name(&self) -> String {
        format!("{}.conf", self.domain)
    }

    pub fn vhost(&self) -> Result<String> {
        crate::config::check_domain(self.domain)?;
        if self.php_ports.is_empty() {
            bail!("a site needs at least one php-cgi port");
        }
        // The domain as it is: replacing '.' and '-' would give a-b.test and a.b.test the same name,
        // and nginx rejects the whole config over a duplicate.
        let upstream = format!("litenv_{}", self.domain);
        let servers: String = self
            .php_ports
            .iter()
            .map(|p| format!("    server 127.0.0.1:{p};\n"))
            .collect();
        let (root, nd) = (fwd(self.docroot), fwd(self.nginx_dir));
        check_value("web root", &root)?;
        check_value("project folder", &fwd(self.project))?;
        check_value("nginx folder", &nd)?;
        if let Some(ports) = self.backend {
            return self.backend_vhost(ports);
        }
        let tls = match self.tls {
            None => String::new(),
            Some((port, leaf)) => {
                let (cert, key) = (fwd(&leaf.cert), fwd(&leaf.key));
                check_value("certificate", &cert)?;
                check_value("certificate key", &key)?;
                tls_lines(self.nginx_dir, port, &cert, &key)
            }
        };
        let template = if self.app.is_some() { APP_VHOST } else { VHOST };
        let address = self.app.map(|a| a.to_string()).unwrap_or_default();
        Ok(template
            .replace("@ADDRESS@", &address)
            .replace("@PROJECT@", &project_line(self.project))
            .replace("@TLS@", &tls)
            .replace("@STAMP@", &stamp(self.php_ports))
            .replace("@DOMAIN@", self.domain)
            .replace("@UPSTREAM@", &upstream)
            .replace("@SERVERS@", &servers)
            .replace("@LISTEN@", &self.listen_port.to_string())
            .replace("@ROOT@", &root)
            .replace("@NGINX@", &nd))
    }
}

impl Site<'_> {
    /// One server block per scheme, each passing on to Apache's port of the same scheme, so that
    /// `.htaccess` rules that look at `%{HTTPS}` see the truth.
    fn backend_vhost(&self, (http, https): (u16, u16)) -> Result<String> {
        let block = |listen: &str, scheme: &str, port: u16| {
            BACKEND_BLOCK
                .replace("@LISTEN@", listen)
                .replace("@DOMAIN@", self.domain)
                .replace("@SCHEME@", scheme)
                .replace("@PORT@", &port.to_string())
        };
        let mut out = format!(
            "# Generated by litenv for {}\n{}\n{}",
            self.domain,
            project_line(self.project),
            block(
                &format!("    listen 127.0.0.1:{};\n", self.listen_port),
                "http",
                http
            )
        );
        if let Some((port, leaf)) = self.tls {
            let (cert, key) = (fwd(&leaf.cert), fwd(&leaf.key));
            check_value("certificate", &cert)?;
            check_value("certificate key", &key)?;
            out.push_str(&block(
                &tls_lines(self.nginx_dir, port, &cert, &key),
                "https",
                https,
            ));
        }
        Ok(out)
    }
}

fn tls_lines(nginx_dir: &Path, port: u16, cert: &str, key: &str) -> String {
    format!(
        "{}    ssl_protocols TLSv1.2 TLSv1.3;\n    ssl_certificate \"{cert}\";\n    ssl_certificate_key \"{key}\";\n",
        https_listen(nginx_dir, port)
    )
}

/// `up` polls `/__litenv/ping` through nginx, so Apache answers it and both are known to be live.
const BACKEND_BLOCK: &str = r#"
server {
@LISTEN@    server_name @DOMAIN@;

    location / {
        proxy_pass @SCHEME@://127.0.0.1:@PORT@;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffer_size 64k;
        proxy_buffers 8 64k;
        proxy_read_timeout 1h;
    }
}
"#;

/// A site that is a program of its own: everything is passed on, WebSockets too (hot reload).
const APP_VHOST: &str = r#"# Generated by litenv for @DOMAIN@
@PROJECT@
server {
    listen 127.0.0.1:@LISTEN@;
@TLS@    server_name @DOMAIN@;

    location = /__litenv/ping {
        access_log off;
        default_type text/plain;
        return 200 "litenv-site @DOMAIN@ @STAMP@";
    }

    location / {
        proxy_pass http://@ADDRESS@;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $litenv_connection;
        proxy_buffer_size 64k;
        proxy_buffers 8 64k;
        proxy_read_timeout 1h;
    }
}
"#;

const VHOST: &str = r#"# Generated by litenv for @DOMAIN@
@PROJECT@
upstream @UPSTREAM@ {
    least_conn;
@SERVERS@}

server {
    listen 127.0.0.1:@LISTEN@;
@TLS@    server_name @DOMAIN@;
    root "@ROOT@";
    index index.php index.html;

    # `litenv up` polls this to know the new config is live (nginx -s reload returns before that).
    location = /__litenv/ping {
        access_log off;
        default_type text/plain;
        return 200 "litenv-site @DOMAIN@ @STAMP@";
    }

    location / {
        try_files $uri $uri/ /index.php?$query_string;
    }

    location ~ \.php$ {
        include "@NGINX@/conf/fastcgi_params";
        fastcgi_param SCRIPT_FILENAME $realpath_root$fastcgi_script_name;
        fastcgi_pass @UPSTREAM@;
        # Room for large headers (cookies, debug bars); the default of one page answers them with a 502.
        fastcgi_buffer_size 64k;
        fastcgi_buffers 8 64k;
        # PHP's max_execution_time ends a slow script. This only has to outlast it, and a debugger.
        fastcgi_read_timeout 1h;
    }

    location ~ /\.(?!well-known) {
        deny all;
    }

    # A project served from its own folder would hand out its LitEnv settings.
    location ~* /litenv\.toml$ {
        deny all;
    }
}
"#;

/// The folder nginx serves: `<project>/<root>`. `root` must be a relative path that stays inside the project,
/// also when a symlink or junction points elsewhere.
pub fn docroot(project_dir: &Path, root: &str) -> Result<PathBuf> {
    let rel = Path::new(root);
    if root.is_empty()
        || rel.is_absolute()
        || rel.has_root()
        || rel
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!(
            "root '{root}' in litenv.toml must be a folder inside the project (like \"public\"), with no drive, leading slash or `..`"
        );
    }
    let path = project_dir.join(rel);
    if let (Ok(p), Ok(base)) = (path.canonicalize(), project_dir.canonicalize())
        && !p.starts_with(&base)
    {
        bail!(
            "root '{root}' resolves to {} which is outside the project; refusing",
            p.display()
        );
    }
    Ok(path)
}

/// `http2 on;` appeared in nginx 1.25.1. A distribution may ship an older one, which wants it on `listen`.
/// The folder of an installed tool is named after its version.
fn https_listen(nginx_dir: &Path, port: u16) -> String {
    let version = nginx_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let old = version.starts_with(|c: char| c.is_ascii_digit())
        && crate::registry::parse_ver(version) < crate::registry::parse_ver("1.25.1");
    if old {
        format!("    listen 127.0.0.1:{port} ssl http2;\n")
    } else {
        format!("    listen 127.0.0.1:{port} ssl;\n    http2 on;\n")
    }
}

/// The port the generated nginx.conf serves HTTPS on, if it does.
pub fn https_port(home: &Path) -> Option<u16> {
    let text = fs::read_to_string(nginx_prefix(home).join("nginx.conf")).ok()?;
    text.lines().find_map(|l| {
        l.trim()
            .strip_prefix("listen 127.0.0.1:")?
            .strip_suffix(" ssl default_server;")?
            .parse()
            .ok()
    })
}

/// Writes nginx.conf and the vhost, creating folders. Returns (nginx.conf, vhost) paths.
pub fn write_nginx(home: &Path, nginx_dir: &Path, site: &Site) -> Result<(PathBuf, PathBuf)> {
    let prefix = nginx_prefix(home);
    fs::create_dir_all(prefix.join("sites"))?;
    fs::create_dir_all(home.join("logs"))?;
    // nginx's built-in defaults: it creates `temp/client_body_temp` and friends but not `temp` itself, and it
    // opens `logs/error.log` under the prefix before the config is read. Without both folders `nginx -t` fails
    // (found by the end-to-end test against the real nginx 1.30.9).
    fs::create_dir_all(prefix.join("temp"))?;
    fs::create_dir_all(prefix.join("logs"))?;
    let conf = prefix.join("nginx.conf");
    // nginx may already hold the HTTPS port for another site when this one has none.
    let https = site.tls.map(|(port, _)| port).or_else(|| https_port(home));
    fs::write(&conf, nginx_conf(nginx_dir, home, site.listen_port, https)?)?;
    let vhost = prefix.join("sites").join(site.file_name());
    fs::write(&vhost, site.vhost()?)?;
    Ok((conf, vhost))
}

/// The `php.ini` lines for `[php] extensions` and `[php] ini`, appended so they win over the defaults.
/// Extensions must be DLLs this PHP ships; nothing here can point outside its `ext` folder.
pub fn project_ini(php_dir: &Path, cfg: &crate::config::PhpCfg) -> Result<String> {
    let mut s = String::new();
    #[cfg(windows)]
    let enabled = available_extensions(php_dir);
    #[cfg(unix)]
    let loaded = match cfg.extensions.is_empty() {
        true => Default::default(),
        false => crate::system_tools::php_modules(php_dir).unwrap_or_default(),
    };
    for name in &cfg.extensions {
        let plain = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        // A distribution's packages load their extensions from conf.d: nothing to write.
        #[cfg(unix)]
        {
            if !plain || !loaded.contains(name) {
                bail!(
                    "[php] extensions: this PHP does not load '{name}'. Fix: install its package (`apt search php-{name}`)"
                );
            }
        }
        #[cfg(windows)]
        {
            if !plain
                || !php_dir
                    .join("ext")
                    .join(format!("php_{name}.dll"))
                    .is_file()
            {
                bail!(
                    "[php] extensions: this PHP does not ship '{name}' (no ext/php_{name}.dll). See {}",
                    php_dir.join("ext").display()
                );
            }
            if enabled.contains(&name.as_str()) {
                continue;
            }
            let key = if name == "opcache" {
                "zend_extension"
            } else {
                "extension"
            };
            s.push_str(&format!("{key}={name}\n"));
        }
    }
    for (key, value) in &cfg.ini {
        let key_ok = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !key_ok || ["extension", "extension_dir", "zend_extension"].contains(&key.as_str()) {
            bail!("[php] ini: '{key}' cannot be set here (extensions go in `extensions`)");
        }
        let value = match value {
            toml::Value::String(v) => v.clone(),
            toml::Value::Integer(v) => v.to_string(),
            toml::Value::Float(v) => v.to_string(),
            toml::Value::Boolean(v) => if *v { "On" } else { "Off" }.to_string(),
            _ => bail!("[php] ini: '{key}' needs a text, number or true/false value"),
        };
        if value.chars().any(|c| c == ';' || c.is_control()) {
            bail!("[php] ini: the value of '{key}' may not contain ';' or line breaks");
        }
        s.push_str(&format!("{key} = {value}\n"));
    }
    Ok(s)
}

pub struct PhpIni {
    pub path: PathBuf,
    /// When the content last changed, in Unix seconds. Workers started before that are out of date.
    /// Taken from the file, because `litenv run` writes it too, between two `up`s.
    pub modified: u64,
}

/// Writes `conf/php/<version>/php.ini`, or `.../<domain>/php.ini` for a project with its own settings.
pub fn write_php_ini(
    home: &Path,
    php_dir: &Path,
    version: &str,
    project: Option<&crate::config::Project>,
) -> Result<PhpIni> {
    // With a LitEnv CA present, PHP also has to trust https://*.test.
    let ca = match crate::tls::php_ca_bundle(home)? {
        Some(p) => Some(p),
        None => Some(ca_bundle_path(home)).filter(|p| p.is_file()),
    };
    let mut ini = php_ini(php_dir, &available_extensions(php_dir), ca.as_deref())?;
    let mut dir = home.join("conf").join("php").join(version);
    if let Some(p) = project {
        crate::config::check_domain(&p.domain)?;
        dir.push(&p.domain);
        if let Some(cfg) = &p.php {
            ini.push_str("\n; from litenv.toml\n");
            ini.push_str(&project_ini(php_dir, cfg)?);
        }
    }
    fs::create_dir_all(&dir)?;
    let path = dir.join("php.ini");
    if fs::read_to_string(&path).map_or(true, |old| old != ini) {
        fs::write(&path, ini)?;
    }
    let modified = fs::metadata(&path)?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(PhpIni { path, modified })
}

/// Arguments for our config, for a process running in `nginx_prefix`. Relative on purpose: nginx cannot
/// read a path with other than plain ASCII letters (a Windows user called José) from its command line,
/// while the same path inside the config file works.
#[cfg(windows)]
pub const NGINX_ARGS: [&str; 4] = ["-p", ".", "-c", "nginx.conf"];
/// `-e`: the built-in error log is under /var/log, which a user cannot open.
#[cfg(not(windows))]
pub const NGINX_ARGS: [&str; 6] = ["-p", ".", "-c", "nginx.conf", "-e", "stderr"];

/// `nginx -p . -c nginx.conf`, in the right folder.
pub fn nginx_cmd(nginx_exe: &Path, home: &Path) -> Command {
    let mut c = Command::new(nginx_exe);
    c.args(NGINX_ARGS).current_dir(nginx_prefix(home));
    c
}

/// `nginx -t` on the generated config. Returns nginx's own message on failure.
pub fn nginx_test(nginx_exe: &Path, home: &Path) -> Result<()> {
    let out = nginx_cmd(nginx_exe, home)
        .arg("-t")
        .output()
        .with_context(|| format!("running {}", nginx_exe.display()))?;
    if out.status.success() {
        return Ok(());
    }
    // nginx writes its verdict to stderr
    bail!(
        "nginx rejected the generated config:\n{}",
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site<'a>(domain: &'a str, root: &'a Path, nd: &'a Path) -> Site<'a> {
        Site {
            domain,
            project: Path::new("D:/a"),
            docroot: root,
            php_ports: &[9000, 9001],
            listen_port: 80,
            nginx_dir: nd,
            tls: None,
            app: None,
            backend: None,
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_visual_cpp_runtime_is_named_before_php_is_started() {
        let (php, sys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let e = php_problem(php.path(), sys.path()).unwrap();
        assert!(e.contains("vcruntime140.dll") && e.contains("https://aka.ms/"));
        fs::write(sys.path().join("vcruntime140.dll"), "").unwrap();
        let e = php_problem(php.path(), sys.path()).unwrap();
        assert!(e.contains("does not start"), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn php_ini_points_at_the_ext_folder_and_lists_extensions() {
        let ini = php_ini(
            Path::new(r"C:\Users\K\.litenv\bin\php\8.3.38"),
            &["curl", "mbstring"],
            None,
        )
        .unwrap();
        assert!(ini.contains(r#"extension_dir = "C:/Users/K/.litenv/bin/php/8.3.38/ext""#));
        assert!(ini.contains("extension=curl\nextension=mbstring\n"));
        assert!(!ini.contains("extension=gd"));
        let ini = php_ini(Path::new(r"C:\Users\José\php"), &[], None).unwrap();
        assert!(ini.contains("extension_dir = \"ext\"\n"));
    }

    #[test]
    fn php_ini_sets_the_ca_bundle_for_curl_and_openssl() {
        let ini = php_ini(
            Path::new("C:/php"),
            &[],
            Some(Path::new(r"C:\Users\K\.litenv\conf\cacert.pem")),
        )
        .unwrap();
        assert!(ini.contains(r#"curl.cainfo = "C:/Users/K/.litenv/conf/cacert.pem""#));
        assert!(ini.contains(r#"openssl.cafile = "C:/Users/K/.litenv/conf/cacert.pem""#));
        assert!(
            !php_ini(Path::new("C:/php"), &[], None)
                .unwrap()
                .contains("cainfo")
        );
        assert!(php_ini(Path::new("C:/php"), &[], Some(Path::new("C:/a\"b.pem"))).is_err());
    }

    #[test]
    fn checksum_line_must_be_a_sha256() {
        let h = "e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12";
        assert_eq!(parse_sha256_line(&format!("{h}  cacert.pem\n")).unwrap(), h);
        assert!(parse_sha256_line("<html>blocked</html>").is_err());
        assert!(parse_sha256_line("").is_err());
    }

    /// Manual: downloads the real bundle. `LITENV_E2E_HOME=... cargo test ca_bundle -- --ignored`
    #[test]
    #[ignore]
    fn ca_bundle_downloads_and_verifies() {
        let home = PathBuf::from(std::env::var("LITENV_E2E_HOME").unwrap());
        let (p, n) = ensure_ca_bundle(&home).unwrap();
        println!("{} ({n} bytes)", p.display());
        assert!(fs::read_to_string(p).unwrap().contains("BEGIN CERTIFICATE"));
    }

    #[cfg(windows)]
    #[test]
    fn project_settings_are_checked_and_appended() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("ext")).unwrap();
        for f in ["php_curl.dll", "php_ldap.dll", "php_opcache.dll"] {
            fs::write(d.path().join("ext").join(f), "").unwrap();
        }
        let cfg = |toml: &str| toml::from_str::<crate::config::PhpCfg>(toml).unwrap();
        let out = project_ini(
            d.path(),
            &cfg("version='8'\nextensions=['curl','ldap','opcache']\nini={memory_limit='1G',display_errors=false}"),
        )
        .unwrap();
        // curl is on already, so it is not listed twice
        assert_eq!(
            out,
            "extension=ldap\nzend_extension=opcache\ndisplay_errors = Off\nmemory_limit = 1G\n"
        );
        for bad in [
            "extensions=['redis']",
            "extensions=['../x']",
            "ini={extension='x'}",
            "ini={a='1;b'}",
            "ini={a=\"1\\nextension=x\"}",
            "ini={\"a b\"=1}",
        ] {
            assert!(
                project_ini(d.path(), &cfg(&format!("version='8'\n{bad}"))).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn php_ini_keeps_its_time_until_the_settings_change() {
        let (home, php) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let write = |ini: &str| {
            let p = toml::from_str(&format!(
                "name='a'\ndomain='a.test'\n[php]\nversion='8'\n{ini}"
            ))
            .unwrap();
            write_php_ini(home.path(), php.path(), "8", Some(&p)).unwrap()
        };
        let first = write("");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(100);
        fs::File::options()
            .write(true)
            .open(&first.path)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let same = write("").modified;
        assert!(same < first.modified);
        assert!(write("ini={memory_limit='99M'}").modified > same);
    }

    #[test]
    fn only_shipped_extensions_are_enabled() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("ext")).unwrap();
        for f in ["php_curl.dll", "php_mbstring.dll", "php_zend_test.dll"] {
            fs::write(d.path().join("ext").join(f), "").unwrap();
        }
        assert_eq!(available_extensions(d.path()), ["curl", "mbstring"]);
    }

    #[test]
    fn vhost_routes_php_to_the_pool_and_everything_else_to_index() {
        let v = site(
            "app.test",
            Path::new(r"D:\www\app\public"),
            Path::new(r"C:\n\nginx"),
        )
        .vhost()
        .unwrap();
        assert!(v.contains("server_name app.test;"));
        assert!(v.contains(r#"return 200 "litenv-site app.test 9000,9001";"#));
        assert!(v.contains(r#"root "D:/www/app/public";"#));
        assert!(v.contains("listen 127.0.0.1:80;"));
        assert!(v.contains(
            "upstream litenv_app.test {\n    least_conn;\n    server 127.0.0.1:9000;\n    server 127.0.0.1:9001;\n}"
        ));
        assert!(v.contains("fastcgi_pass litenv_app.test;"));
        assert!(v.contains("try_files $uri $uri/ /index.php?$query_string;"));
        assert!(v.contains(r#"include "C:/n/nginx/conf/fastcgi_params";"#));
        // dotfiles other than .well-known are not served
        assert!(v.contains(r"location ~ /\.(?!well-known)"));
        assert!(v.contains(r"location ~* /litenv\.toml$"));
    }

    #[test]
    fn similar_domains_get_their_own_upstream() {
        let (root, nd) = (Path::new("D:/a/public"), Path::new("C:/n"));
        let name = |domain| {
            let v = site(domain, root, nd).vhost().unwrap();
            v.lines()
                .find(|l| l.starts_with("upstream"))
                .unwrap()
                .to_string()
        };
        assert_ne!(name("my-app.test"), name("my.app.test"));
    }

    #[test]
    fn vhost_adds_https_only_when_asked() {
        let (root, nd) = (Path::new("D:/a/public"), Path::new("C:/n"));
        assert!(!site("app.test", root, nd).vhost().unwrap().contains("ssl"));
        let leaf = crate::tls::Leaf {
            cert: PathBuf::from(r"C:\h\ca\sites\app.test.crt"),
            key: PathBuf::from(r"C:\h\ca\sites\app.test.key"),
        };
        let mut s = site("app.test", root, nd);
        s.tls = Some((443, &leaf));
        let v = s.vhost().unwrap();
        assert!(v.contains("listen 127.0.0.1:80;"));
        assert!(v.contains("listen 127.0.0.1:443 ssl;\n    http2 on;"));
        assert!(v.contains(r#"ssl_certificate "C:/h/ca/sites/app.test.crt";"#));
        assert!(v.contains(r#"ssl_certificate_key "C:/h/ca/sites/app.test.key";"#));
    }

    #[test]
    fn config_values_cannot_inject_directives() {
        let nd = Path::new(r"C:\n");
        for bad in [
            r#"D:\www\a"; root /etc; #"#,
            "D:\\www\\a$b",
            "D:\\www\\a;b",
            "D:\\www\\a{b",
        ] {
            assert!(
                site("app.test", Path::new(bad), nd).vhost().is_err(),
                "{bad}"
            );
        }
        // the domain is validated too, since it is written into server_name
        assert!(
            site("a.test; return 200", Path::new("D:/x"), nd)
                .vhost()
                .is_err()
        );
        assert!(site("evil.com", Path::new("D:/x"), nd).vhost().is_err());
        assert!(php_ini(Path::new("C:/a\"b"), &[], None).is_err());
    }

    #[test]
    fn an_older_nginx_gets_http2_on_its_listen_line() {
        let listen = |dir: &str| https_listen(Path::new(dir), 443);
        assert_eq!(
            listen("bin/nginx/1.22.1"),
            "    listen 127.0.0.1:443 ssl http2;\n"
        );
        for new in ["bin/nginx/1.25.1", "bin/nginx/1.30.9", "somewhere/nginx"] {
            assert!(listen(new).contains("http2 on;"), "{new}");
        }
    }

    #[test]
    fn docroot_stays_inside_the_project() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            docroot(d.path(), "public").unwrap(),
            d.path().join("public")
        );
        assert!(docroot(d.path(), "public/sub").is_ok());
        assert!(docroot(d.path(), ".").is_ok());
        // Drive and share paths only mean something to Windows; elsewhere they are odd folder names.
        let windows: &[&str] = if cfg!(windows) {
            &["C:\\Windows", "\\\\host\\share"]
        } else {
            &[]
        };
        for bad in ["", "..", "../x", "a/../../x", "/etc"]
            .iter()
            .chain(windows)
        {
            assert!(docroot(d.path(), bad).is_err(), "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn docroot_rejects_a_junction_that_leaves_the_project() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proj = d.path().join("proj");
        fs::create_dir_all(&proj).unwrap();
        // directory junctions need no admin rights, unlike symlinks
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(proj.join("public"))
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink failed");
        let e = docroot(&proj, "public").unwrap_err();
        assert!(format!("{e:#}").contains("outside the project"), "{e:#}");
    }

    #[test]
    fn nginx_conf_includes_the_sites_folder_and_logs() {
        let c = nginx_conf(
            Path::new(r"C:\n\nginx"),
            Path::new(r"C:\Users\K\.litenv"),
            80,
            None,
        )
        .unwrap();
        assert!(c.contains("listen 127.0.0.1:80 default_server;") && !c.contains("ssl"));
        assert!(c.contains(r#"include "C:/Users/K/.litenv/run/nginx/sites/*.conf";"#));
        assert!(c.contains(r#"pid "C:/Users/K/.litenv/run/nginx/nginx.pid";"#));
        assert!(c.contains(r#"error_log "C:/Users/K/.litenv/logs/nginx-error.log";"#));
        assert!(c.contains(r#"include "C:/n/nginx/conf/mime.types";"#));
    }

    #[test]
    fn writes_the_files_where_the_design_says() {
        let home = tempfile::tempdir().unwrap();
        let nd = Path::new("C:/n/nginx");
        let (conf, vhost) = write_nginx(
            home.path(),
            nd,
            &site("app.test", Path::new("D:/a/public"), nd),
        )
        .unwrap();
        assert_eq!(conf, home.path().join("run/nginx/nginx.conf"));
        assert_eq!(vhost, home.path().join("run/nginx/sites/app.test.conf"));
        assert_eq!(https_port(home.path()), None);
        let text = nginx_conf(nd, home.path(), 80, Some(443)).unwrap();
        fs::write(&conf, text).unwrap();
        assert_eq!(https_port(home.path()), Some(443));
        assert!(fs::read_to_string(vhost).unwrap().contains("app.test"));
    }

    // ---- manual end-to-end check with the real PHP and nginx ----
    // Needs `litenv install php 8.3` and `litenv install nginx` in the home named by LITENV_E2E_HOME:
    //   set LITENV_E2E_HOME=%TEMP%\litenv-test
    //   cargo test webconf::tests::e2e -- --ignored --nocapture
    #[test]
    #[ignore = "manual: needs real PHP and nginx installed, starts them on ports 8088/9101"]
    fn e2e_serves_php_and_handles_parallel_requests() {
        use crate::proc::{Supervisor, wait_port};
        use std::time::{Duration, Instant};
        const PORTS: [u16; 4] = [9101, 9102, 9103, 9104];
        let bins = PathBuf::from(std::env::var("LITENV_E2E_HOME").expect("set LITENV_E2E_HOME"))
            .join("bin");
        let php_dir = bins.join("php").join("8.3.38");
        let nginx_dir = bins.join("nginx").join("1.30.9");
        // a user name that is not ASCII
        let home = tempfile::Builder::new().prefix("José-").tempdir().unwrap();
        let proj = tempfile::Builder::new().prefix("proyé-").tempdir().unwrap();
        fs::create_dir_all(proj.path().join("public")).unwrap();
        fs::write(
            proj.path().join("public/index.php"),
            "<?php echo 'hello ', PHP_VERSION, ' ', implode(',', array_map('extension_loaded', ['curl','mbstring','openssl','fileinfo','pdo_mysql'])), ' ', $_SERVER['HTTP_HOST'];",
        )
        .unwrap();
        fs::write(
            proj.path().join("public/slow.php"),
            "<?php sleep(2); echo 'slow';",
        )
        .unwrap();
        fs::write(
            proj.path().join("public/big.php"),
            "<?php header('X-Big: ' . str_repeat('a', 12000)); echo 'big';",
        )
        .unwrap();
        fs::write(proj.path().join(".env"), "SECRET=1").unwrap();
        fs::write(proj.path().join("public/.env"), "SECRET=1").unwrap();

        // HTTPS with a throwaway CA; it is never added to the Windows trust store.
        fs::create_dir_all(home.path().join("conf")).unwrap();
        fs::copy(
            ca_bundle_path(&bins.join("..")),
            ca_bundle_path(home.path()),
        )
        .unwrap();
        let ca = crate::tls::ensure_ca(home.path()).unwrap();
        let ca_file = ca.cert_path.clone();
        let leaf = crate::tls::issue(home.path(), ca, "app.test").unwrap();
        fs::write(
            proj.path().join("public/call.php"),
            "<?php $c = curl_init('https://app.test:8443/'); curl_setopt_array($c, [CURLOPT_RESOLVE => ['app.test:8443:127.0.0.1'], CURLOPT_RETURNTRANSFER => true]); $r = curl_exec($c); echo $r === false ? curl_error($c) : $r;",
        )
        .unwrap();
        let ini = write_php_ini(home.path(), &php_dir, "8.3.38", None)
            .unwrap()
            .path;
        let root = docroot(proj.path(), "public").unwrap();
        let st = Site {
            domain: "app.test",
            project: proj.path(),
            docroot: &root,
            php_ports: &PORTS,
            listen_port: 8088,
            nginx_dir: &nginx_dir,
            tls: Some((8443, &leaf)),
            app: None,
            backend: None,
        };
        write_nginx(home.path(), &nginx_dir, &st).unwrap();
        nginx_test(&nginx_dir.join("nginx.exe"), home.path()).unwrap();

        let sv = Supervisor::new(home.path());
        for port in PORTS {
            let php_args = vec![
                "-b".into(),
                format!("127.0.0.1:{port}"),
                "-c".into(),
                ini.to_string_lossy().into_owned(),
            ];
            sv.start(
                &format!("php-e2e-{port}"),
                &php_dir.join("php-cgi.exe"),
                &php_args,
                proj.path(),
                Some(port),
            )
            .unwrap();
        }
        let prefix = nginx_prefix(home.path());
        sv.start(
            "nginx-e2e",
            &nginx_dir.join("nginx.exe"),
            &NGINX_ARGS.map(String::from),
            &prefix,
            Some(8088),
        )
        .unwrap();
        let up = PORTS.iter().all(|p| wait_port(*p, Duration::from_secs(10)))
            && wait_port(8088, Duration::from_secs(10));

        let result = std::panic::catch_unwind(|| {
            assert!(up, "services did not open their ports");
            let c = crate::registry::client().unwrap();
            let get = |path: &str| {
                c.get(format!("http://127.0.0.1:8088{path}"))
                    .header("Host", "app.test")
                    .send()
                    .unwrap()
            };
            let r = get("/");
            assert_eq!(r.status(), 200);
            let body = r.text().unwrap();
            println!("index body: {body}");
            assert!(
                body.starts_with("hello 8.3.38 1,1,1,1,1 app.test"),
                "{body}"
            );
            // HTTPS: Windows curl accepts the leaf under our CA, and PHP does too through its bundle
            let out = Command::new("C:/Windows/System32/curl.exe")
                .args(["-sS", "--ssl-revoke-best-effort", "--cacert"])
                .arg(&ca_file)
                .args(["--resolve", "app.test:8443:127.0.0.1"])
                .args(["-w", " http/%{http_version}", "https://app.test:8443/"])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            println!("curl https: {text}{}", String::from_utf8_lossy(&out.stderr));
            assert!(text.starts_with("hello 8.3.38"), "{text}");
            let from_php = get("/call.php").text().unwrap();
            println!("php https: {from_php}");
            assert!(from_php.starts_with("hello 8.3.38"), "{from_php}");
            // front-controller fallback: an unknown path reaches index.php
            assert!(get("/no/such/route").text().unwrap().starts_with("hello"));
            assert_eq!(get("/.env").status(), 403, "dotfiles must not be served");
            let other = c
                .get("http://127.0.0.1:8088/")
                .header("Host", "other.test")
                .send()
                .unwrap();
            assert_eq!(other.status(), 404, "a domain that is not up");
            assert_eq!(get("/big.php").status(), 200, "large response headers");
            // concurrency: four 2-second requests at once against a pool of four php-cgi
            // (against ONE php-cgi, two of them took 4.0 s: they were served one after the other)
            let t = Instant::now();
            let codes: Vec<u16> = std::thread::scope(|s| {
                let hs: Vec<_> = (0..4)
                    .map(|_| s.spawn(|| get("/slow.php").status().as_u16()))
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let took = t.elapsed().as_secs_f32();
            println!("four parallel 2s requests took {took:.1}s");
            assert_eq!(codes, [200; 4]);
            assert!(took < 3.5, "requests were serialized: {took:.1}s");
        });

        let mut quit = nginx_cmd(&nginx_dir.join("nginx.exe"), home.path());
        quit.args(["-s", "quit"]);
        let _ = sv.stop("nginx-e2e", Some(quit), Duration::from_secs(5));
        for port in PORTS {
            let _ = sv.stop(&format!("php-e2e-{port}"), None, Duration::ZERO);
        }
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
        assert!(
            !wait_port(8088, Duration::from_millis(500)),
            "nginx still listening after stop"
        );
    }

    #[test]
    fn an_app_site_is_passed_on_with_websockets() {
        let (root, nd) = (Path::new("D:/a"), Path::new("C:/nginx"));
        let mut st = site("a.test", root, nd);
        st.app = Some(std::net::SocketAddr::from(([127, 0, 0, 1], 3100)));
        let v = st.vhost().unwrap();
        assert!(v.contains("proxy_pass http://127.0.0.1:3100;"), "{v}");
        assert!(v.contains("proxy_set_header Upgrade $http_upgrade;"));
        assert!(!v.contains("fastcgi") && !v.contains("upstream") && !v.contains('@'));
        let main = nginx_conf(nd, Path::new("C:/h"), 80, None).unwrap();
        assert!(main.contains("map $http_upgrade $litenv_connection"));
    }
}
