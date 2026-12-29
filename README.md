# LitEnv

A small local development environment for Windows: PHP sites on `.test` domains with HTTPS, MariaDB and
PostgreSQL, Node, Python and more, from one command-line program. An alternative to Laragon that is
driven by a terminal or an AI agent instead of a window.

**Status:** not released yet. You build it from source.

## Quick start

You need Windows 10 or 11 and, to build, [Rust](https://rustup.rs) with the MSVC Build Tools.

```powershell
git clone https://github.com/arrazymuhammad/litenv
cd litenv
cargo build --release
$env:Path = "$PWD\target\release;$env:Path"

litenv install php 8.4
litenv install nginx

cd C:\code\myapp        # a folder with public\index.php
litenv init             # writes litenv.toml; set the PHP version in it
litenv trust            # once: Windows asks to trust the local CA
litenv up               # Windows asks once to edit the hosts file
```

Open `https://myapp.test`. `litenv down` stops everything it started.

Something else holding port 80 (Laragon, IIS, Apache)? `litenv doctor` names it.

## Database

```powershell
litenv install mariadb
litenv use mariadb 12.3     # or: litenv install postgres; litenv use postgres 19
litenv up
litenv db create            # named after the project
```

User `root` (MariaDB) or `postgres` (PostgreSQL), no password, on 127.0.0.1.
`litenv db backup`, `restore`, `list` and `drop` do what they say; anything destructive needs `--yes`.

## litenv.toml

```toml
name = "myapp"
domain = "myapp.test"
root = "public"

[php]
version = "8.4"
extensions = ["ldap"]
ini = { memory_limit = "1G" }

[db]
engine = "mariadb"
write_env = true            # `db create` fills DB_* in .env

[tools]
node = "24"

[processes]
queue = "php artisan queue:work"

[services]
mailpit = true              # inbox on http://127.0.0.1:8025
```

`litenv run <command>` runs a command with the project's PHP, Node, Composer and so on in front of PATH.
`litenv env --shell powershell|cmd|bash` prints the lines that do the same for your shell.

## For AI agents

Every command is non-interactive and takes `--json`; errors carry a stable `code`, and `litenv schema`
describes each output. `litenv mcp --install claude-code` (or `cursor`, `vscode`) registers LitEnv's MCP
server in the current folder.

## Coming from Laragon

```powershell
litenv import laragon --root C:\laragon                       # show the plan
litenv import laragon --root C:\laragon --apply --databases   # write litenv.toml, dump MySQL
```

## Compared with Laragon

| | LitEnv | Laragon |
|---|---|---|
| Interface | command line, JSON, MCP | window and tray |
| Project config | `litenv.toml` in the repo | app settings and generated vhosts |
| Services | keep running after the terminal closes | run while the app does |
| Web server | nginx | Apache or nginx |

[EnvKit](https://laravel-news.com/envkit-a-local-development-stack-for-laravel-on-windows-and-macos)
is another alternative: a free desktop app for Windows and macOS (beta, as of December 2026) that also
has an MCP server. Pick it if you want a window; LitEnv is for working from a terminal or an agent.

## Limitations

- Windows only.
- nginx only: no Apache or Caddy, so `.htaccess` rules are ignored.
- No Redis yet (there is no official Windows build).
- A crashed service is not restarted; `litenv up` starts it again.
- Database accounts have no password. Local development only.
- The hosts file has no wildcards, so no wildcard subdomains.
- Firefox HTTPS trust is untested.

## Development

```powershell
cargo fmt; cargo clippy --all-targets; cargo test
powershell -File scripts\package.ps1     # release zip and its SHA-256
```

## License

Not chosen yet. Until it is, all rights are reserved.
