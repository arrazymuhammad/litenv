# LitEnv guide

Everything the commands do. For installing and a first site, start at the [README](../README.md).

## Update

```powershell
litenv self-update --check    # is there a newer release?
litenv self-update            # download it, check its SHA-256, replace litenv.exe
```

`litenv upgrade` is the same command. Running sites keep running; open `tray` and `ui` again to get the
new version. Nothing updates by itself. PHP and the other tools are updated with `litenv install`, for
example `litenv install php 8.3` for the newest 8.3.

## Quick start

Panduan dalam bahasa Indonesia: [PANDUAN.md](PANDUAN.md).

```powershell
cd C:\code\myapp        # a folder with index.php or public\index.php
litenv init php8.3      # writes litenv.toml: domain, web root, PHP version
litenv trust            # once: click Yes to trust the local CA, for https
litenv up               # downloads PHP and nginx the first time (about 40 MB); click Yes for the hosts file
```

Open `https://myapp.test`. The first `up` of each project asks for the hosts file; later ones do not.
`litenv down` stops the project, `litenv down --all` everything.

Prefer buttons? `litenv ui` opens a page in your browser with your projects: start, stop, logs, databases
and checks. It keeps running after you close the terminal; `litenv ui --stop` closes it.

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

## php and composer in any terminal

The installer puts `php` and `composer` on your PATH. In a project folder (or below it) they run the
version in its `litenv.toml`, with its `php.ini` settings; elsewhere the newest PHP you installed. It is
like a Python virtual environment that needs no activating:

```powershell
cd C:\code\old-shop; php -v     # 8.2, as its litenv.toml says
cd C:\code\new-shop; php -v     # 8.4
```

`composer` appears after `litenv install composer`. A version the project wants and you do not have is an
error that names the command, never a different PHP.

Another PHP on your PATH (Laragon, XAMPP) stays first: `litenv path status` shows which one runs.

```powershell
litenv path enable      # LitEnv's comes first
litenv path disable     # take it off PATH again
```

Windows searches the system PATH before yours, so a PHP listed there has to be removed there. Open a new
terminal after a change, and restart VS Code for its terminals. `install.ps1 -NoPhpPath` installs without
it.

On Linux, `path enable` symlinks `php`/`composer` (composer only while one is installed) and adds one line
to `~/.bashrc`, and to `~/.zshrc` or a fish `conf.d` file only if you already use that shell. `disable`
removes exactly those lines. Open a new terminal after either.

```bash
cd ~/code/old-shop; php -v      # 8.2, as its litenv.toml says
cd ~/code/new-shop; php -v      # 8.4
litenv path enable
litenv path disable
```

## Apache and .htaccess

nginx is the default and ignores `.htaccess`. For a project that needs it:

```powershell
litenv init --server apache     # or add: server = "apache" to litenv.toml
litenv up                       # downloads Apache the first time (about 15 MB)
```

