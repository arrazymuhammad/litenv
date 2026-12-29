# Pinning a tool version (tools without a published SHA-256)

nginx publishes only a PGP signature next to each zip, so LitEnv ships reviewed SHA-256 values in
`NGINX_PINNED` (`src/registry.rs`). Nothing is installed unless its hash is in that table.

To add or update a version:

1. Download the zip and its signature from nginx.org into a fresh empty folder, and check the size
   against `Content-Length` (a truncated download gives a BAD signature, not a hint of tampering):
   ```
   curl -fO https://nginx.org/download/nginx-<ver>.zip
   curl -fO https://nginx.org/download/nginx-<ver>.zip.asc
   curl -sI https://nginx.org/download/nginx-<ver>.zip | grep -i content-length
   ```
2. Use an isolated keyring (`GNUPGHOME=<empty folder>`), import the signing keys listed on
   https://nginx.org/en/pgp_keys.html (`https://nginx.org/keys/<name>.key`), then:
   ```
   gpg --verify nginx-<ver>.zip.asc nginx-<ver>.zip
   ```
   It must say `Good signature` from a key listed on that page. As a control, verify the matching
   `.tar.gz` too.
3. `sha256sum nginx-<ver>.zip`, then put `("<ver>", "<sha256>")` at the top of `NGINX_PINNED`
   (newest first; the first entry is the default).
4. `cargo test`, then `litenv install nginx <ver> --dry-run`.

MySQL also publishes no SHA-256 (MD5 and a PGP signature), so it is pinned in `MYSQL_PINNED` the same way:

1. Download `https://cdn.mysql.com/Downloads/MySQL-<series>/mysql-<ver>-winx64.zip` and the same URL with
   `.asc` into a fresh empty folder.
2. In an isolated keyring, import `https://repo.mysql.com/RPM-GPG-KEY-mysql-2025`. Its fingerprint must be
   the one in the MySQL manual, "Signature Checking Using GnuPG" (in December 2026:
   `BCA4 3417 C3B4 85DD 128E C6D4 B7B3 B788 A8D3 785C`, expires 2027-10-23).
3. `gpg --verify` must say `Good signature`; the MD5 must match the download page.
4. `sha256sum`, add the entry, `cargo test`, `litenv install mysql <ver> --dry-run`.

| Version | Verified | Signed by |
|---|---|---|
| MySQL 8.4.13.1 | 2026-12-24 | MySQL Release Engineering (`A8D3785C`) |

nginx, reviewed so far:

| Version | Verified | Signed by |
|---|---|---|
| 1.30.9 | 2026-12-21 | Roman Arutyunyan (RSA 43387825DDB1BB97EC36BA5D007C8D7C15D87369), key from nginx.org/keys/arut.key |

## Apache httpd (Apache Lounge)

1. Download the zip, its `.zip.asc`, its `.zip.txt` (SHA-256) and the signer's public key from
   https://www.apachelounge.com/download/ into a fresh empty folder.
2. With an isolated keyring, import the key and run `gpg --verify <zip>.asc <zip>`; then `sha256sum` and
   compare with the `.txt`.
3. Add version, build and hash to `APACHE_PINNED` (`src/registry.rs`), `cargo test`,
   `litenv install apache <ver> --dry-run`.

| Version | Verified | Signed by |
|---|---|---|
| 2.4.72 (261209, VS18) | 2026-12-25 | Steffen Land (`3D49 885E ADE8 BC39 9F46 D5DD BEE8 8A78 29C1 7558`). The key comes from the same site as the file; its fingerprint was not compared with a second source |

## WordPress

wordpress.org publishes SHA-1 and MD5 for a release, no SHA-256 and no signature. To pin a new one:
download `https://wordpress.org/wordpress-<version>.zip`, compare its SHA-1 with
`https://wordpress.org/wordpress-<version>.zip.sha1`, then put the version and the file's SHA-256 in
`WORDPRESS_PINNED` (`src/registry.rs`). This proves the file is what wordpress.org serves over HTTPS,
not more.
