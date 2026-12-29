# LitEnv

A small local development environment for Windows: PHP sites on `.test` domains with HTTPS, MariaDB and
PostgreSQL, Node, Python and more, from one command-line program. An alternative to Laragon that is
driven by a terminal, a page in your browser, or an AI agent.

**Status:** 0.1.0, the first release.

## Install

You need Windows 10 or 11. In PowerShell:

```powershell
irm https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.ps1 | iex
```

It downloads the newest release, checks its SHA-256 and installs it. To do that by hand, download the zip
from [Releases](https://github.com/arrazymuhammad/litenv/releases), unpack it, and in that folder run:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1
```

It copies `litenv.exe` into your user folder and adds it to your PATH, without administrator rights.
Open a new terminal afterwards. The exe is not code-signed, so Windows may warn about it; the SHA-256 of
the zip is published next to it.

To build from source instead, you need [Rust](https://rustup.rs) with the MSVC Build Tools (C++
workload): `cargo build --release` gives `target\release\litenv.exe`.

## Update

```powershell
litenv self-update --check    # is there a newer release?
litenv self-update            # download it, check its SHA-256, replace litenv.exe
```

`litenv upgrade` is the same command. Running sites keep running; open `tray` and `ui` again to get the
new version. Nothing updates by itself. PHP and the other tools are updated with `litenv install`, for
example `litenv install php 8.3` for the newest 8.3.

## Quick start

```powershell
cd C:\code\myapp        # a folder with index.php or public\index.php
litenv init php8.3      # writes litenv.toml: domain, web root, PHP version
litenv trust            # once: click Yes to trust the local CA, for https
litenv up               # downloads PHP and nginx the first time (about 40 MB); click Yes for the hosts file
```

Open `https://myapp.test`. The first `up` of each project asks for the hosts file; later ones do not.
`litenv down` stops the project, `litenv down --all` everything.

Prefer buttons? `litenv ui` opens a page in your browser with your projects: start, stop, logs, databases
and checks. It runs only while that command does; your sites keep running after you close it.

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

## Apache and .htaccess

nginx is the default and ignores `.htaccess`. For a project that needs it:

```powershell
litenv init --server apache     # or add: server = "apache" to litenv.toml
litenv up                       # downloads Apache the first time (about 15 MB)
```

PHP, HTTPS, `share` and the other commands work the same. One web server runs at a time: with Apache up,
projects without a `server` line are served by it too, and a project that asks for the other one needs
`litenv down --all` first. The build comes from [Apache Lounge](https://www.apachelounge.com/), since the
Apache project publishes none for Windows. Apache support is new in this release.

## Node, Go and other apps

A program with its own web server gets the same `.test` domain and HTTPS:

```powershell
cd C:\code\api
litenv init --app "go run ."
litenv up                     # https://api.test
```

`up` picks a free port, starts the program with it in `PORT`, and passes the domain on to it, WebSockets
included. If your program takes the port as an argument, write `{port}`:

```toml
[app]
command = "npm run dev -- --port {port} --strictPort"    # Vite
# port = 3000                                            # a fixed port instead of a free one
```

The program has to read that port: a Go program does it with `os.Getenv("PORT")`. It keeps running after
the terminal is closed; `litenv logs app-<domain>` shows its output, `litenv down` stops it. It is not
restarted when it crashes: run `litenv up` again. Vite is told to accept the domain. `litenv install go`
or `node`, then `litenv use`, pins a version; otherwise the one on your PATH is used.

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
# server = "apache"         # for .htaccess; the default is nginx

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
| Interface | command line, local web page, tray icon, JSON, MCP | window and tray |
| Project config | `litenv.toml` in the repo | app settings and generated vhosts |
| Services | keep running after the terminal closes | run while the app does |
| Web server | nginx or Apache | Apache or nginx |

[EnvKit](https://laravel-news.com/envkit-a-local-development-stack-for-laravel-on-windows-and-macos)
is another alternative: a free desktop app for Windows and macOS (beta, as of December 2026) that also
has an MCP server. Pick it if you want a desktop app; LitEnv is built for a terminal or an agent first.

## Limitations

- Windows only.
- One web server at a time: nginx and Apache sites do not run side by side. No Caddy.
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
