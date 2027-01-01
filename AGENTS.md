# LitEnv: notes for AI agents

LitEnv is a lightweight local dev environment manager (a Laragon alternative), written in Rust.
It is designed to be driven by both humans and AI agents.

## Conventions

- A PHP site has one `php-cgi` worker (one request at a time). `[php] workers = 4` (1 to 16) adds more; a page that calls its own site needs at least 2.
- `up` also starts `watcher`, which restarts PHP workers, `[processes]` and the `[app]` when they exit on their own (up to 5 times in 2 minutes; see `litenv logs watcher`). `down` of the last site ends it.

- `[app] command = "go run ."` (optional `port`) makes the site a program of its own: `up` starts it with `PORT` set (`{port}` in the command is replaced), proxies the domain to it and uses no PHP. The `up` JSON then has `app` (`name`, `pid`, `port`, `command`, `listening`) and `php: null`. `listening: false` means it has not opened the port within 60 s; read `litenv logs app-<domain>`.

- `litenv.toml` may name the web server at the top: `server = "apache"` (for `.htaccess`) or `"nginx"`.

- Every command is non-interactive. Nothing ever waits on a prompt.
- Commands that report state accept `--json` and print exactly one JSON object on stdout.
  On failure with `--json`: `{"ok": false, "error": "...", "code": "..."}` and exit code 1. Codes: `not_installed`, `port_in_use`, `no_project`, `needs_confirmation`, `not_found`, `failed`. `litenv schema [command]` prints the JSON Schema of each output; update `src/schema.json` when an output changes.
- Exit codes: `0` ok, `1` error, `2` checks ran but something is wrong (`doctor`).
- Errors say what to do next (the `fix` field in `doctor`).
- Per-project config lives in `litenv.toml` (found by walking up from the cwd). Edit the file, then run the command again. `[php]` takes `version`, `workers`, `extensions = ["ldap"]` and `ini = { memory_limit = "1G" }`; `[db]` takes `engine`, `version`, `write_env`; `[tools]` pins other runtimes (`node = "24"`); `[processes] queue = "php artisan queue:work"` runs next to the site (logs: `litenv logs proc-<domain>-<name>`); `[services] mailpit = true` catches mail, `redis = true` starts Redis on 127.0.0.1:6379 (`up` JSON: `redis`, `null` without it), `meilisearch = true` starts Meilisearch on http://127.0.0.1:7700 without a master key (`up` JSON: `meilisearch`).
- Domains must end in `.test` or `.localhost`. A domain belongs to one project folder, also while it is down: `up` fails if another folder has it (change `domain`, or `litenv projects forget <folder>`). The same goes for the database name (`name` in litenv.toml) of projects with `[db]`, also in `db create|restore|drop` of the project's own database, and for the local database a project's `.env` (`DB_DATABASE`) or `wp-config.php` (`DB_NAME`) names: `up` fails if that one belongs to another folder, so give a copy its own name there too. Two projects cannot share one database, except Laravel's default name `laravel`: there only a copy (same `APP_KEY`) is refused, so unrelated apps with that name do share the tables. Without `[db] version`, the server stays with the series that has data.
- Commands that start or stop services wait for each other (one lock per home), so parallel calls are safe but not faster.
- State lives in `%USERPROFILE%\.litenv` (override with `LITENV_HOME`).

## Commands (implemented)