PHP, HTTPS, `share` and the other commands work the same, and Apache and nginx sites run side by side.
nginx keeps ports 80 and 443 and passes the domain of an Apache project on to Apache, which listens on
ports of its own on 127.0.0.1, so no URL carries a port. After adding or removing the `server` line, run
`litenv restart` in that project; the others stay up. The build comes from
[Apache Lounge](https://www.apachelounge.com/), since the Apache project publishes none for Windows.
Apache support is new in this release.

PHP runs through `php-cgi`, not as `mod_php`, so `php_value` and `php_flag` lines in `.htaccess` make Apache
answer with error 500. Remove them, or wrap them in `<IfModule mod_php.c>`, and put the settings in
`[php] ini` in `litenv.toml`, or in a `.user.ini` file in the web folder.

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
the terminal is closed; `litenv logs app-<domain>` shows its output, `litenv down` stops it. If it
crashes it is started again. Vite is told to accept the domain. `litenv install go`
or `node`, then `litenv use`, pins a version; otherwise the one on your PATH is used.

## When something stops

PHP, your `[processes]` and your app are started again if they exit on their own, up to 5 times in two
minutes. `litenv logs watcher` says what happened. After a restart of the PC, run `litenv up` (or use
`litenv autostart enable`).

A PHP site runs one worker, so it handles one request at a time. That is enough for most development. A
page that calls its own site, or many slow requests at once, needs more:

```toml
[php]
workers = 4
```

## Database

```powershell
litenv install mariadb
litenv db create            # named after the project
litenv up
```

`db create` adds `[db]` to `litenv.toml` when it is missing, so `up` starts the server from then on, and
`init` adds it by itself when `.env` says `mysql`, `mariadb` or `pgsql`. A new Laravel app has
`DB_CONNECTION=sqlite`: `litenv db create --write-env` points its `.env` at the new database; without the
flag the lines to change are printed and the file is left alone. For another server:
`litenv install postgres; litenv use postgres 19`.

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
meilisearch = true          # http://127.0.0.1:7700, no master key
```

A `[processes]` command written as text is split on spaces; no shell is involved. For an argument that
contains a space, use a list: `beat = ["sh", "-c", "while true; do date; sleep 5; done"]`.

**Linux and MariaDB:** where the system confines MariaDB with AppArmor (Ubuntu), the first database
start fails with `Permission denied`. The error message prints the two `sudo` commands that allow
LitEnv's folders; run them once. LitEnv does not change a security policy on its own.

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

## Dashboards

`litenv ui` opens a page in your browser, at `http://litenv.localhost:7390`: every project with a switch, and its `litenv.toml` with what
each line is doing. `litenv tui` is the same inside the terminal, driven with the keyboard (`f` opens the
project folder, `v` opens it in VS Code). `litenv tray`
puts an icon next to the clock.

```text
▙▘ litenv 0.1.1  2 up · 0 failed · 1 off    ● mariadb 3306   ● meilisearch 7700   ● nginx 80
───────────────────────────────────────────────────────────────────────────────────────
●  shop      PHP 8.4 · mariadb 12.3   shop.test      │ shop
●  webapi    app :3100                webapi.test    │ url   http://shop.test
○  blog      PHP 8.4                  blog.test      │ ● php-shop.test-1 :9000
                                                     │ ● proc-shop.test-queue
                                                     │ $ litenv down
 log: proc-shop.test-queue ────────────────────────────────────────────────────────────
12:14:52 waiting for jobs
↑↓ select   s start   x stop   r restart   o open   l next log   q quit
```

## Meilisearch

`meilisearch = true` starts the community edition on `http://127.0.0.1:7700` in development mode,
with analytics off and no master key. In Laravel Scout set `MEILISEARCH_HOST=http://127.0.0.1:7700`.
The download is about 335 MB. Data is kept per minor version (`data\meilisearch\1.60`), so after an
upgrade to a new minor version the database starts empty: import your records again.

## For AI agents

The installer writes the LitEnv skill for the agents it finds (`install.ps1 -NoSkill` skips that).
`litenv skill install`, `remove` and `show` manage it by hand; a `litenv` skill of your own is left
alone.

Every command is non-interactive and takes `--json`; errors carry a stable `code`, and `litenv schema`
describes each output. `litenv mcp --install claude-code` (or `cursor`, `vscode`) registers LitEnv's MCP
server in the current folder.

## Coming from Laragon

```powershell
litenv import laragon --root C:\laragon                       # show the plan
litenv import laragon --root C:\laragon --apply --databases   # write litenv.toml, dump MySQL
```

With `--apply`, `--databases` also loads the dumps into LitEnv's MariaDB (run `litenv install mariadb` first).
Laragon's MySQL and LitEnv both use port 3306, so the first run dumps; stop Laragon and run the same command
again to load them. A database that already has tables is left alone, and Laragon's data folder is never used.
