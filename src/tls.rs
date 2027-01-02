//! Local HTTPS. One CA per LitEnv home, name-constrained to `.test`, and one leaf per domain.
//!
//! The CA can only vouch for `.test` names, so `.localhost` domains stay on HTTP
//! and a stolen key cannot impersonate a real site. Trust lives in `CurrentUser\Root`: no admin needed,
//! Windows shows its own dialog when the certificate is added or removed.

#[cfg(unix)]
use crate::system_tools::sudo;
use crate::webconf;
use anyhow::{Context, Result, bail};
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
    PKCS_ECDSA_P256_SHA256, PublicKeyData, date_time_ymd,
};
use sha2::Digest;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::process::Output;
use time::{Duration, OffsetDateTime};

/// Leaves are reissued on every `up`, so this only bounds a project that stays up for a very long time.
const LEAF_DAYS: i64 = 397;

pub struct Ca {
    pub cert_path: PathBuf,
    /// Common name; unique per key, so `certutil` can address exactly this certificate.
    pub name: String,
    key: KeyPair,
}

/// Certificate and key files nginx serves for one domain.
pub struct Leaf {
    pub cert: PathBuf,
    pub key: PathBuf,
}

fn ca_dir(home: &Path) -> PathBuf {
    home.join("ca")
}

fn ca_name(key: &KeyPair) -> String {
    let h = crate::install::hex(&sha2::Sha256::digest(key.der_bytes()));
    format!("LitEnv CA {}", &h[..12])
}

fn ca_params(name: &str) -> CertificateParams {
    let mut p = CertificateParams::default();
    p.distinguished_name.push(DnType::CommonName, name);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // Constraints on DNS names say nothing about other uses of the key: a certificate under this CA may
    // only be a server's, and never one for an IP address.
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // Critical in rcgen. Chromium rejects an empty excluded list, so both lists hold something.
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName("test".into())],
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([0; 4], 0)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix([0; 16], 0)),
        ],
    });
    p.not_before = OffsetDateTime::now_utc() - Duration::days(1);
    p.not_after = date_time_ymd(p.not_before.year() + 10, 1, 1);
    p
}

/// The CA of this home, or `None` if it was never created.
pub fn load_ca(home: &Path) -> Result<Option<Ca>> {
    let cert_path = ca_dir(home).join("ca.crt");
    if !cert_path.is_file() {
        return Ok(None);
    }
    let key_path = ca_dir(home).join("ca.key");
    let pem = fs::read_to_string(&key_path).with_context(|| {
        format!(
            "reading {}. If it is lost, run `litenv untrust`, delete {} and run `litenv trust`",
            key_path.display(),
            ca_dir(home).display()
        )
    })?;
    let key = KeyPair::from_pem(&pem).context("parsing the CA key")?;
    Ok(Some(Ca {
        cert_path,
        name: ca_name(&key),
        key,
    }))
}

/// Name of this home's CA, read from the certificate itself: removing trust must also work when the key
/// is lost. `None` if there is no CA.
pub fn ca_name_on_disk(home: &Path) -> Result<Option<String>> {
    let path = ca_dir(home).join("ca.crt");
    if !path.is_file() {
        return Ok(None);
    }
    let cert =
        pem::parse(fs::read(&path)?).with_context(|| format!("reading {}", path.display()))?;
    let (der, start) = (cert.contents(), b"LitEnv CA ");
    let name = der
        .windows(start.len() + 12)
        .find(|w| w.starts_with(start) && w[start.len()..].iter().all(u8::is_ascii_hexdigit))
        .with_context(|| format!("{} is not a LitEnv certificate", path.display()))?;
    Ok(Some(String::from_utf8_lossy(name).into_owned()))
}

pub fn ensure_ca(home: &Path) -> Result<Ca> {
    if let Some(ca) = load_ca(home)? {
        return Ok(ca);
    }
    let dir = ca_dir(home);
    fs::create_dir_all(&dir)?;
    // Before the key is written, so it never exists with inherited permissions.
    restrict_to_user(&dir)?;
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let cert = ca_params(&ca_name(&key)).self_signed(&key)?;
    fs::write(dir.join("ca.key"), key.serialize_pem())?;
    // The certificate is written last: its presence means the CA is complete.
    fs::write(dir.join("ca.crt"), cert.pem())?;
    load_ca(home)?.context("the CA was written but cannot be loaded")
}

