//! `litenv watch`: starts a service again when it exits on its own. `up` runs it next to the sites and
//! `down` ends it; nothing else has to stay open.
//!
//! Only services marked with `Supervisor::keep_alive` are restarted (PHP workers, `[processes]`, the
//! `[app]`), and only ones this watcher has seen running or that were started just now: what a restart of
//! the PC ended stays ended until `up`.

use crate::proc::{self, Supervisor, Svc};
use crate::{paths, stack};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVICE: &str = "watcher";
const EVERY: Duration = Duration::from_secs(2);
/// A program that ends this often in `WINDOW` is broken; starting it again only fills the log.
const LIMIT: usize = 5;
const WINDOW: Duration = Duration::from_secs(120);

/// Starts the watcher unless it runs already. The caller holds the lock.
pub fn ensure(sup: &Supervisor) -> Result<Option<Svc>> {
    if let Some(svc) = sup.running(SERVICE)? {
        return Ok(Some(svc));
    }
    let exe = crate::paths::this_exe().context("where this program is")?;
    let home = paths::home()?;
    let home_text = home.to_string_lossy().into_owned();
    sup.start_with_env(
        SERVICE,
        &exe,
        &["watch".to_string()],
        &home,
        None,
        &[("LITENV_HOME", &home_text)],
    )
    .map(Some)
}

/// `up` starts the watcher last, so a program may end before the watcher has looked once.
const JUST_STARTED: Duration = Duration::from_secs(180);

#[derive(Default)]
struct Memory {
    /// Services started after this count as seen. Unix seconds.
    since: u64,
    seen: HashSet<String>,
    restarts: HashMap<String, Vec<Instant>>,
}

/// The services that stopped by themselves since the last look.
fn fallen(sup: &Supervisor, memory: &mut Memory) -> Result<Vec<String>> {
    let mut dead = Vec::new();
    for (svc, up) in sup.list()? {
        if !sup.kept_alive(&svc.name) {
            continue;
        }
        if up {
            memory.seen.insert(svc.name);
        } else if memory.seen.contains(&svc.name) || svc.started >= memory.since {
            dead.push(svc.name);
        }
    }
    Ok(dead)
}

/// Starts `name` again, or gives up on it. The caller holds the lock.
fn revive(sup: &Supervisor, memory: &mut Memory, name: &str) -> Result<()> {
    // `down` or `up` may have dealt with it while we waited for the lock.
    if !sup.kept_alive(name) || sup.running(name)?.is_some() {
        return Ok(());
    }
    let times = memory.restarts.entry(name.to_string()).or_default();
    times.retain(|t| t.elapsed() < WINDOW);
    if times.len() >= LIMIT {
        eprintln!(
            "{name} stopped {LIMIT} times in {} seconds; not starting it again. `litenv logs {name}`, then `litenv up`",
            WINDOW.as_secs()
        );
        memory.seen.remove(name);
        sup.let_go(name);
        return Ok(());
    }
    times.push(Instant::now());
    match sup.restart(name) {
        Ok(svc) => eprintln!("{name} had stopped; started again (pid {})", svc.pid),
        Err(e) => eprintln!("{name} had stopped and could not be started: {e:#}"),
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let home = paths::home()?;
    let sup = Supervisor::new(&home);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let mut memory = Memory {
        since: now.saturating_sub(JUST_STARTED).as_secs(),
        ..Memory::default()
    };
    loop {
        std::thread::sleep(EVERY);
        // The home was removed (`purge`).
        if !home.join("run").is_dir() {
            return Ok(());
        }
        match fallen(&sup, &mut memory) {
            Ok(dead) if dead.is_empty() => {}
            Ok(dead) => {
                let _lock = proc::lock(&home)?;
                for name in dead {
                    if let Err(e) = revive(&sup, &mut memory, &name) {
                        eprintln!("{name}: {e:#}");
                    }
                }
            }
            Err(e) => eprintln!("{}", stack::one_line(&e)),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sleeper(sup: &Supervisor, name: &str) -> Svc {
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE");
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        let dir = std::env::temp_dir();
        let svc = sup.start(name, &ping, &args, &dir, None).unwrap();
        sup.keep_alive(name, &ping, &args, &dir, None, &[]).unwrap();
        svc
    }

    #[test]
    fn a_service_that_dies_is_started_again_but_a_stopped_one_is_not() {
        let d = tempfile::tempdir().unwrap();
        let sup = Supervisor::new(d.path());
        // Nothing counts as just started, so only what was seen running comes back.
        let mut memory = Memory {
            since: u64::MAX,
            ..Memory::default()
        };
        let first = sleeper(&sup, "a");
        assert!(fallen(&sup, &mut memory).unwrap().is_empty());
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &first.pid.to_string()])
            .output()
            .unwrap();
        for _ in 0..50 {
            if sup.running("a").unwrap().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(fallen(&sup, &mut memory).unwrap(), ["a"]);
        revive(&sup, &mut memory, "a").unwrap();
        let second = sup.running("a").unwrap().expect("started again");
        assert_ne!(second.pid, first.pid);

        sup.stop("a", None, Duration::from_secs(1)).unwrap();
        assert!(fallen(&sup, &mut memory).unwrap().is_empty());
        assert!(!sup.kept_alive("a"));
    }
}
