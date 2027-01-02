//! `litenv mcp`, a Model Context Protocol server over stdio (tools only).
//!
//! Every tool runs this same executable with `--json` and returns what it prints, so an agent gets
//! exactly the CLI's behaviour and error messages. Messages are one JSON-RPC object per line; nothing
//! else may be written to stdout.
//!
//! Not offered on purpose: `trust`/`untrust` (adding a root certificate is a decision for a person).

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Handshake revisions we accept; the first is what we offer to a client asking for anything else.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

struct Tool {
    name: &'static str,
    about: &'static str,
    /// (name, JSON type, required, description)
    params: &'static [(&'static str, &'static str, bool, &'static str)],
}

const DIR: (&str, &str, bool, &str) = (
    "dir",
    "string",
    true,
    "Absolute path of the project folder (the one with litenv.toml)",
);
const ENGINE: (&str, &str, bool, &str) = (
    "engine",
    "string",
    false,
    "mariadb, mysql or postgres; default: [db] engine in litenv.toml",
);

const TOOLS: &[Tool] = &[
    Tool {
        name: "doctor",
        about: "Check ports, HTTPS CA, services and the project. Each failed check says how to fix it. fix=true installs missing tools and clears dead services.",
        params: &[
            ("dir", "string", false, "project folder to check"),
            ("fix", "boolean", false, "apply the safe fixes"),
        ],
    },
    Tool {
        name: "status",
        about: "Installed tools and the project config of a folder. It only reads; doctor says whether the project can start.",
        params: &[DIR],
    },
    Tool {
        name: "projects",
        about: "Every project folder LitEnv knows, with its URL and state (running, partial, stopped, error).",
        params: &[],
    },
    Tool {
        name: "project_add",
        about: "Put a folder that has a litenv.toml on the projects list. init and up do this themselves.",
        params: &[("path", "string", true, "absolute path of the folder")],
    },
    Tool {
        name: "project_forget",
        about: "Take a folder off the projects list and free its domain and database name, so another project may take them (and then drop that database). Refused while the site runs. Nothing in the folder changes. Ask the user before using it to get past a 'belongs to the project in' refusal.",
        params: &[("path", "string", true, "absolute path of the folder")],
    },
    Tool {
        name: "init",
        about: "Create litenv.toml in a project folder. With `php` it picks that PHP version, also in an existing file.",
        params: &[
            DIR,
            ("php", "string", false, "PHP series, e.g. 8.3"),
            (
                "server",
                "string",
                false,
                "nginx (default) or apache, for .htaccess",
            ),
            (
                "app",
                "string",
                false,
                "for a Node or Go program: the command that starts it",
            ),
        ],
    },
    Tool {
        name: "park",
        about: "Serve every project folder inside a folder, each on <name>.test. Writes a litenv.toml where there is none. May ask for administrator rights (UAC or sudo); set hosts=false to skip.",
        params: &[
            (
                "dir",
                "string",
                true,
                "absolute path of the folder that holds the projects",
            ),
            (
                "dry_run",
                "boolean",
                false,
                "only show what would be served",
            ),
            (
                "hosts",
                "boolean",
                false,
                "add the domains to the hosts file (default true)",
            ),
        ],
    },
    Tool {
        name: "new_app",
        about: "Create a new app in <dir>\\<name> and bring it up. Takes several minutes. May ask for administrator rights (UAC or sudo); set hosts=false to skip.",
        params: &[
            (
                "dir",
                "string",
                true,
                "absolute path of the folder to create it in",
            ),
            ("kind", "string", true, "laravel or wordpress"),
            ("name", "string", true, "folder and domain name"),
            (
                "hosts",
                "boolean",
                false,
                "add the domain to the hosts file (default true)",
            ),
        ],
    },
    Tool {
        name: "install_list",
        about: "Tools LitEnv can install.",
        params: &[],
    },
    Tool {
        name: "install",
        about: "Download a tool from its official source, verify its SHA-256 and install it under the LitEnv home. May take minutes.",
        params: &[
            ("tool", "string", true, "e.g. php, nginx, mariadb, node"),
            ("version", "string", false, "series or exact, e.g. 8.4"),
        ],
    },
    Tool {
        name: "use",
        about: "Pin an installed tool version for a project in litenv.toml. With mariadb, mysql or postgres it also adds the [db] section, which makes `up` start that server. A project that is up is restarted.",
        params: &[
            DIR,
            (
                "tool",
                "string",
                true,
                "php, mariadb, mysql, postgres, node, ...",
            ),
            (
                "version",
                "string",
                false,
                "installed version or series; leave out to use what is installed (a database is then not pinned)",
            ),
        ],
    },
    Tool {
        name: "up",
        about: "Start the project's site, database, mail catcher and processes, downloading missing tools first (may take minutes). Linking the domain in the hosts file asks the user for administrator rights (UAC or sudo) the first time; set hosts=false to skip.",
        params: &[
            DIR,
            (
                "hosts",
                "boolean",
                false,
                "add the domain to the hosts file (default true)",
            ),
        ],
    },
    Tool {
        name: "down",
        about: "Stop the project's services, or every project with all=true.",
        params: &[
            (
                "dir",
                "string",
                false,
                "project folder; not needed with all=true",
            ),
            ("all", "boolean", false, "stop everything"),
        ],
    },
    Tool {
        name: "restart",
        about: "Down, then up.",
        params: &[
            DIR,
            (
                "hosts",
                "boolean",
                false,
                "add the domain to the hosts file (default true)",
            ),
        ],
    },
    Tool {
        name: "ps",
        about: "Services LitEnv started and whether they are running.",
        params: &[],
    },
    Tool {
        name: "logs",
        about: "Last lines of a service log (default nginx-error), newest last. The nginx and database logs are shared by all projects and keep old entries. An unknown name lists the available ones.",
        params: &[
            (
                "name",
                "string",
                false,
                "log name, e.g. nginx-error, mariadb",
            ),
            ("lines", "integer", false, "how many (default 50)"),
        ],
    },
    Tool {
        name: "db_list",
        about: "List databases.",
        params: &[DIR, ENGINE],
    },
    Tool {
        name: "db_create",
        about: "Create a database; `up` starts the server but creates none. Default name: the project's, with '_' for every other character (my-app: my_app). Adds [db] to a litenv.toml without it (config_written). .env is only written with write_env = true under [db] (env_written); env_lines lists what .env still needs, change those lines after asking.",
        params: &[DIR, ("name", "string", false, "database name"), ENGINE],
    },
    Tool {
        name: "db_drop",
        about: "Delete a database and all its data. Ask the user before setting confirm=true.",
        params: &[
            DIR,
            ("name", "string", true, "database name"),
            (
                "confirm",
                "boolean",
                false,
                "the user agreed to destroy the data",
            ),
            ENGINE,
        ],
    },
    Tool {
        name: "db_backup",
        about: "Write a database to a .sql file.",
        params: &[
            DIR,
            ("name", "string", false, "database name"),
            (
                "file",
                "string",
                false,
                "output file (default: under the LitEnv home)",
            ),
            ENGINE,
        ],
    },
    Tool {
        name: "db_restore",
        about: "Load a .sql file into a database. Restore only files the user trusts. Ask the user before setting confirm=true (overwrites tables).",
        params: &[
            DIR,
            ("file", "string", true, "the .sql file"),
            ("name", "string", false, "database name"),
            (
                "confirm",
                "boolean",
                false,
                "the user agreed to overwrite existing tables",
            ),
            ENGINE,
        ],
    },
];

