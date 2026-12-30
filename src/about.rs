//! `litenv --version` at a terminal: the logo, and beside it what is on this PC. Into a pipe or a file it
//! stays the one line `litenv 0.1.0`, which scripts and agents read.

use crate::proc::Supervisor;
use crate::{install, paths, projects, ui};
use std::io::IsTerminal;
use std::path::Path;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The shapes of assets/logo.svg: an L, and a square in amber.
const LOGO: &[(&str, &str)] = &[
    ("██████      ", "▄▄▄▄▄▄▄"),
    ("██████      ", "███████"),
    ("██████      ", "███████"),
    ("██████      ", "▀▀▀▀▀▀▀"),
    ("██████             ", ""),
    ("██████             ", ""),
    ("██████             ", ""),
    ("██████████████████ ", ""),
    ("██████████████████ ", ""),
];
const LOGO_WIDTH: usize = 19;

/// What is shown under each heading, in this order.
const GROUPS: &[(&str, &[&str])] = &[
    ("PHP", &["php", "composer"]),
    ("Web", &["nginx", "apache"]),
    ("Database", &["mariadb", "mysql", "postgres", "phpmyadmin"]),
    (
        "Runtimes",
        &["node", "python", "go", "bun", "deno", "java", "git"],
    ),
    (
        "Extras",
        &["redis", "mailpit", "meilisearch", "cloudflared"],
    ),
];

struct Paint(bool);

impl Paint {
    fn wrap(&self, code: &str, text: &str) -> String {
        if self.0 && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
    fn amber(&self, text: &str) -> String {
        self.wrap("1;38;2;255;178;36", text)
    }
    fn bold(&self, text: &str) -> String {
        self.wrap("1", text)
    }
}

#[cfg(windows)]
fn colours_work() -> bool {
    ratatui::crossterm::ansi_support::supports_ansi()
}

#[cfg(not(windows))]
fn colours_work() -> bool {
    std::env::var("TERM").is_ok_and(|t| t != "dumb")
}

#[cfg(windows)]
fn os_name() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let build = std::process::Command::new(Path::new(&root).join("System32").join("reg.exe"))
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "/v",
            "CurrentBuild",
        ])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .last()?
                .parse::<u32>()
                .ok()
        });
    match build {
        // Windows 11 still calls itself 10.0; only the build tells them apart.
        Some(b) => format!("Windows {} (build {b})", if b >= 22000 { 11 } else { 10 }),
        None => "Windows".into(),
    }
}

#[cfg(not(windows))]
fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".into())
}

/// `php 8.4.29, 8.3.38 · composer 2.11.4`, or nothing when none of them is installed.
fn group(tools: &[&str]) -> Option<String> {
    let found: Vec<String> = tools
        .iter()
        .filter_map(|tool| {
            let versions = install::installed_all(tool).ok()?;
            (!versions.is_empty()).then(|| format!("{tool} {}", versions.join(", ")))
        })
        .collect();
    (!found.is_empty()).then(|| found.join(" · "))
}

fn facts(home: &Path) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("OS", format!("{} {}", os_name(), std::env::consts::ARCH)),
        ("Home", home.display().to_string()),
    ];
    let installed: Vec<_> = GROUPS
        .iter()
        .filter_map(|(name, tools)| Some((*name, group(tools)?)))
        .collect();
    if installed.is_empty() {
        out.push(("Tools", "none yet; try `litenv install php`".into()));
    }
    out.extend(installed);
    let running: Vec<String> = Supervisor::new(home)
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, up)| *up)
        .map(|(s, _)| s.name)
        .collect();
    out.push((
        "Running",
        match running.len() {
            0 => "nothing".into(),
            _ => running.join(", "),
        },
    ));
    let all = projects::collect(home, false);
    let up = all
        .iter()
        .filter(|p| matches!(p["state"].as_str(), Some("running" | "partial")))
        .count();
    out.push(("Projects", format!("{} ({up} running)", all.len())));
    out.push((
        "Dashboard",
        ui::address(home).unwrap_or_else(|| "off; `litenv ui` starts it".into()),
    ));
    out
}

/// The logo and the lines, side by side.
fn render(lines: &[(&str, String)], paint: &Paint) -> String {
    let title = format!("LitEnv {VERSION}");
    let mut right = vec![paint.amber(&title), "-".repeat(title.len())];
    right.extend(
        lines
            .iter()
            .map(|(k, v)| format!("{}: {v}", paint.amber(k))),
    );
    let mut out = String::new();
    for i in 0..LOGO.len().max(right.len()) {
        let (white, amber) = LOGO.get(i).copied().unwrap_or(("", ""));
        let used = white.chars().count() + amber.chars().count();
        let line = format!(
            "  {}{}{}   {}",
            paint.bold(white),
            paint.amber(amber),
            " ".repeat(LOGO_WIDTH.saturating_sub(used)),
            right.get(i).map_or("", String::as_str)
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

pub fn run(json: bool) {
    if json {
        println!(
            "{}",
            serde_json::json!({ "ok": true, "name": "litenv", "version": VERSION })
        );
        return;
    }
    let out = std::io::stdout();
    let home = paths::home();
    match home {
        Ok(home) if out.is_terminal() => {
            let paint = Paint(std::env::var_os("NO_COLOR").is_none() && colours_work());
            print!("\n{}\n", render(&facts(&home), &paint));
        }
        _ => println!("litenv {VERSION}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_facts_line_up_beside_the_logo() {
        let text = render(&[("OS", "x".into())], &Paint(false));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), LOGO.len());
        assert!(!text.contains('\x1b'));
        let column = |l: &str, s: &str| l.find(s).map(|i| l[..i].chars().count());
        assert_eq!(column(lines[0], "LitEnv"), column(lines[2], "OS: x"));
    }
}
