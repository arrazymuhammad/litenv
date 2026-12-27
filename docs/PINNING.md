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

Reviewed so far:

| Version | Verified | Signed by |
|---|---|---|
| 1.30.9 | 2026-12-21 | Roman Arutyunyan (RSA 43387825DDB1BB97EC36BA5D007C8D7C15D87369), key from nginx.org/keys/arut.key |