/// Issue a fresh certificate for `domain` (must be a `.test` name).
pub fn issue(home: &Path, ca: Ca, domain: &str) -> Result<Leaf> {
    crate::config::check_domain(domain)?;
    if !domain.ends_with(".test") {
        bail!("the LitEnv CA only signs .test domains");
    }
    let mut p = CertificateParams::new(vec![domain.to_string()])?;
    p.distinguished_name.push(DnType::CommonName, domain);
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.use_authority_key_identifier_extension = true;
    p.not_before = OffsetDateTime::now_utc() - Duration::days(1);
    p.not_after = p.not_before + Duration::days(LEAF_DAYS);
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let issuer = Issuer::new(ca_params(&ca.name), ca.key);
    let cert = p.signed_by(&key, &issuer)?;

    let dir = ca_dir(home).join("sites");
    fs::create_dir_all(&dir)?;
    let leaf = Leaf {
        cert: dir.join(format!("{domain}.crt")),
        key: dir.join(format!("{domain}.key")),
    };
    fs::write(&leaf.key, key.serialize_pem())?;
    fs::write(&leaf.cert, cert.pem())?;
    Ok(leaf)
}

/// PHP has its own CA list, so give it curl.se's bundle plus our CA. `None` if either part is missing.
pub fn php_ca_bundle(home: &Path) -> Result<Option<PathBuf>> {
    let public = webconf::ca_bundle_path(home);
    let ours = ca_dir(home).join("ca.crt");
    if !public.is_file() || !ours.is_file() {
        return Ok(None);
    }
    let mut all = fs::read_to_string(&public)?;
    all.push_str("\nLitEnv local CA\n===============\n");
    all.push_str(&fs::read_to_string(&ours)?);
    let path = home.join("conf").join("php-ca.pem");
    fs::write(&path, all)?;
    Ok(Some(path))
}

// ---------- Windows tools ----------

/// Full path, so a `whoami` or `certutil` elsewhere on PATH (Git ships its own `whoami`) is never run.
pub fn system32(exe: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(exe)
}

#[cfg(windows)]
fn run(exe: &str, args: &[&std::ffi::OsStr]) -> Result<Output> {
    Command::new(system32(exe))
        .args(args)
        .output()
        .with_context(|| format!("running {exe}"))
}

#[cfg(windows)]
fn said(out: &Output) -> String {
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    s.trim().to_string()
}

/// Only the current user may read the folder, also when `LITENV_HOME` is somewhere shared.
#[cfg(unix)]
fn restrict_to_user(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("protecting {}", dir.display()))
}

/// Only the current user and SYSTEM may read the folder, also when `LITENV_HOME` is somewhere shared.
#[cfg(not(unix))]
fn restrict_to_user(dir: &Path) -> Result<()> {
    let who = run(
        "whoami.exe",
        &[
            "/user".as_ref(),
            "/fo".as_ref(),
            "csv".as_ref(),
            "/nh".as_ref(),
        ],
    )?;
    let text = String::from_utf8_lossy(&who.stdout);
    let sid = text
        .trim()
        .rsplit(',')
        .next()
        .map(|s| s.trim_matches('"'))
        .filter(|s| s.starts_with("S-1-"))
        .context("could not read the current user's SID from whoami")?;
    let me = format!("*{sid}:(OI)(CI)F");
    let out = run(
        "icacls.exe",
        &[
            dir.as_os_str(),
            "/inheritance:r".as_ref(),
            "/grant:r".as_ref(),
            me.as_ref(),
            "*S-1-5-18:(OI)(CI)F".as_ref(),
        ],
    )?;
    if !out.status.success() {
        bail!("could not protect {}: {}", dir.display(), said(&out));
    }
    Ok(())
}

/// Where Debian, Ubuntu and Alpine take extra roots from. Writing there needs root.
#[cfg(unix)]
const SYSTEM_ROOT: &str = "/usr/local/share/ca-certificates/litenv.crt";

/// Fedora, RHEL/Rocky, Arch and openSUSE carry no such fixed directory (and disagree with each
/// other on where one would be); instead they all carry p11-kit's `trust`, which stores and finds
/// anchors by content, so it needs no directory at all.
#[cfg(unix)]
#[derive(PartialEq)]
enum TrustBackend {
    Debian,
    P11Kit,
    None,
}

