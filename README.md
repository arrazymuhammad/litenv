<p align="center">
  <img src="assets/logo.svg" width="96" height="96" alt="LitEnv logo">
</p>

<h1 align="center">LitEnv</h1>

<p align="center">
  A small local development environment for Windows and Linux.<br>
  PHP sites on <code>.test</code> domains with HTTPS, databases, Node, Go and Python, from one command.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#first-site">First site</a> ·
  <a href="#the-right-php-in-every-folder">PHP per folder</a> ·
  <a href="docs/GUIDE.md">Guide</a> ·
  <a href="docs/PANDUAN.md">Panduan (Bahasa Indonesia)</a> ·
  <a href="README.id.md">README Bahasa Indonesia</a>
</p>

https://github.com/user-attachments/assets/0bd1f0b3-e133-4750-99b8-4471f48892da

![The LitEnv dashboard: projects with switches on the left, one project's litenv.toml on the right with the state of each line](docs/images/dashboard.png)

The same projects in the terminal, with `litenv tui`:

![litenv tui: the project list, the details of one project and the log of its queue worker](docs/images/tui.png)

LitEnv is an alternative to Laragon that you drive from a terminal, a page in your browser, or an AI
agent. It is built for agents from the start: an MCP server and a skill come with it. Each project
describes itself in a `litenv.toml` file that you can commit with the code.

**Version 0.1.1.** `litenv path` (PHP and Composer in every folder) now works on Linux too, `litenv share`
is verified there, and the whole Linux port is now tested on six distributions, not just Debian/Ubuntu.

## The right PHP in every folder

`php` and `composer` in your terminal follow the `litenv.toml` of the folder you are in. It works like a
Python virtual environment, with nothing to activate:

```powershell
cd C:\code\old-shop; php -v     # PHP 8.2
cd C:\code\new-shop; php -v     # PHP 8.4
```

Outside a project you get the newest PHP you installed. If a project asks for a version you do not have,
you get the command that installs it, never a different PHP. Works on Windows and Linux;
[how to manage it](docs/GUIDE.md#php-and-composer-in-any-terminal).

## What you get

- **A domain with HTTPS per project.** `https://myapp.test`, with a local certificate authority you trust once.
- **A PHP version per project.** One project on 8.4 and another on 8.2, running at the same time, in the
  browser and in your terminal.
- **nginx, or Apache for `.htaccess`.** Both kinds of project run side by side on ports 80 and 443.
- **Databases and services.** MariaDB, MySQL, PostgreSQL, Redis, Meilisearch and Mailpit.
- **Apps with their own server.** Go, Node, Vite and Python get the same domain, WebSockets included.
- **Background processes.** Queue workers and the like start with the site and restart if they crash.
- **A public link when you need one.** `litenv share` opens a temporary Cloudflare address.
- **Downloads on demand.** `litenv up` fetches what the project asks for and checks its SHA-256.
- **Ready for AI agents.** A skill installed with the program, an MCP server, and `--json` output.

## Install

### Windows

Windows 10 or 11, with the latest
[Microsoft Visual C++ runtime (x64)](https://aka.ms/vc14/vc_redist.x64.exe), which PHP needs. An older
one stops `litenv up` with "php.exe does not run". In PowerShell:

```powershell
irm https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.ps1 | iex
```

The script downloads the newest release, checks its SHA-256 and installs it for your user, without
administrator rights. Open a new terminal afterwards. Later, `litenv self-update` gets a newer release.

The installer also puts [`php` and `composer`](#the-right-php-in-every-folder) on your PATH. Composer
appears after `litenv install composer`. If another PHP is there already (Laragon, XAMPP), it stays the one
that runs until you say `litenv path enable`.

<details>
<summary>Install by hand, or build from source</summary>

Download the zip from [Releases](https://github.com/arrazymuhammad/litenv/releases), unpack it, and run
this in that folder:

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1
```

To build it yourself you need [Rust](https://rustup.rs) and the MSVC Build Tools (C++ workload).
`cargo build --release` gives `target\release\litenv.exe`.

</details>

The exe is not code-signed, so Windows may warn about it. The SHA-256 of each zip is published next to it.

### Linux

Made for Debian and Ubuntu. PHP, nginx, the databases, Redis, Python and Git come from your
distribution, so install what you need first:

```bash
sudo apt install php-cgi php-cli php-curl php-mbstring php-xml php-zip php-mysql \
    nginx mariadb-server curl libnss3-tools
sudo apt install postgresql php-pgsql redis-server git python3 python3-venv python3-pip   # if wanted
```

LitEnv starts its own copies, so turn off the system services you installed, and allow ports 80 and 443,
because LitEnv does not run as root:

```bash
sudo systemctl disable --now nginx mariadb postgresql redis-server
echo net.ipv4.ip_unprivileged_port_start=80 | sudo tee /etc/sysctl.d/50-litenv.conf && sudo sysctl --system
curl -fsSL https://raw.githubusercontent.com/arrazymuhammad/litenv/main/scripts/get.sh | sh
```

It installs into `~/.local/bin`. PHP extensions come from `apt`; `up` and `doctor` name the package when
one is missing. The tray icon, Apache and MySQL are Windows only for now.

## First site

In a folder with `index.php` or `public/index.php`:

```sh
litenv init       # writes litenv.toml
litenv trust      # once: trust the local certificate authority
litenv up         # downloads PHP and nginx the first time (about 40 MB)
```

Open `https://myapp.test`, named after your folder. Editing the hosts file may ask for administrator
permission on Windows, or `sudo` on Linux. `litenv down` stops the project.

Prefer buttons? `litenv ui` opens the dashboard in your browser.

## litenv.toml

```toml
name = "myapp"
domain = "myapp.test"
root = "public"

[php]
version = "8.4"

[db]
engine = "mariadb"

[processes]
queue = "php artisan queue:work"

[services]
mailpit = true
```

After editing it, run `litenv restart`. [All the settings](docs/GUIDE.md#litenvtoml).

## Commands

| To | Run |
|---|---|
| start, stop, restart a project | `litenv up`, `down`, `restart` |
| change PHP (restarts a running site) | `litenv use php 8.3` |
| serve every folder inside a folder | `litenv park C:\www` |
| create a Laravel or WordPress app | `litenv new laravel shop` |
| create and back up a database | `litenv db create`, `litenv db backup` |
| run a command with the project's tools | `litenv run node -v` |
| `php` and `composer` in every terminal, per project | `litenv path enable`, `disable`, `status` |
| see what runs, and why it failed | `litenv ps`, `litenv logs`, `litenv doctor` |
| open the dashboard | `litenv ui`, `litenv tui`, `litenv tray` |

`litenv help` lists the rest. The [guide](docs/GUIDE.md) covers phpMyAdmin, Apache, sharing, Redis and
other apps.

## How it works

```mermaid
flowchart LR
    B[Browser] -->|"https://*.test"| N["nginx<br>ports 80, 443"]
    N -->|FastCGI| P["php-cgi workers<br>one set per project"]
    N -->|proxy| A["Apache<br>for .htaccess projects"]
    N -->|proxy| G["your app<br>Go, Node, Vite..."]
    A -->|FastCGI| P
```

LitEnv has no daemon you have to keep open. It starts the servers, watches PHP and your processes, and
they keep running after you close the terminal. Everything listens on 127.0.0.1.

## Coming from Laragon

```powershell
litenv import laragon --root C:\laragon                       # show the plan
litenv import laragon --root C:\laragon --apply --databases   # write litenv.toml, dump MySQL
```

| | LitEnv | Laragon |
|---|---|---|
| Interface | command line, local web page, tray icon, JSON, MCP | window and tray |
| Project config | `litenv.toml` in the repo | app settings and generated vhosts |
| `php` in the terminal | the version of the folder you are in | the version selected in the app |
| Services | keep running after the terminal closes | run while the app does |
| Web server | nginx or Apache, both at once | Apache or nginx |

## For AI agents

Commands do not stop to ask questions (the `tui` dashboard is the exception, and it is for people).
`--json` returns one object, errors carry a stable `code`, and `litenv schema` describes each output.

**Skill.** The installer writes a `litenv` skill into `~/.claude/skills` and `~/.agents/skills` when you
have an agent that uses them, so the agent knows the commands, the `litenv.toml` format and what to ask
you about first. `self-update` keeps it current. To do it yourself:

```sh
litenv skill install     # or: litenv skill show, litenv skill remove
```

**MCP server.** This registers it in the current folder:

```sh
litenv mcp --install claude-code    # or cursor, vscode
```

## Limitations

- Windows and most Linux distributions (tested on Debian, Fedora, Arch, openSUSE, Rocky Linux and Alpine).
  No macOS. On Linux there is no tray icon, Apache or MySQL.
- For local development: database accounts have no password.
- No wildcard subdomains, because the hosts file has no wildcards.
- Redis is a community build on Windows (the distribution's own package on Linux), and PHP has no `redis`
  extension in either, use Predis.
- Only PHP workers, your app and your `[processes]` are restarted after a crash. `litenv up` starts the rest.
- PostgreSQL cannot create its data folder when the path to your user folder has letters outside plain
  ASCII (`C:\Users\José`). Set `LITENV_HOME` to a folder such as `D:\litenv` in that case.

## Contributing

```powershell
cargo fmt; cargo clippy --all-targets; cargo test
powershell -File scripts\package.ps1     # release zip and its SHA-256
```

The dashboard is in `src/ui/`: plain HTML, CSS and JavaScript, no build step. Report security problems
privately, as [SECURITY.md](SECURITY.md) says.

## License

[MIT](LICENSE)
