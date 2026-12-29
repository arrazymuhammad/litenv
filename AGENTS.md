# LitEnv: notes for AI agents

LitEnv is a lightweight local dev environment manager (a Laragon alternative), written in Rust.
It is designed to be driven by both humans and AI agents.

## Conventions

- Every command is non-interactive. Nothing ever waits on a prompt.
- Commands that report state accept `--json` and print exactly one JSON object on stdout.
  On failure with `--json`: `{"ok": false, "error": "...", "code": "..."}` and exit code 1. Codes: `not_installed`, `port_in_use`, `no_project`, `needs_confirmation`, `not_found`, `failed`. `litenv schema [command]` prints the JSON Schema of each output; update `src/schema.json` when an output changes.
- Exit codes: `0` ok, `1` error, `2` checks ran but something is wrong (`doctor`).
- Errors say what to do next (the `fix` field in `doctor`).
- Per-project config lives in `litenv.toml` (found by walking up from the cwd). Edit the file, then run the command again. `[php]` takes `version`, `workers`, `extensions = ["ldap"]` and `ini = { memory_limit = "1G" }`; `[db]` takes `engine`, `version`, `write_env`; `[tools]` pins other runtimes (`node = "24"`); `[processes] queue = "php artisan queue:work"` runs next to the site (logs: `litenv logs proc-<domain>-<name>`); `[services] mailpit = true` catches mail.
- Domains must end in `.test` or `.localhost`. A domain serves one project at a time: `up` fails if another running project uses it.
- Commands that start or stop services wait for each other (one lock per home), so parallel calls are safe but not faster.
- State lives in `%USERPROFILE%\.litenv` (override with `LITENV_HOME`).

## Commands (implemented)

| Command | Purpose |
|---|---|
| `litenv init [--force]` | write `litenv.toml` for the current folder: domain from the folder name, `root` where `index.php` is, newest installed PHP |
| `litenv doctor [--json]` | ports 80 and 443, the port of the project's database, hosts-file permission, HTTPS CA trust, home dir |
| `litenv status [--json]` | home, installed tools (`[{"tool","version"}]`), current project (`project_error` says why a `litenv.toml` cannot be read) |
| `litenv install --list [--json]` | tools LitEnv can install (php, nginx, node, composer, mariadb, postgres, mailpit, python, go, bun, deno, java, git) |
| `litenv install <tool> [version] [--dry-run] [--json]` | download from the vendor's official index, verify SHA-256, install to `bin\<tool>\<version>`. Version is a series (`8.3`, `22`, `12.3`) or exact; default is the newest stable/LTS (for php: the version in `litenv.toml`). `--dry-run` prints source and checksum only |
| `litenv uninstall <tool> <version> [--dry-run] [--json]` | remove an installed version (`8.3` or exact; must match exactly one). The download cache is kept |
| `litenv up [--no-hosts] [--json]` | start this project: php-cgi pool + shared nginx, link the domain. Also serves HTTPS on 127.0.0.1:443 for `.test` domains; `url` is `https://` only when the CA is trusted. With `[db] engine = "mariadb"` or `"postgres"` it also starts that shared server (127.0.0.1:3306 `root`, or :5432 `postgres`; no password); the JSON has `db` (`null` without `[db]`). Prints `{"ok":true,"url","php":{"workers":[...]},"nginx":{...},"https":{"enabled","trusted","fix"?,"reason"?},"hosts"}`. Missing tools fail with `Fix: litenv install ...`. `--no-hosts` avoids the UAC prompt |
| `litenv down [--all] [--unlink] [--json]` | stop this project (nginx and the databases stop with the last one); `--all` stops everything |
| `litenv restart [--no-hosts] [--json]`, `litenv ps [--json]` | restart; list services with `running` true/false |
| `litenv logs [name] [-n 50] [-f]` | plain-text log tail (default `nginx-error`; an unknown name lists the available ones) |
| `litenv use <tool> <version> [--json]` | pin php, mariadb, postgres or a runtime (node, python, go, ...) for this project in `litenv.toml` (the version must be installed; comments in the file are kept) |
| `litenv trust [--json]`, `litenv untrust [--json]` | add or remove the LitEnv CA in `CurrentUser\Root` (no admin; Windows shows one confirm dialog, so a human must be at the keyboard). `trust` creates the CA if needed. The CA only covers `.test` |
| `litenv db create [name]`, `db list`, `db drop <name> --yes`, `db backup [name] [-o file]`, `db restore <file> [name] [--yes]` | all accept `--engine mariadb\|postgres` (default `[db] engine`) and `--json`; the server is started if needed. Default name: the project's. Backups are plain SQL under `backups/<engine>/`. Restore only files you trust. With `[db] write_env = true`, `create` writes `DB_*` into an existing `.env` |
| `litenv run <cmd> [args]`, `litenv env [--shell powershell\|cmd\|bash] [--json]` | the project's PHP (with its `php.ini`), the other runtimes and database clients in front of PATH; `run` returns the command's exit code. Nothing is installed system-wide |
| `litenv projects [--json]`, `projects add [path]`, `projects forget <path>` | every project folder LitEnv has seen (`init`, `up` and `import` add to it), with URL and `state`: `running`, `partial`, `stopped` or `error` |
| `litenv ui [--port N] [--no-open] [--json]` | web page for people, on 127.0.0.1 with a key in the URL; runs until stopped. Agents should use the CLI or MCP. Its buttons call the MCP tools (`ALLOWED` in `src/ui.rs`); page files are in `src/ui/` |
| `litenv mcp`, `litenv mcp --install claude-code\|cursor\|vscode [--dry-run]` | MCP server over stdio with the same operations as tools (no CA trust); `--install` writes the client's project config |
| `litenv doctor [--json] [--fix]` |  also checks the project's tools and dead services; `--fix` installs the tools and clears dead records |
| `litenv import laragon [--root C:\laragon] [--apply] [--databases] [--json]` | plan (or write) a `litenv.toml` per Laragon project; `--databases` dumps the running MySQL. Laragon's files are only read |
| `litenv autostart enable\|disable\|status`, `litenv purge [--yes] [--data]` | start this project at Windows login; remove services, hosts entries, CA and files (plan only without `--yes`; databases kept without `--data`) |
| `litenv link [--dry-run]` | add `127.0.0.1 <domain> # litenv` to the hosts file (needs Administrator) |
| `litenv unlink [--dry-run]` | remove that line |

## Development

```
cargo build
cargo clippy
cargo fmt
```

Windows needs the MSVC Build Tools (C++ workload). `reqwest` uses `native-tls` (Schannel), so no extra C toolchain is needed.