#[cfg(unix)]
fn on_path(program: &str) -> bool {
    Command::new(program)
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

#[cfg(unix)]
fn trust_backend() -> TrustBackend {
    // `trust` first: openSUSE carries `update-ca-certificates` too, but its own anchor directory
    // (`/etc/pki/trust/anchors`) isn't Debian's, so the Debian backend would write to a directory
    // that does not exist there. `trust` needs no directory at all, on any distribution that has it.
    if on_path("trust") {
        TrustBackend::P11Kit
    } else if on_path("update-ca-certificates") {
        TrustBackend::Debian
    } else {
        TrustBackend::None
    }
}

#[cfg(unix)]
pub fn is_trusted(name: &str) -> Result<bool> {
    match trust_backend() {
        TrustBackend::Debian => {
            let Ok(system) = fs::read_to_string(SYSTEM_ROOT) else {
                return Ok(false);
            };
            let home = crate::paths::home()?;
            Ok(load_ca(&home)?.is_some_and(|ca| {
                fs::read_to_string(ca.cert_path).is_ok_and(|own| own.trim() == system.trim())
            }))
        }
        TrustBackend::P11Kit => {
            let out = Command::new("trust")
                .args(["list", "--filter=ca-anchors"])
                .output();
            Ok(out.is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout).contains(&format!("label: {name}"))
            }))
        }
        TrustBackend::None => Ok(false),
    }
}

#[cfg(not(unix))]
pub fn is_trusted(name: &str) -> Result<bool> {
    let out = run(
        "certutil.exe",
        &[
            "-store".as_ref(),
            "-user".as_ref(),
            "Root".as_ref(),
            name.as_ref(),
        ],
    )?;
    Ok(out.status.success())
}

// ---------- commands ----------

/// The certificate lists Chrome and Firefox keep for themselves, next to the system's.
#[cfg(unix)]
fn browser_stores() -> Vec<PathBuf> {
    let Some(user) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    // Debian/Ubuntu's Firefox (153+) keeps profiles here instead of ~/.mozilla/firefox.
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user.join(".config"));
    // Chrome and Chromium make theirs on first use; made here so the CA is there when they start.
    let mut stores = vec![user.join(".pki/nssdb")];
    for profiles in [
        user.join(".mozilla/firefox"),
        user.join("snap/firefox/common/.mozilla/firefox"),
        config_home.join("mozilla/firefox"),
    ] {
        let found = fs::read_dir(&profiles).into_iter().flatten().flatten();
        stores.extend(
            found
                .map(|e| e.path())
                .filter(|p| p.join("cert9.db").is_file()),
        );
    }
    stores
}

/// `certutil` (package `libnss3-tools`) on one browser store. False if it failed or is not installed.
#[cfg(unix)]
fn nss(store: &Path, args: &[&std::ffi::OsStr]) -> bool {
    let mut db = std::ffi::OsString::from("sql:");
    db.push(store);
    Command::new("certutil")
        .arg("-d")
        .arg(db)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Adds the CA to the browsers' own lists, which needs no root. Returns how many took it, or None without
/// `certutil`.
#[cfg(unix)]
fn trust_browsers(ca: &Ca) -> Option<usize> {
    Command::new("certutil").arg("-H").output().ok()?;
    let mut done = 0;
    for store in browser_stores() {
        if !store.join("cert9.db").is_file() {
            let made = fs::create_dir_all(&store).is_ok()
                && nss(&store, &["-N".as_ref(), "--empty-password".as_ref()]);
            if !made {
                continue;
            }
        }
        let added = nss(
            &store,
            &[
                "-A".as_ref(),
                "-n".as_ref(),
                ca.name.as_ref(),
                "-t".as_ref(),
                "C,,".as_ref(),
                "-i".as_ref(),
                ca.cert_path.as_os_str(),
            ],
        );
        done += usize::from(added);
    }
    Some(done)
}

/// `litenv trust` on Linux: the system's list through `sudo`, then the browsers' own.
#[cfg(unix)]
pub fn trust(json: bool) -> Result<()> {
    let ca = ensure_ca(&crate::paths::home()?)?;
    let already = is_trusted(&ca.name)?;
    if !already {
        let backend = trust_backend();
        let added = match backend {
            TrustBackend::Debian => {
                let copied = sudo()
                    .args(["install", "-m", "644"])
                    .arg(&ca.cert_path)
                    .arg(SYSTEM_ROOT)
                    .status()
                    .is_ok_and(|s| s.success());
                copied
                    && sudo()
                        .arg("update-ca-certificates")
                        .status()
                        .is_ok_and(|s| s.success())
            }
            TrustBackend::P11Kit => sudo()
                .args(["trust", "anchor", "--store"])
                .arg(&ca.cert_path)
                .status()
                .is_ok_and(|s| s.success()),
            TrustBackend::None => false,
        };
        if !added || !is_trusted(&ca.name)? {
            bail!(match backend {
                TrustBackend::P11Kit => format!(
                    "the CA was not added: it needs root. Fix: sudo trust anchor --store '{}'",
                    ca.cert_path.display()
                ),
                _ => format!(
                    "the CA was not added: it needs root. Fix: sudo install -m 644 '{}' {SYSTEM_ROOT} && sudo update-ca-certificates",
                    ca.cert_path.display()
                ),
            });
        }
    }
    // Every time: a browser installed later is picked up by running `trust` again.
    let browsers = trust_browsers(&ca);
    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": true, "ca": ca.name, "file": ca.cert_path,
                "already_trusted": already, "browser_stores": browsers.unwrap_or(0) })
        );
        return Ok(());
    }
    if already {
        println!("'{}' is already trusted by the system", ca.name);
    } else {
        println!("trusted '{}'. Restart the browser if it was open.", ca.name);
    }
    if browsers.is_none() {
        println!(
            "Chrome and Firefox keep their own list. For them: sudo apt install libnss3-tools, then `litenv trust` again."
        );
    }
    Ok(())
}

