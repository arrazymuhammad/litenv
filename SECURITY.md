# Security

## Reporting
Please report a vulnerability privately through GitHub's "Report a vulnerability" button on this
repository, not in a public issue.

## What LitEnv touches
- **Downloads:** only from each vendor's own site over HTTPS, accepted only if the SHA-256 matches the
  vendor's published value (nginx, Apache and MySQL: a hash reviewed and pinned in the source, see
  `docs/PINNING.md`). Redis is a community build from GitHub (`docs/SOURCES.md`).
- **Administrator:** only to edit the hosts file, through a UAC prompt. Lines it adds end in `# litenv`.
- **Certificates:** one CA per LitEnv home, restricted by name constraint to `.test`, added to your user
  store only when you run `litenv trust`. Its key is readable by your account only.
- **Network:** every server it starts listens on 127.0.0.1. The exception you ask for is `litenv share`,
  which gives one site a public address until you stop it.
- **`litenv ui`:** can start programs, so it listens on 127.0.0.1 only, on port 7390 (another one if that is taken), and refuses every
  call without the random key in the address it prints, and every request that comes from another site. The
  key changes each time the server starts. It runs in the background until `litenv ui --stop` or a restart
  of the PC, and its address and key are in `conf\ui.json` in LitEnv's folder in your user profile. The page
  cannot delete a database or add a certificate.
- **Databases:** the admin account has **no password**. Any program running on your PC can read them. Do
  not keep real data there.
- **Meilisearch:** runs without a master key, so any program on your PC, and a web page open in your
  browser, may be able to read and change its indexes. Do not put real data in it.
- **Project files:** `litenv.toml` can start programs (`[processes]`) and set PHP options. Read it before
  running `litenv up` in a project you got from someone else.
