mod about;
mod config;
mod db;
mod dbcmd;
mod doctor;
mod dotenv;
mod error;
mod globalphp;
mod hosts;
mod import;
mod install;
mod mcp;
mod newapp;
mod park;
mod paths;
mod phpmyadmin;
mod proc;
mod projects;
mod registry;
mod runtime;
mod runtimes;
mod schema;
mod selfupdate;
mod services;
mod share;
mod skill;
mod stack;
mod system;
#[cfg(unix)]
mod system_tools;
mod tls;
mod tray;
mod tui;
mod ui;
mod watch;
mod web;
mod webconf;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// LitEnv: lightweight, AI-friendly local dev environment.
#[derive(Parser)]
#[command(name = "litenv", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a litenv.toml in the current directory
    Init {
        /// PHP version for this project, like `php8.2` or `php 8.2`. An existing litenv.toml gets the new version
        #[arg(num_args = 0..=2, value_name = "PHP")]
        php: Vec<String>,
        /// Web server: nginx (default) or apache, for projects that need .htaccess
        #[arg(long)]
        server: Option<String>,
        /// For a Node, Go or other program with its own port: the command that starts it
        #[arg(long)]
        app: Option<String>,
        /// Overwrite an existing litenv.toml
        #[arg(long)]
        force: bool,
    },
    /// Check ports, hosts file permission, and home directory
    Doctor {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
        /// Also apply the safe fixes: install missing tools of this project, clear dead services
        #[arg(long)]
        fix: bool,
    },
    /// Trust the LitEnv CA so https://*.test works (once; asks for confirmation or sudo)
    Trust {
        #[arg(long)]
        json: bool,
    },
    /// Remove the LitEnv CA from the trusted roots
    Untrust {
        #[arg(long)]
        json: bool,
    },
    /// Show LitEnv home, installed tools, and the current project config
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Map the current project's domain to 127.0.0.1 in the hosts file
    Link {
        /// Print what would change without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the current project's domain from the hosts file
    Unlink {
        #[arg(long)]
        dry_run: bool,
    },
    /// Download and install a tool (SHA-256 verified), e.g. `litenv install php 8.3`
    Install {
        /// Tool name (see --list)
        tool: Option<String>,
        /// Version or series, e.g. 8.3, 22, 12.3.4. Default: newest stable/LTS
        version: Option<String>,
        /// List installable tools
        #[arg(long)]
        list: bool,
        /// Resolve and show the source and checksum without downloading
        #[arg(long)]
        dry_run: bool,
        /// phpMyAdmin only: do not touch the hosts file (no UAC prompt)
        #[arg(long)]
        no_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove an installed tool version, e.g. `litenv uninstall php 8.3`
    Uninstall {
        /// Tool name
        tool: String,
        /// Installed version or series; must match exactly one installed version
        version: String,
        /// Show what would be removed without deleting
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Pin a tool version for this project in litenv.toml, e.g. `litenv use php 8.3`
    Use {
        /// php, mariadb, mysql, postgres or a runtime such as node or python
        tool: String,
        /// Installed version or series. Default: a database is not pinned, anything else takes the
        /// newest installed
        version: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Start this project: php-cgi workers, nginx, and the hosts entry
    Up {
        /// Do not touch the hosts file (no UAC prompt); reach the site with a Host header instead
        #[arg(long)]
        no_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Create a new app in ./<name> and bring it up, e.g. `litenv new wordpress blog`
    New {
        /// laravel or wordpress
        #[arg(value_parser = ["laravel", "wordpress"])]
        kind: String,
        name: String,
        /// Do not touch the hosts file (no UAC prompt)
        #[arg(long)]
        no_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Serve every project folder inside a folder, each on <name>.test
    Park {
        /// Default: the current folder
        folder: Option<std::path::PathBuf>,
        /// Only show what would be served
        #[arg(long)]
        dry_run: bool,
        /// Do not touch the hosts file (no UAC prompt)
        #[arg(long)]
        no_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Give this site a public https address (Cloudflare quick tunnel)
    Share {
        /// End the public address
        #[arg(long)]
        stop: bool,
        #[arg(long)]
        json: bool,
    },
    /// Stop this project's services (nginx stops when no project is left)
    Down {
        /// Stop every project and nginx
        #[arg(long)]
        all: bool,
        /// Also remove the hosts entry: this project's, or with --all every one LitEnv added (needs UAC or sudo)
        #[arg(long)]
        unlink: bool,
        #[arg(long)]
        json: bool,
    },
    /// Down, then up
    Restart {
        #[arg(long)]
        no_hosts: bool,
        #[arg(long)]
        json: bool,
    },
    /// Open LitEnv in the browser: projects, logs, databases and checks
    Ui {
        /// Close it
        #[arg(long)]
        stop: bool,
        /// Serve from this process
        #[arg(long, hide = true)]
        foreground: bool,
        /// Default: 7390, or any free port when that is taken
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Only print the address
        #[arg(long)]
        no_open: bool,
        #[arg(long)]
        json: bool,
    },
    /// The dashboard inside this terminal (for people; scripts use `projects --json`)
    Tui,
    /// Put an icon next to the clock with a menu for your sites
    Tray {
        /// Close the icon
        #[arg(long)]
        stop: bool,
        /// Run the icon in this process
        #[arg(long, hide = true)]
        foreground: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the projects LitEnv knows and what is running
    Projects {
        #[command(subcommand)]
        action: Option<projects::Action>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Model Context Protocol server over stdio, for AI agents
    Mcp {
        /// Instead of serving: register with claude-code, cursor or vscode (config in this folder)
        #[arg(long)]
        install: Option<String>,
        #[arg(long, requires = "install")]
        dry_run: bool,
        #[arg(long, requires = "install")]
        json: bool,
    },
    /// The LitEnv skill for AI agents: install it, remove it or print it
    Skill {
        #[command(subcommand)]
        action: skill::Action,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Run a command with this project's runtimes on PATH, e.g. `litenv run php -v`
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Print the shell lines that put this project's runtimes on PATH
    Env {
        #[arg(long, default_value = "powershell")]
        shell: String,
        #[arg(long)]
        json: bool,
    },
    /// `php` and `composer` for every terminal, following each project's version
    Path {
        #[command(subcommand)]
        action: globalphp::Action,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Create, list, drop, back up and restore databases
    Db {
        #[command(subcommand)]
        action: dbcmd::Action,
        /// mariadb, mysql or postgres. Default: `[db] engine` in litenv.toml
        #[arg(long, global = true)]
        engine: Option<String>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// List LitEnv services and whether they are running
    Ps {
        #[arg(long)]
        json: bool,
    },
    /// Show a service log (default: nginx-error); names come from `litenv ps` or the logs folder
    Logs {
        /// e.g. nginx-error, nginx-access, nginx, php-myapp.test-1
        name: Option<String>,
        /// How many lines
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// Keep printing new lines
        #[arg(short, long)]
        follow: bool,
    },
    /// Bring projects over from another tool: `litenv import laragon`
    Import {
        /// laragon
        #[arg(value_parser = ["laragon"])]
        source: String,
        /// The Laragon folder
        #[arg(long, default_value = r"C:\laragon")]
        root: std::path::PathBuf,
        /// Write litenv.toml files (without it, only show the plan)
        #[arg(long)]
        apply: bool,
        /// Also dump the databases of the running MySQL; with --apply, load them into LitEnv's MariaDB
        #[arg(long)]
        databases: bool,
        #[arg(long, default_value_t = 3306)]
        port: u16,
        #[arg(long)]
        json: bool,
    },
    /// Start projects when you log in
    Autostart {
        #[command(subcommand)]
        action: system::Autostart,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Remove LitEnv's services, hosts entries, CA and files (shows the plan without --yes)
    Purge {
        #[arg(long)]
        yes: bool,
        /// Also delete databases and backups
        #[arg(long)]
        data: bool,
        #[arg(long)]
        json: bool,
    },
    /// JSON Schema of a --json output, e.g. `litenv schema db create` (none: all of them)
    Schema { command: Vec<String> },
    /// Replace LitEnv with the newest release (SHA-256 checked)
    #[command(name = "self-update", visible_alias = "upgrade")]
    SelfUpdate {
        /// Only say whether there is a newer release
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },
    /// Internal: restarts programs that stop on their own; `up` starts it, `down` ends it
    #[command(hide = true)]
    Watch,
    /// Internal: elevated hosts-file edit started by link/unlink after the UAC prompt
    #[command(hide = true)]
    HostsApply {
        action: String,
        #[arg(required = true)]
        domains: Vec<String>,
    },
}

fn main() {
    // A copy of this program named php.exe or composer.exe: every argument is the program's.
    if let Some(tool) = globalphp::shim_name() {
        globalphp::shim(tool);
    }
    // Ahead of clap, which only knows how to print the one line.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let version = |a: &String| a == "--version" || a == "-V";
    match args.as_slice() {
        [a] if version(a) => return about::run(false),
        [a, b] if version(a) && b == "--json" => return about::run(true),
        _ => {}
    }
    let cli = Cli::parse();
    let json = matches!(
        &cli.command,
        Command::Doctor { json: true, .. }
            | Command::Status { json: true }
            | Command::Trust { json: true }
            | Command::Untrust { json: true }
            | Command::Install { json: true, .. }
            | Command::Uninstall { json: true, .. }
            | Command::Use { json: true, .. }
            | Command::Up { json: true, .. }
            | Command::Down { json: true, .. }
            | Command::Park { json: true, .. }
            | Command::Share { json: true, .. }
            | Command::Tray { json: true, .. }
            | Command::New { json: true, .. }
            | Command::Restart { json: true, .. }
            | Command::Ps { json: true }
            | Command::Db { json: true, .. }
            | Command::Path { json: true, .. }
            | Command::Env { json: true, .. }
            | Command::Ui { json: true, .. }
            | Command::Projects { json: true, .. }
            | Command::Mcp { json: true, .. }
            | Command::Skill { json: true, .. }
            | Command::Autostart { json: true, .. }
            | Command::Purge { json: true, .. }
            | Command::SelfUpdate { json: true, .. }
            | Command::Import { json: true, .. }
    );
    if let Err(e) = run(cli) {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "ok": false,
                    "error": format!("{e:#}"),
                    "code": error::code_of(&e),
                })
            );
        } else {
            eprintln!("error: {e:#}");
        }
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Init {
            php,
            server,
            app,
            force,
        } => config::init(&php, server.as_deref(), app.as_deref(), force),
        Command::Doctor { json, fix } => doctor::run(json, fix),
        Command::Status { json } => config::status(json),
        Command::Trust { json } => tls::trust(json),
        Command::Untrust { json } => tls::untrust(json),
        Command::Link { dry_run } => hosts::link(dry_run),
        Command::Unlink { dry_run } => hosts::unlink(dry_run),
        Command::Install {
            tool,
            version,
            list,
            dry_run,
            no_hosts,
            json,
        } => match tool {
            _ if list => install::list(json),
            Some(t) => install::run(&t, version.as_deref(), dry_run, !no_hosts, json),
            None => {
                anyhow::bail!("give a tool name, or use --list (e.g. `litenv install php 8.3`)")
            }
        },
        Command::Uninstall {
            tool,
            version,
            dry_run,
            json,
        } => install::uninstall(&tool, &version, dry_run, json),
        Command::Use {
            tool,
            version,
            json,
        } => config::use_version(&tool, version.as_deref(), json),
        Command::Up { no_hosts, json } => stack::up(!no_hosts, json),
        Command::Down { all, unlink, json } => stack::down(all, unlink, json),
        Command::Restart { no_hosts, json } => stack::restart(!no_hosts, json),
        Command::New {
            kind,
            name,
            no_hosts,
            json,
        } => newapp::create(&kind, &name, !no_hosts, json),
        Command::Park {
            folder,
            dry_run,
            no_hosts,
            json,
        } => park::run(folder.as_deref(), dry_run, !no_hosts, json),
        Command::Share { stop, json } => share::run(stop, json),
        Command::Ps { json } => stack::ps(json),
        Command::Import {
            source: _,
            root,
            apply,
            databases,
            port,
            json,
        } => import::laragon(
            import::Options {
                root,
                apply,
                databases,
                port,
            },
            json,
        ),
        Command::Autostart { action, json } => system::autostart(action, json),
        Command::Purge { yes, data, json } => system::purge(yes, data, json),
        Command::SelfUpdate { check, json } => selfupdate::run(check, json),
        Command::Schema { command } => schema::run(&command),
        Command::Ui {
            stop,
            foreground,
            port,
            no_open,
            json,
        } => ui::run(port, !no_open, stop, foreground, json),
        Command::Tray {
            stop,
            foreground,
            json,
        } => tray::run(stop, foreground, json),
        Command::Tui => tui::run(),
        Command::Projects { action, json } => projects::run(action, json),
        Command::Mcp {
            install,
            dry_run,
            json,
        } => match install {
            Some(client) => mcp::install(&client, dry_run, json),
            None => mcp::serve(),
        },
        Command::Skill { action, json } => skill::run(action, json),
        Command::Run { command } => runtime::run(&command),
        Command::Env { shell, json } => runtime::env(&shell, json),
        Command::Path { action, json } => globalphp::run(action, json),
        Command::Db {
            action,
            engine,
            json,
        } => dbcmd::run_action(action, engine.as_deref(), json),
        Command::Logs {
            name,
            lines,
            follow,
        } => stack::logs(name.as_deref(), lines, follow),
        Command::Watch => watch::run(),
        Command::HostsApply { action, domains } => hosts::apply_elevated(&action, &domains),
    }
}