fn schema(tool: &Tool) -> Value {
    let mut props = Map::new();
    let mut required = Vec::new();
    for (name, kind, needed, about) in tool.params {
        props.insert(
            (*name).into(),
            json!({ "type": kind, "description": about }),
        );
        if *needed {
            required.push(*name);
        }
    }
    json!({
        "name": tool.name,
        "description": tool.about,
        "inputSchema": { "type": "object", "properties": props, "required": required },
    })
}

/// The command line for a tool call, and the folder to run it in.
fn command_for(name: &str, args: &Value) -> Result<(Vec<String>, Option<PathBuf>)> {
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .with_context(|| format!("unknown tool '{name}'"))?;
    for (param, _, needed, _) in tool.params {
        if *needed && args.get(param).is_none() {
            bail!("'{name}' needs the argument '{param}'");
        }
    }
    // A value starting with '-' would be read as a flag (and could smuggle in --yes).
    let text = |key: &str| -> Result<Option<String>> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() && !s.starts_with('-') => Ok(Some(s.clone())),
            Some(other) => bail!("'{key}' must be text that does not start with '-', not {other}"),
        }
    };
    let flag = |key: &str| -> Result<Option<bool>> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(other) => bail!("'{key}' must be true or false, not {other}"),
        }
    };
    let need = |key: &str| -> Result<String> {
        text(key)?.with_context(|| format!("'{name}' needs the argument '{key}'"))
    };

    let dir = match text("dir")? {
        Some(d) => {
            let d = PathBuf::from(d);
            if !d.is_dir() {
                bail!("dir is not a folder: {}", d.display());
            }
            Some(d)
        }
        None => None,
    };
    let mut out: Vec<String> = Vec::new();
    let mut push = |parts: &[&str]| out.extend(parts.iter().map(|s| s.to_string()));
    match name {
        "status" | "ps" | "projects" => push(&[name]),
        "project_add" => push(&["projects", "add", &need("path")?]),
        "project_forget" => push(&["projects", "forget", &need("path")?]),
        "doctor" => {
            push(&["doctor"]);
            if flag("fix")? == Some(true) {
                push(&["--fix"]);
            }
        }
        "init" => {
            push(&["init"]);
            if let Some(v) = text("php")? {
                push(&[&v]);
            }
            if let Some(v) = text("server")? {
                push(&["--server", &v]);
            }
            if let Some(v) = text("app")? {
                push(&["--app", &v]);
            }
        }
        "install_list" => push(&["install", "--list"]),
        "install" => {
            push(&["install", &need("tool")?]);
            if let Some(v) = text("version")? {
                push(&[&v]);
            }
        }
        "use" => {
            push(&["use", &need("tool")?]);
            if args.get("version").is_some_and(|v| !v.is_null()) {
                push(&[&need("version")?]);
            }
        }
        "park" => {
            need("dir")?;
            push(&["park"]);
            if flag("dry_run")? == Some(true) {
                push(&["--dry-run"]);
            }
            if flag("hosts")? == Some(false) {
                push(&["--no-hosts"]);
            }
        }
        "new_app" => {
            need("dir")?;
            push(&["new", &need("kind")?, &need("name")?]);
            if flag("hosts")? == Some(false) {
                push(&["--no-hosts"]);
            }
        }
        "up" | "restart" => {
            push(&[name]);
            if flag("hosts")? == Some(false) {
                push(&["--no-hosts"]);
            }
        }
        "down" => {
            push(&["down"]);
            if flag("all")? == Some(true) {
                push(&["--all"]);
            } else {
                need("dir")?;
            }
        }
        "logs" => {
            push(&["logs"]);
            if let Some(n) = text("name")? {
                push(&[&n]);
            }
            if let Some(n) = args.get("lines").and_then(Value::as_u64) {
                push(&["-n", &n.min(1000).to_string()]);
            }
        }
        _ => {
            push(&["db", name.trim_start_matches("db_")]);
            if name == "db_restore" {
                push(&[&need("file")?]);
            }
            if let Some(n) = text("name")? {
                push(&[&n]);
            }
            if name == "db_backup"
                && let Some(f) = text("file")?
            {
                push(&["--output", &f]);
            }
            if flag("confirm")? == Some(true) {
                push(&["--yes"]);
            }
            if let Some(e) = text("engine")? {
                push(&["--engine", &e]);
            }
        }
    }
    // `init` and `logs` print plain text.
    if !matches!(name, "init" | "logs") {
        push(&["--json"]);
    }
    Ok((out, dir))
}