/// `litenv trust`: create the CA if needed and add it to the user's trusted roots.
#[cfg(not(unix))]
pub fn trust(json: bool) -> Result<()> {
    let home = crate::paths::home()?;
    let ca = ensure_ca(&home)?;
    let already = is_trusted(&ca.name)?;
    if !already {
        if !json {
            println!("Windows will ask you to confirm adding '{}'.", ca.name);
        }
        let out = run(
            "certutil.exe",
            &[
                "-addstore".as_ref(),
                "-user".as_ref(),
                "Root".as_ref(),
                ca.cert_path.as_os_str(),
            ],
        )?;
        if !out.status.success() || !is_trusted(&ca.name)? {
            bail!(
                "the CA was not added (was the Windows dialog cancelled?). Run `litenv trust` again.\n{}",
                said(&out)
            );
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": true, "ca": ca.name, "file": ca.cert_path, "already_trusted": already })
        );
    } else if already {
        println!("'{}' is already trusted", ca.name);
    } else {
        println!("trusted '{}'. Restart the browser if it was open.", ca.name);
    }
    Ok(())
}

#[cfg(unix)]
pub fn remove_trust(home: &Path) -> Result<bool> {
    let Some(name) = ca_name_on_disk(home)? else {
        return Ok(false);
    };
    let mut removed = false;
    for store in browser_stores() {
        removed |= nss(&store, &["-D".as_ref(), "-n".as_ref(), name.as_ref()]);
    }
    if !is_trusted(&name)? {
        return Ok(removed);
    }
    let backend = trust_backend();
    let updated = match backend {
        TrustBackend::Debian => {
            sudo()
                .args(["rm", "--", SYSTEM_ROOT])
                .status()
                .is_ok_and(|s| s.success())
                && sudo()
                    .args(["update-ca-certificates", "--fresh"])
                    .status()
                    .is_ok_and(|s| s.success())
        }
        // `trust` finds an anchor by content, so the same file that was stored removes it.
        TrustBackend::P11Kit => sudo()
            .args(["trust", "anchor", "--remove"])
            .arg(ca_dir(home).join("ca.crt"))
            .status()
            .is_ok_and(|s| s.success()),
        TrustBackend::None => false,
    };
    if !updated {
        bail!(match backend {
            TrustBackend::P11Kit => format!(
                "the CA is still trusted: removing it needs root. Fix: sudo trust anchor --remove '{}'",
                ca_dir(home).join("ca.crt").display()
            ),
            _ => format!(
                "the CA is still trusted: removing it needs root. Fix: sudo rm {SYSTEM_ROOT} && sudo update-ca-certificates --fresh"
            ),
        });
    }
    Ok(true)
}

/// Remove the CA from the trusted roots if it is there. Returns whether it was.
#[cfg(not(unix))]
pub fn remove_trust(home: &Path) -> Result<bool> {
    let Some(name) = ca_name_on_disk(home)? else {
        return Ok(false);
    };
    if !is_trusted(&name)? {
        return Ok(false);
    }
    let out = run(
        "certutil.exe",
        &[
            "-delstore".as_ref(),
            "-user".as_ref(),
            "Root".as_ref(),
            name.as_ref(),
        ],
    )?;
    if is_trusted(&name)? {
        bail!(
            "the CA is still trusted (was the Windows dialog cancelled?).\n{}",
            said(&out)
        );
    }
    Ok(true)
}

