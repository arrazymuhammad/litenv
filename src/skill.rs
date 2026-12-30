//! `litenv skill`: the instructions for AI agents that come with the program. The text is built into
//! the executable, so what an agent reads always matches the version that is installed.

use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const SKILL: &str = include_str!("../skills/litenv/SKILL.md");
/// Only a file that carries this is replaced or removed: a user's own `litenv` skill is left alone.
const MARK: &str = "generated-by: litenv";

#[derive(Subcommand)]
pub enum Action {
    /// Write the skill where the AI agents on this PC look for it
    Install {
        /// Only update copies that are already there
        #[arg(long)]
        refresh: bool,
    },
    /// Delete the copies `install` wrote
    Remove,
    /// Print the skill
    Show,
}

/// (skills folder of an agent, folders that show such an agent is used). Claude Code reads the first,
/// Codex and Cursor the second, VS Code both.
const PLACES: [(&str, &[&str]); 2] = [
    (".claude", &[".claude"]),
    (".agents", &[".agents", ".codex", ".cursor"]),
];

fn user_home() -> Result<PathBuf> {
    // For tests, which must not write into the real profile.
    if let Some(dir) = std::env::var_os("LITENV_SKILL_HOME").filter(|d| !d.is_empty()) {
        return Ok(dir.into());
    }
    dirs::home_dir().context("no user profile")
}

fn file(home: &Path, place: &str) -> PathBuf {
    home.join(place)
        .join("skills")
        .join("litenv")
        .join("SKILL.md")
}

fn ours(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|t| t.contains(MARK))
}

/// Returns (written, left alone because it is not ours).
fn write(home: &Path, refresh: bool) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let (mut written, mut skipped) = (Vec::new(), Vec::new());
    for (place, signs) in PLACES {
        let path = file(home, place);
        let wanted = if refresh {
            path.exists()
        } else {
            signs.iter().any(|s| home.join(s).is_dir())
        };
        if !wanted {
            continue;
        }
        if path.exists() && !ours(&path) {
            skipped.push(path);
            continue;
        }
        let dir = path.parent().context("skill folder")?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::write(&path, SKILL).with_context(|| format!("writing {}", path.display()))?;
        written.push(path);
    }
    Ok((written, skipped))
}

/// The copies that are ours, for `purge` to show.
pub fn installed() -> Result<Vec<PathBuf>> {
    let home = user_home()?;
    Ok(PLACES
        .iter()
        .map(|(place, _)| file(&home, place))
        .filter(|p| ours(p))
        .collect())
}

pub fn remove_all() -> Result<Vec<PathBuf>> {
    let found = installed()?;
    for path in &found {
        fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        // Only if nothing else was put there.
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
    Ok(found)
}

pub fn run(action: Action, json_out: bool) -> Result<()> {
    match action {
        Action::Show => {
            if json_out {
                println!("{}", json!({ "ok": true, "skill": SKILL }));
            } else {
                print!("{SKILL}");
            }
        }
        Action::Install { refresh } => {
            let (written, skipped) = write(&user_home()?, refresh)?;
            if json_out {
                println!(
                    "{}",
                    json!({ "ok": true, "installed": written, "skipped": skipped })
                );
            } else {
                for p in &written {
                    println!("skill for AI agents: {}", p.display());
                }
                for p in &skipped {
                    println!("left alone (not written by litenv): {}", p.display());
                }
                if written.is_empty() && skipped.is_empty() && !refresh {
                    println!(
                        "no AI agent found (no .claude, .agents, .codex or .cursor in your user folder)"
                    );
                }
            }
        }
        Action::Remove => {
            let removed = remove_all()?;
            if json_out {
                println!("{}", json!({ "ok": true, "removed": removed }));
            } else if removed.is_empty() {
                println!("no skill to remove");
            } else {
                for p in &removed {
                    println!("removed {}", p.display());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agents_that_are_there_get_the_skill() {
        let home = tempfile::tempdir().unwrap();
        assert!(write(home.path(), false).unwrap().0.is_empty());
        fs::create_dir(home.path().join(".cursor")).unwrap();
        let (written, _) = write(home.path(), false).unwrap();
        assert_eq!(written, [file(home.path(), ".agents")]);
        assert!(ours(&written[0]));
    }

    #[test]
    fn a_skill_of_the_users_own_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let path = file(home.path(), ".claude");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "mine").unwrap();
        let (written, skipped) = write(home.path(), false).unwrap();
        assert!(written.is_empty());
        assert_eq!(skipped, std::slice::from_ref(&path));
        assert_eq!(fs::read_to_string(path).unwrap(), "mine");
    }

    #[test]
    fn refresh_adds_nothing_new() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        assert!(write(home.path(), true).unwrap().0.is_empty());
    }
}