#[cfg(test)]
pub fn has_tool(name: &str) -> bool {
    TOOLS.iter().any(|t| t.name == name)
}

/// Run a tool. Returns the text for the agent and whether it failed.
pub fn call(name: &str, args: &Value) -> Result<(String, bool)> {
    let (argv, dir) = command_for(name, args)?;
    let mut cmd = Command::new(crate::paths::this_exe()?);
    // Our stdin carries the protocol; a child must not read it.
    cmd.args(&argv).stdin(Stdio::null());
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let out = cmd.output().context("running litenv")?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let code = out.status.code();
    // `doctor` exits 2 when a check fails: that is a result, not a broken call.
    let failed = !(out.status.success() || (name == "doctor" && code == Some(2)));
    if failed || text.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            text = format!("{text}\n{}", err.trim()).trim().to_string();
        }
    }
    Ok((text, failed))
}

/// The reply to one message, or `None` for notifications (they are never answered).
fn handle(message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or("");
    let params = &message["params"];
    let ok = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    let error = |code: i32, text: String| {
        Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } }))
    };
    match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = VERSIONS
                .iter()
                .find(|v| **v == asked)
                .unwrap_or(&VERSIONS[0]);
            ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "litenv", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "LitEnv runs PHP sites, databases and runtimes on this computer. Start with `status` and `doctor`; `up` starts a project. Errors say which command fixes them; `litenv <command> --flag` is the tool of that name with that argument (--no-hosts: hosts=false, --yes: confirm=true). `litenv trust` and `litenv link` have no tool: ask the user to run them. `litenv.toml` is a plain file you can edit; `up` applies it.",
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({ "tools": TOOLS.iter().map(schema).collect::<Vec<_>>() })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !TOOLS.iter().any(|t| t.name == name) {
                return error(-32602, format!("Unknown tool: {name}"));
            }
            let (text, failed) = match call(name, &params["arguments"]) {
                Ok(r) => r,
                Err(e) => (format!("{e:#}"), true),
            };
            ok(json!({ "content": [{ "type": "text", "text": text }], "isError": failed }))
        }
        _ => error(-32601, format!("Method not found: {method}")),
    }
}