| Command | Purpose |
|---|---|
| `litenv init [php8.3] [--server apache] [--app "cmd"] [--force]` | write `litenv.toml` for the current folder: domain from the folder name, `root` where `index.php` is, the PHP given or else the newest installed. With a version or `--server` on an existing file only those settings change. A new file gets `[db]` when `.env` says `mysql`, `mariadb` or `pgsql` on this PC |
| `litenv doctor [--json]` | ports 80 and 443, the port of the project's database, hosts-file permission, HTTPS CA trust, home dir |
| `litenv status [--json]` | home, installed tools (`[{"tool","version"}]`), current project (`project_error` says why a `litenv.toml` cannot be read) |
| `litenv install --list [--json]` | tools LitEnv can install (php, nginx, apache, node, composer, mariadb, mysql, postgres, mailpit, redis, meilisearch, cloudflared, phpmyadmin, python, go, bun, deno, java, git) |
| `litenv install <tool> [version] [--dry-run] [--json]` | download from the vendor's official index, verify SHA-256, install to `bin\<tool>\<version>`. Version is a series (`8.3`, `22`, `12.3`) or exact; default is the newest stable/LTS (for php: the version in `litenv.toml`). `--dry-run` prints source and checksum only |
| `litenv uninstall <tool> <version> [--dry-run] [--json]` | remove an installed version (`8.3` or exact; must match exactly one). The download cache is kept |
| `litenv up [--no-hosts] [--json]` | start this project: php-cgi pool + shared web server (nginx, or Apache with `server = "apache"`; JSON `server`: `name`, `version`, `action`, `pid`), link the domain. One server runs per home: without a `server` line a project uses the running one. Also serves HTTPS on 127.0.0.1:443 for `.test` domains; `url` is `https://` only when the CA is trusted. With `[db] engine = "mariadb"`, `"mysql"` or `"postgres"` it also starts that shared server (127.0.0.1:3306 `root` for MariaDB and MySQL, which therefore exclude each other, or :5432 `postgres`; no password); the JSON has `db` (`null` without `[db]`). Prints `{"ok":true,"url","php":{"workers":[...]},"nginx":{...},"https":{"enabled","trusted","fix"?,"reason"?},"hosts"}`. Missing tools are downloaded first (can take minutes; progress on stderr; `installed` lists them). `--no-hosts` avoids the UAC prompt |
| `litenv park [folder] [--dry-run] [--no-hosts] [--json]` | every subfolder with `index.php` (or `public\index.php`) or a `litenv.toml` becomes a site. Writes a `litenv.toml` where there is none, starts each, and asks UAC once for all domains. Run it again after adding a folder. `ok` is false and the exit code 1 if any site `failed`; the others stay up |
| `litenv new laravel\|wordpress <name> [--no-hosts] [--json]` | wordpress: pinned release, a new database (refused if it exists), `wp-config.php`; finish the install in the browser. laravel: `composer create-project` into `./<name>`, write its `litenv.toml`, bring it up. Takes minutes; needs php, composer and nginx installed. Composer's output goes to stderr |
| `litenv install phpmyadmin [--no-hosts] [--json]` | also configures phpMyAdmin (no password, MariaDB or MySQL) and brings it up on `phpmyadmin.test`; run it again to start it, `down --all` stops it |
| `litenv tray [--stop] [--json]` | icon next to the clock for a person; agents do not need it |
| `litenv share [--stop] [--json]` | public https address for this (running) site; JSON `public_url`, `warnings`. It publishes the site to the internet: ask the user first. Not offered over MCP. `down` ends it |
| `litenv down [--all] [--unlink] [--json]` | stop this project (the web server and the databases stop with the last one); `--all` stops everything |
| `litenv tui` | dashboard for a person at a terminal; it fails without one. Use `litenv projects --json` instead |
| `litenv restart [--no-hosts] [--json]`, `litenv ps [--json]` | restart; list services with `running` true/false |
| `litenv logs [name] [-n 50] [-f]` | plain-text log tail (default `nginx-error`, or `apache-error` when Apache runs; an unknown name lists the available ones) |
| `litenv use <tool> [version] [--json]` | pin php, mariadb, mysql, postgres or a runtime (node, python, go, ...) for this project in `litenv.toml` (without a version: a database is not pinned, so no second server is downloaded, and anything else takes the newest installed; a given version must be installed; comments in the file are kept) |
| `litenv trust [--json]`, `litenv untrust [--json]` | add or remove the LitEnv CA in `CurrentUser\Root` (no admin; Windows shows one confirm dialog, so a human must be at the keyboard). `trust` creates the CA if needed. The CA only covers `.test` |
| `litenv db create [name]`, `db list`, `db drop <name> --yes`, `db backup [name] [-o file]`, `db restore <file> [name] [--yes]` | all accept `--engine mariadb\|mysql\|postgres` (default `[db] engine`, else MariaDB, else the only installed server). `create` adds `[db] engine` to a `litenv.toml` that has none (`config_written`); `--write-env` fills `.env`; `env_lines` lists what `.env` still needs and `--json`; the server is started if needed. Default name: the project's. Backups are plain SQL under `backups/<engine>/`. Restore only files you trust. With `[db] write_env = true`, `create` writes `DB_*` into an existing `.env`, for the project's own database only (not for `db create <other>`) |
| `litenv run <cmd> [args]`, `litenv env [--shell powershell\|cmd\|bash] [--json]` | the project's PHP (with its `php.ini`), the other runtimes and database clients in front of PATH; `run` returns the command's exit code. Nothing is installed system-wide |
| `litenv path enable [--last\|--refresh]`, `path disable`, `path status` | Windows: `php.exe` and `composer.exe` (copies of litenv, in `shims\` next to it) on the user's PATH; they run the version of the `litenv.toml` found from the cwd, else the newest installed. `composer.exe` exists only while LitEnv has a composer. JSON: `enabled`, `wins` (a new terminal runs ours), `dir`, `php`, `composer` (what it runs, or `null`) |
| `litenv projects [--json]`, `projects add [path]`, `projects forget <path>` (refused while that project is running) | every project folder LitEnv has seen (`init`, `up` and `import` add to it), with URL and `state`: `running`, `partial`, `stopped` or `error` |
| `litenv ui [--port N] [--no-open] [--stop] [--json]` | web page for people, at `http://litenv.localhost:7390` (loopback only; another port if that one is taken) with a key in the URL; starts it in the background if needed and returns. Agents should use the CLI or MCP. Its buttons call the MCP tools (`ALLOWED` in `src/ui.rs`); page files are in `src/ui/` |
| `litenv mcp`, `litenv mcp --install claude-code\|cursor\|vscode [--dry-run]` | MCP server over stdio with the same operations as tools (no CA trust); `--install` writes the client's project config |
| `litenv doctor [--json] [--fix]` |  also checks the project's tools and dead services; `--fix` installs the tools and clears dead records |
| `litenv import laragon [--root C:\laragon] [--apply] [--databases] [--json]` | plan (or write) a `litenv.toml` per Laragon project; `--databases` dumps the running MySQL, and with `--apply` loads the dumps into LitEnv's MariaDB (empty databases only; with Laragon on port 3306, stop it and run again). Laragon's files are only read |
| `litenv autostart enable\|disable\|status`, `litenv purge [--yes] [--data]` | start this project at Windows login; remove services, hosts entries, CA and files (plan only without `--yes`; databases kept without `--data`) |
| `litenv self-update [--check] [--json]` (alias `upgrade`) | replace LitEnv with the newest GitHub release, SHA-256 checked; `--check` only reports. JSON: `current`, `latest`, `update_available`, `updated`, `path`. It changes the program on this PC: ask the user first. Not offered over MCP |
| `litenv link [--dry-run]` | add `127.0.0.1 <domain> # litenv` to the hosts file (needs Administrator) |
| `litenv unlink [--dry-run]` | remove that line |

## Development

```
cargo build
cargo clippy
cargo fmt
```

Windows needs the MSVC Build Tools (C++ workload). `reqwest` uses `native-tls` (Schannel), so no extra C toolchain is needed.