/// `litenv untrust`: remove the CA from the trusted roots. The files stay, so `trust` reuses the same CA.
pub fn untrust(json: bool) -> Result<()> {
    let home = crate::paths::home()?;
    let ca = ca_name_on_disk(&home)?;
    let trusted = match &ca {
        Some(name) => is_trusted(name)?,
        None => false,
    };
    if cfg!(windows) && trusted && !json {
        println!("Windows will ask you to confirm removing the LitEnv CA.");
    }
    let removed = remove_trust(&home)?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": true, "removed": removed, "ca": ca })
        );
    } else if removed {
        println!("removed the LitEnv CA from the trusted roots");
    } else {
        println!("nothing to remove: the LitEnv CA is not trusted");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ca_cannot_vouch_for_addresses_or_programs() {
        let p = ca_params("x");
        let excluded = p.name_constraints.unwrap().excluded_subtrees;
        let addresses = |s: &GeneralSubtree| matches!(s, GeneralSubtree::IpAddress(_));
        assert_eq!(excluded.iter().filter(|s| addresses(s)).count(), 2);
        assert_eq!(p.extended_key_usages, [ExtendedKeyUsagePurpose::ServerAuth]);
    }

    #[test]
    fn ca_is_limited_to_dot_test() {
        let p = ca_params("x");
        let nc = p.name_constraints.unwrap();
        assert!(matches!(
            nc.permitted_subtrees.as_slice(),
            [GeneralSubtree::DnsName(d)] if d == "test"
        ));
        // never present-but-empty (Chromium rejects that), and no names excluded
        assert_eq!(nc.excluded_subtrees.len(), 2);
        assert!(
            nc.excluded_subtrees
                .iter()
                .all(|s| matches!(s, GeneralSubtree::IpAddress(_)))
        );
        assert!(matches!(
            p.is_ca,
            IsCa::Ca(BasicConstraints::Constrained(0))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn ca_is_created_once_and_signs_only_test_domains() {
        let home = tempfile::tempdir().unwrap();
        assert!(load_ca(home.path()).unwrap().is_none());
        let first = ensure_ca(home.path()).unwrap();
        let pem = fs::read_to_string(&first.cert_path).unwrap();
        let again = ensure_ca(home.path()).unwrap();
        assert_eq!(first.name, again.name);
        assert_eq!(pem, fs::read_to_string(&again.cert_path).unwrap());
        assert_eq!(
            ca_name_on_disk(home.path()).unwrap(),
            Some(again.name.clone())
        );

        let leaf = issue(home.path(), again, "app.test").unwrap();
        assert!(
            fs::read_to_string(&leaf.cert)
                .unwrap()
                .contains("BEGIN CERTIFICATE")
        );
        assert!(
            fs::read_to_string(&leaf.key)
                .unwrap()
                .contains("PRIVATE KEY")
        );
        for bad in ["app.localhost", "example.com", "a/../b.test"] {
            assert!(
                issue(home.path(), ensure_ca(home.path()).unwrap(), bad).is_err(),
                "{bad}"
            );
        }

        // the PHP bundle holds the public roots first, then ours
        assert!(php_ca_bundle(home.path()).unwrap().is_none());
        fs::create_dir_all(home.path().join("conf")).unwrap();
        fs::write(webconf::ca_bundle_path(home.path()), "PUBLIC ROOTS\n").unwrap();
        let bundle = fs::read_to_string(php_ca_bundle(home.path()).unwrap().unwrap()).unwrap();
        assert!(bundle.starts_with("PUBLIC ROOTS\n") && bundle.contains(pem.trim()));

        // with the key lost, the name is still known, so the CA can be untrusted
        fs::remove_file(ca_dir(home.path()).join("ca.key")).unwrap();
        assert!(load_ca(home.path()).is_err());
        assert_eq!(ca_name_on_disk(home.path()).unwrap(), Some(first.name));
    }

    /// The only test reading `HOME`/`XDG_CONFIG_HOME`, so no other test races it.
    #[cfg(unix)]
    #[test]
    fn browser_stores_finds_firefox_under_the_config_home() {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path().join(".config/mozilla/firefox/abc.default");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("cert9.db"), b"").unwrap();

        let old_home = std::env::var_os("HOME");
        let old_config = std::env::var_os("XDG_CONFIG_HOME");
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let found_default = browser_stores();

        let custom_config = tempfile::tempdir().unwrap();
        let custom_profile = custom_config.path().join("mozilla/firefox/xyz.default");
        fs::create_dir_all(&custom_profile).unwrap();
        fs::write(custom_profile.join("cert9.db"), b"").unwrap();
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", custom_config.path());
        }
        let found_custom = browser_stores();

        unsafe {
            match old_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            match old_config {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }

        assert!(found_default.contains(&profile));
        assert!(found_custom.contains(&custom_profile));
    }
}