// ---------- registering with a client ----------

/// The project-level config of a client: file and the key that holds the servers.
fn client_file(client: &str) -> Result<(&'static str, &'static str)> {
    Ok(match client {
        "claude-code" => (".mcp.json", "mcpServers"),
        "cursor" => (".cursor/mcp.json", "mcpServers"),
        "vscode" => (".vscode/mcp.json", "servers"),
        other => bail!("unknown client '{other}'; use claude-code, cursor or vscode"),
    })
}

/// `old` config text with our server added or replaced. Other servers are kept.
fn merged(old: Option<&str>, key: &str, entry: Value) -> Result<String> {
    let mut doc: Value = match old.map(str::trim).filter(|t| !t.is_empty()) {
        None => json!({}),
        Some(text) => serde_json::from_str(text)
            .context("the existing file is not plain JSON (comments?); add the server by hand")?,
    };
    let servers = doc
        .as_object_mut()
        .context("the existing file is not a JSON object")?
        .entry(key)
        .or_insert_with(|| json!({}));
    servers
        .as_object_mut()
        .with_context(|| format!("\"{key}\" in the existing file is not an object"))?
        .insert("litenv".into(), entry);
    Ok(format!("{}\n", serde_json::to_string_pretty(&doc)?))
}

/// `litenv mcp --install <client>`: write the client's config in the current folder.
pub fn install(client: &str, dry_run: bool, json_out: bool) -> Result<()> {
    let (file, key) = client_file(client)?;
    let mut entry = json!({
        "type": "stdio",
        "command": crate::paths::this_exe()?,
        "args": ["mcp"],
    });
    // The full path: the client starts the server in a folder of its own choice.
    if std::env::var_os("LITENV_HOME").is_some_and(|h| !h.is_empty()) {
        entry["env"] = json!({ "LITENV_HOME": crate::paths::home()? });
    }
    let path = std::env::current_dir()?.join(file);
    let old = path
        .is_file()
        .then(|| std::fs::read_to_string(&path))
        .transpose()?;
    let new = merged(old.as_deref(), key, entry)
        .with_context(|| format!("updating {}", path.display()))?;
    if !dry_run {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, &new)?;
    }
    if json_out {
        println!(
            "{}",
            json!({ "ok": true, "client": client, "file": path, "dry_run": dry_run })
        );
    } else if dry_run {
        println!("would write {}:\n{new}", path.display());
    } else {
        println!(
            "wrote {}. Restart {client} (or reload its MCP servers) to pick it up",
            path.display()
        );
    }
    Ok(())
}

