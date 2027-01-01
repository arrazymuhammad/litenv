---
name: litenv
description: Run local development sites with LitEnv (`litenv` CLI and MCP server). Use when a project has a litenv.toml, or when the user wants to start, stop or debug a local .test site, pick a PHP or Node version, create or back up a local database, or set up a Laravel, WordPress, Go, Node or Python project on this PC.
metadata:
  generated-by: litenv
---

# LitEnv

LitEnv serves local projects on `https://<name>.test`: PHP through nginx (or Apache for `.htaccess`),
apps with their own server behind a proxy, MariaDB, MySQL, PostgreSQL and other services. Each project
is described by `litenv.toml` in its folder. Windows and Linux.

## How to work with it

- Use the LitEnv MCP tools when you have them, the `litenv` command otherwise. Same behaviour.
- Add `--json` to read a result. It prints one object with `ok`; a failure has `error` (says how to fix
  it) and `code`: `not_installed`, `port_in_use`, `no_project`, `needs_confirmation`, `not_found`,
  `failed`. `litenv schema <command>` describes an output. `run`, `logs` and `tui` have no `--json`;
  never start `tui`, it is for people.
- Commands act on the project of the current folder.
- When something is wrong, run `litenv doctor --json` first, then `litenv logs`.

## Common tasks

| Task | Command |
|---|---|
| See all projects and what runs | `litenv projects --json`, `litenv ps --json` |
| Set up a folder | `litenv init` (`--server apache`, or `--app "npm run dev -- --port {port}"`) |
| Start, stop, restart | `litenv up`, `litenv down`, `litenv restart` |
| Change a version (restarts a running site) | `litenv use php 8.3`; for a database leave the version out (`litenv use mariadb`) |
| Install a tool | `litenv install php 8.4` (`up` also fetches what is missing) |
| Run a tool with the project's versions | `litenv run php artisan migrate`, `litenv run composer install` |
| Database | `litenv db create` (adds `[db]`; `--write-env` fills `.env`), `db list`, `db backup`, `db restore <file>` |
| `php`/`composer` in any terminal, by project | `litenv path status`; `path enable` changes the user's PATH, so ask first |
| Logs | `litenv logs` (nginx errors), `litenv logs <name from ps> -n 100` |
| New app | `litenv new laravel <name>`, `litenv new wordpress <name>` |

After editing `litenv.toml` by hand, run `litenv restart`.

## litenv.toml

```toml
name = "myapp"
domain = "myapp.test"
root = "public"              # web root, relative to the project
# server = "apache"          # default: nginx

[php]
version = "8.4"
# workers = 4                # default 1: raise it if the site calls itself
# extensions = ["ldap"]
ini = { memory_limit = "1G" }

[db]
engine = "mariadb"           # or mysql, postgres
write_env = true             # `db create` fills DB_* in .env

[processes]
queue = "php artisan queue:work"

[services]
mailpit = true               # http://127.0.0.1:8025
redis = true
meilisearch = true           # http://127.0.0.1:7700
```

An app with its own server has `[app] command = "..."` and no `[php]`. It must listen on `PORT`, or
take `{port}` as an argument.

Databases listen on 127.0.0.1 with no password: user `root` (MariaDB, MySQL) or `postgres`.

## Ask the user first

- `db drop`, `db restore`, `purge`: they destroy data and need `--yes`.
- `down --all`: it also stops the user's other projects.
- `share`: it makes the site reachable from the internet.
- `trust`: it adds a certificate authority. Let the user run it.

`up` may need administrator rights (Windows) or `sudo` (Linux) to add the domain to the hosts file.
`--no-hosts` skips that step; the domain then does not resolve.
