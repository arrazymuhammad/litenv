# LitEnv

A small local development environment for Windows: PHP sites on `.test` domains with HTTPS, MariaDB and
PostgreSQL, Node, Python and more, from one command-line program. An alternative to Laragon that is
driven by a terminal, a page in your browser, or an AI agent.

**Status:** not released yet. You build it from source.

## Quick start

You need Windows 10 or 11 and, to build, [Rust](https://rustup.rs) with the MSVC Build Tools (C++
workload). The build takes a minute or two.

```powershell
git clone https://github.com/arrazymuhammad/litenv
cd litenv
cargo build --release
$env:Path = "$PWD\target\release;$env:Path"    # this terminal only

cd C:\code\myapp        # a folder with index.php or public\index.php
litenv init             # writes litenv.toml: domain, web root, PHP version
litenv doctor --fix     # downloads what the project needs (PHP and nginx, about 40 MB)
litenv trust            # once: click Yes to trust the local CA, for https
litenv up               # click Yes to add myapp.test to the hosts file
```

Open `https://myapp.test`. The first `up` of each project asks for the hosts file; later ones do not.
`litenv down` stops the project, `litenv down --all` everything.

Prefer buttons? `litenv ui` opens a page in your browser with your projects: start, stop, logs, databases
and checks. It runs only while that command does; your sites keep running after you close it.

- To have `litenv` in every terminal, copy the exe there with
  `Copy-Item scripts\install.ps1 target\release; powershell -ExecutionPolicy Bypass -File target\release\install.ps1`
  from the repo folder, then open a new terminal.
- PHP needs Microsoft's Visual C++ runtime, which most PCs have. `litenv doctor` tells you when it is missing
  and where to get it.
- Something else holding port 80 (Laragon, IIS, Apache)? `litenv doctor` names it.
- Skipped `litenv trust`? The site is on `http://myapp.test`.

### A folder full of projects

```powershell
litenv park C:\www --dry-run    # show what would be served
litenv park C:\www              # each subfolder on https://<name>.test
```

It writes a `litenv.toml` into the folders that have none, and asks for the hosts file once. Run it again
after you add a project.

### phpMyAdmin

```powershell
litenv install mariadb          # or mysql
litenv install phpmyadmin       # https://phpmyadmin.test
```

It logs in by itself: the database has no password and listens on this PC only. Run the command again to
start it; `litenv down --all` stops it.

### A new Laravel app

With PHP, nginx and Composer installed, `litenv new laravel shop` does the steps below in one go.

```powershell
litenv install php 8.4
litenv install composer
cd C:\code
litenv run composer create-project laravel/laravel shop    # takes a few minutes
cd shop
litenv init
litenv doctor --fix
litenv up
```

Outside a project `litenv run` uses the newest PHP you installed.

## Database

```powershell
litenv install mariadb
litenv use mariadb 12.3     # or: litenv install postgres; litenv use postgres 19
litenv up
litenv db create            # named after the project
```

`mysql` works the same way (`litenv install mysql; litenv use mysql 8.4`). MariaDB and MySQL share port
3306, so only one of them runs at a time.

User `root` (MariaDB, MySQL) or `postgres` (PostgreSQL), no password, on 127.0.0.1.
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
write_env = true            # `db create` fills DB_* in .env (the project's own database)

[tools]
node = "24"

[processes]
queue = "php artisan queue:work"

[services]
mailpit = true              # inbox on http://127.0.0.1:8025
redis = true                # 127.0.0.1:6379, no password (`litenv install redis`)
```

`litenv run <command>` runs a command with the project's PHP, Node, Composer and so on in front of PATH.
`litenv env --shell powershell|cmd|bash` prints the lines that do the same for your shell.

## New apps

`litenv new laravel shop` and `litenv new wordpress blog` create the app in a folder of that name and
bring it up. WordPress gets its own database and `wp-config.php`; you pick the site title and admin
account in the browser. The WordPress release is a reviewed one with a pinned SHA-256; WordPress
updates itself from there.

## Tray icon

`litenv tray` puts an icon next to the clock: open the dashboard, start, stop and open each project,
or stop everything. `litenv tray --stop` closes it. Your sites do not depend on it.

## Sharing a site

```
litenv install cloudflared
litenv share          # in a project that is up: prints an https://….trycloudflare.com address
litenv share --stop
```

Anyone with the address can open the site until you stop it, or until `litenv down`. It uses a
[Cloudflare quick tunnel](https://developers.cloudflare.com/tunnel/get-started/quick-tunnels/): no
account, a new address every time, for testing only. Only that one site is reachable, and phpMyAdmin
is refused. Turn off `APP_DEBUG` first. WordPress keeps sending visitors to its `.test` address,
because that address is stored in its database.

## Redis

Redis has no official Windows build, so `litenv install redis` takes the community build from
[redis-windows](https://github.com/redis-windows/redis-windows) and checks the SHA-256 GitHub lists
for it. PHP for Windows ships without the `redis` extension; in Laravel use Predis instead:
`composer require predis/predis`, then `REDIS_CLIENT=predis` in `.env`.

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
| Interface | command line, local web page, JSON, MCP | window and tray |
| Project config | `litenv.toml` in the repo | app settings and generated vhosts |
| Services | keep running after the terminal closes | run while the app does |
| Web server | nginx | Apache or nginx |

[EnvKit](https://laravel-news.com/envkit-a-local-development-stack-for-laravel-on-windows-and-macos)
is another alternative: a free desktop app for Windows and macOS (beta, as of December 2026) that also
has an MCP server. Pick it if you want a desktop app; LitEnv is built for a terminal or an agent first.

## Limitations

- Windows only.
- nginx only: no Apache or Caddy, so `.htaccess` rules are ignored.
- Redis is a community build; PHP has no `redis` extension here (use Predis).
- A crashed service is not restarted; `litenv up` starts it again.
- Database accounts have no password. Local development only.
- The hosts file has no wildcards, so no wildcard subdomains.
- Firefox HTTPS trust is untested.
- PostgreSQL cannot create its data folder when the path to your user folder has letters outside plain
  ASCII (`C:\Users\José`). Set `LITENV_HOME` to a plain folder such as `D:\litenv` in that case.

## Development

```powershell
# the page of `litenv ui` is src/ui/: plain HTML, CSS and JavaScript, no build step
cargo fmt; cargo clippy --all-targets; cargo test
powershell -File scripts\package.ps1     # release zip and its SHA-256
```

## License

[MIT](LICENSE)