pub fn serve() -> Result<()> {
    // Services started by a tool must not keep the protocol pipes open after we exit.
    crate::proc::keep_std_handles_private();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(&message),
            Err(e) => Some(json!({
                "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": format!("Parse error: {e}") },
            })),
        };
        if let Some(reply) = reply {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_of(name: &str, args: Value) -> Result<Vec<String>> {
        command_for(name, &args).map(|c| c.0)
    }

    #[test]
    fn tools_map_to_the_cli() {
        let d = env!("CARGO_MANIFEST_DIR");
        assert_eq!(
            args_of("up", json!({ "dir": d, "hosts": false })).unwrap(),
            ["up", "--no-hosts", "--json"]
        );
        assert_eq!(
            args_of("db_drop", json!({ "dir": d, "name": "x", "confirm": true })).unwrap(),
            ["db", "drop", "x", "--yes", "--json"]
        );
        assert_eq!(
            args_of(
                "db_restore",
                json!({ "dir": d, "file": "a.sql", "engine": "postgres" })
            )
            .unwrap(),
            ["db", "restore", "a.sql", "--engine", "postgres", "--json"]
        );
        assert_eq!(
            args_of("logs", json!({ "name": "mariadb", "lines": 5 })).unwrap(),
            ["logs", "mariadb", "-n", "5"]
        );
    }

    #[test]
    fn park_and_new_map_to_the_cli() {
        let d = env!("CARGO_MANIFEST_DIR");
        assert_eq!(
            args_of("park", json!({ "dir": d, "dry_run": true, "hosts": false })).unwrap(),
            ["park", "--dry-run", "--no-hosts", "--json"]
        );
        assert_eq!(
            args_of(
                "new_app",
                json!({ "dir": d, "kind": "laravel", "name": "shop" })
            )
            .unwrap(),
            ["new", "laravel", "shop", "--json"]
        );
        assert!(
            args_of(
                "new_app",
                json!({ "dir": d, "kind": "laravel", "name": "-x" })
            )
            .is_err()
        );
    }

    #[test]
    fn values_cannot_become_flags() {
        let d = env!("CARGO_MANIFEST_DIR");
        assert!(args_of("db_drop", json!({ "dir": d, "name": "--yes" })).is_err());
        assert!(args_of("db_restore", json!({ "dir": d, "file": "--yes" })).is_err());
        assert!(args_of("install", json!({ "tool": "--list" })).is_err());
        assert!(args_of("install", json!({})).is_err());
        assert!(args_of("up", json!({ "dir": "no/such/folder" })).is_err());
    }

    #[test]
    fn registering_keeps_other_servers_and_refuses_broken_files() {
        let old = r#"{"mcpServers":{"other":{"command":"x"}},"keep":1}"#;
        let new = merged(Some(old), "mcpServers", json!({"command":"litenv"})).unwrap();
        let v: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["litenv"]["command"], "litenv");
        assert_eq!(v["keep"], 1);
        assert!(
            merged(None, "servers", json!({}))
                .unwrap()
                .contains("litenv")
        );
        assert!(merged(Some("// c\n{}"), "servers", json!({})).is_err());
        assert!(merged(Some("[1]"), "servers", json!({})).is_err());
        assert!(client_file("emacs").is_err());
    }

    #[test]
    fn the_protocol_answers_requests_and_ignores_notifications() {
        let ask = |m: Value| handle(&m);
        let init = ask(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        let other =
            ask(json!({"id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}))
                .unwrap();
        assert_eq!(other["result"]["protocolVersion"], VERSIONS[0]);
        assert!(ask(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let list = ask(json!({"id":2,"method":"tools/list"})).unwrap();
        assert_eq!(
            list["result"]["tools"].as_array().unwrap().len(),
            TOOLS.len()
        );
        let unknown = ask(json!({"id":3,"method":"server/discover"})).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let bad = ask(json!({"id":4,"method":"tools/call","params":{"name":"rm"}})).unwrap();
        assert_eq!(bad["error"]["code"], -32602);
    }
}
