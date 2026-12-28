//! Process supervisor: start a service detached from the terminal, remember it in
//! `run/<name>.json`, check that it is still the same process, stop it.
//!
//! A pid alone is not trusted: Windows reuses pids, so a service counts as alive only if the pid exists,
//! has not exited, and its executable path is the one we started.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Svc {
    pub name: String,
    pub pid: u32,
    /// Full path of the executable we started.
    pub exe: String,
    pub port: Option<u16>,
    /// Unix seconds.
    pub started: u64,
}

pub struct Supervisor {
    root: PathBuf,
}

/// A service name becomes a file name, so keep it to a safe charset.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || name.starts_with('.')
    {
        bail!("bad service name '{name}': use letters, digits, '-', '_' and '.'");
    }
    Ok(())
}

impl Supervisor {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn state_path(&self, name: &str) -> PathBuf {
        self.root.join("run").join(format!("{name}.json"))
    }

    pub fn log_path(&self, name: &str) -> PathBuf {
        self.root.join("logs").join(format!("{name}.log"))
    }

    /// The saved record for `name`, whether or not the process still exists.
    pub fn load(&self, name: &str) -> Result<Option<Svc>> {
        check_name(name)?;
        match fs::read_to_string(self.state_path(name)) {
            Ok(t) => Ok(Some(
                serde_json::from_str(&t).with_context(|| format!("reading state of '{name}'"))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The record for `name` only if that exact process is still running.
    pub fn running(&self, name: &str) -> Result<Option<Svc>> {
        Ok(self.load(name)?.filter(|s| alive(s.pid, &s.exe)))
    }

    /// Every saved service with whether it is really still running, sorted by name.
    pub fn list(&self) -> Result<Vec<(Svc, bool)>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(self.root.join("run")) else {
            return Ok(out);
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Some(name) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(s) = self.load(name)? {
                let up = alive(s.pid, &s.exe);
                out.push((s, up));
            }
        }
        out.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        Ok(out)
    }

    /// Starts `exe args` detached, with stdout/stderr appended to the service log.
    /// Fails if the service is already running (stop it first).
    pub fn start(
        &self,
        name: &str,
        exe: &Path,
        args: &[String],
        cwd: &Path,
        port: Option<u16>,
    ) -> Result<Svc> {
        self.start_with_env(name, exe, args, cwd, port, &[])
    }

    /// Like `start`, with extra environment variables for the service.
    pub fn start_with_env(
        &self,
        name: &str,
        exe: &Path,
        args: &[String],
        cwd: &Path,
        port: Option<u16>,
        envs: &[(&str, &str)],
    ) -> Result<Svc> {
        check_name(name)?;
        if let Some(s) = self.running(name)? {
            bail!("{name} is already running (pid {})", s.pid);
        }
        fs::create_dir_all(self.root.join("run"))?;
        fs::create_dir_all(self.root.join("logs"))?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path(name))?;
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .envs(envs.iter().copied())
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        detach(&mut cmd);
        let child = cmd
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        let svc = Svc {
            name: name.to_string(),
            pid: child.id(),
            exe: exe.to_string_lossy().into_owned(),
            port,
            started: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        // Dropping `child` does not kill it; the service now outlives this process.
        drop(child);
        fs::write(self.state_path(name), serde_json::to_string_pretty(&svc)?)?;
        Ok(svc)
    }

    /// Stops `name`. `graceful` (for example `nginx -s quit`) is tried first and given `grace` to work;
    /// whatever is still running after that is terminated. Returns false if it was not running.
    pub fn stop(&self, name: &str, graceful: Option<Command>, grace: Duration) -> Result<bool> {
        let Some(svc) = self.running(name)? else {
            let _ = fs::remove_file(self.state_path(name));
            return Ok(false);
        };
        if let Some(mut g) = graceful {
            let _ = g
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            wait_until(grace, || !alive(svc.pid, &svc.exe));
        }
        if alive(svc.pid, &svc.exe) {
            terminate(svc.pid)?;
            if !wait_until(Duration::from_secs(5), || !alive(svc.pid, &svc.exe)) {
                bail!(
                    "{name} (pid {}) did not exit after being terminated",
                    svc.pid
                );
            }
        }
        let _ = fs::remove_file(self.state_path(name));
        Ok(true)
    }
}

/// Process `pid` is running the program `exe`.
pub fn runs(pid: u32, exe: &str) -> bool {
    alive(pid, exe)
}

/// For a long-running caller that runs `litenv` as a child: keep its own std handles from being
/// passed further down.
pub fn keep_std_handles_private() {
    #[cfg(windows)]
    sys::stop_inheriting_std_handles();
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// True when something accepts TCP connections on 127.0.0.1:`port` within `limit`.
pub fn wait_port(port: u16, limit: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    wait_until(limit, || {
        TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
    })
}

// ---------- platform bits ----------

#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    sys::stop_inheriting_std_handles();
}

#[cfg(not(windows))]
fn detach(_cmd: &mut Command) {}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess,
    };

    const STILL_ACTIVE: u32 = 259;

    /// A detached service must not keep our stdin/stdout/stderr open. Windows hands every *inheritable*
    /// handle of the parent to the child, so a service started by `litenv up` would otherwise hold the
    /// pipe of whoever captures our output (an AI agent, a CI step, `| Select-String`) and that caller
    /// would hang until the service exits. We pass the child its own std handles explicitly, so the
    /// parent's can safely be marked non-inheritable. This does not affect our own use of them.
    pub fn stop_inheriting_std_handles() {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle returns our own handle or null/INVALID; SetHandleInformation on a bad
            // handle just fails, which we ignore.
            unsafe {
                let h = GetStdHandle(which);
                if !h.is_null() {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }

    fn open(pid: u32, access: u32) -> Option<HANDLE> {
        // SAFETY: plain FFI call; a null result means the process does not exist or is not accessible.
        let h = unsafe { OpenProcess(access, 0, pid) };
        if h.is_null() { None } else { Some(h) }
    }

    pub fn alive(pid: u32, exe: &str) -> bool {
        let Some(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            return false;
        };
        let mut code = 0u32;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `h` is a valid handle we own; the buffers outlive the calls.
        let (ok_code, ok_name) = unsafe {
            (
                GetExitCodeProcess(h, &mut code) != 0,
                QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0,
            )
        };
        // SAFETY: closing the handle opened above.
        unsafe { CloseHandle(h) };
        if !ok_code || code != STILL_ACTIVE || !ok_name {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        norm(&path) == norm(exe)
    }

    fn norm(p: &str) -> String {
        p.replace('/', "\\").to_lowercase()
    }

    pub fn terminate(pid: u32) -> std::io::Result<()> {
        let Some(h) = open(pid, PROCESS_TERMINATE) else {
            return Err(std::io::Error::last_os_error());
        };
        // SAFETY: `h` is a valid handle with PROCESS_TERMINATE access.
        let ok = unsafe { TerminateProcess(h, 1) } != 0;
        let err = std::io::Error::last_os_error();
        // SAFETY: closing the handle opened above.
        unsafe { CloseHandle(h) };
        if ok { Ok(()) } else { Err(err) }
    }
}

#[cfg(windows)]
fn alive(pid: u32, exe: &str) -> bool {
    sys::alive(pid, exe)
}

#[cfg(windows)]
fn terminate(pid: u32) -> Result<()> {
    sys::terminate(pid).with_context(|| format!("terminating pid {pid}"))
}

#[cfg(not(windows))]
fn alive(_pid: u32, _exe: &str) -> bool {
    false
}

#[cfg(not(windows))]
fn terminate(_pid: u32) -> Result<()> {
    bail!("process supervision is only implemented on Windows so far")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn ping() -> PathBuf {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        PathBuf::from(root).join("System32\\ping.exe")
    }

    fn long_ping() -> Vec<String> {
        ["-n", "120", "127.0.0.1"].map(String::from).to_vec()
    }

    #[test]
    fn start_check_stop_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start("t-ping", &ping(), &long_ping(), d.path(), None)
            .unwrap();
        assert!(sv.state_path("t-ping").is_file());
        assert_eq!(sv.running("t-ping").unwrap().unwrap().pid, svc.pid);
        // a second start is refused while it runs
        assert!(
            sv.start("t-ping", &ping(), &long_ping(), d.path(), None)
                .is_err()
        );
        // a fresh Supervisor over the same folder sees it too: state lives on disk, not in memory
        assert!(
            Supervisor::new(d.path())
                .running("t-ping")
                .unwrap()
                .is_some()
        );
        assert!(sv.stop("t-ping", None, Duration::ZERO).unwrap());
        assert!(!alive(svc.pid, &svc.exe));
        assert!(!sv.state_path("t-ping").exists());
        // stopping something that is not running is not an error
        assert!(!sv.stop("t-ping", None, Duration::ZERO).unwrap());
    }

    #[test]
    fn output_goes_to_the_log_file() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let args = ["-n", "1", "127.0.0.1"].map(String::from).to_vec();
        let svc = sv.start("t-log", &ping(), &args, d.path(), None).unwrap();
        assert!(wait_until(Duration::from_secs(10), || !alive(
            svc.pid, &svc.exe
        )));
        let log = fs::read_to_string(sv.log_path("t-log")).unwrap();
        assert!(log.contains("127.0.0.1"), "{log}");
    }

    #[test]
    fn a_reused_or_wrong_pid_does_not_count_as_running() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start("t-stale", &ping(), &long_ping(), d.path(), None)
            .unwrap();
        // same live pid but a different executable recorded: treated as not ours
        let mut fake = svc.clone();
        fake.exe = "C:\\Windows\\System32\\notepad.exe".into();
        fs::write(
            sv.state_path("t-stale"),
            serde_json::to_string(&fake).unwrap(),
        )
        .unwrap();
        assert!(sv.running("t-stale").unwrap().is_none());
        // clean up the real process
        terminate(svc.pid).unwrap();
        // a pid that cannot exist
        assert!(!alive(u32::MAX - 1, &svc.exe));
    }

    #[test]
    fn graceful_command_is_tried_first() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start("t-grace", &ping(), &long_ping(), d.path(), None)
            .unwrap();
        // a graceful command that does nothing useful: the supervisor still ends the process
        let mut g = Command::new(ping());
        g.args(["-n", "1", "127.0.0.1"]);
        assert!(
            sv.stop("t-grace", Some(g), Duration::from_millis(200))
                .unwrap()
        );
        assert!(!alive(svc.pid, &svc.exe));
    }

    #[test]
    fn rejects_unsafe_service_names() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        for bad in ["", "..", "a/b", "a\\b", ".hidden", "x y"] {
            assert!(sv.load(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn port_wait_sees_a_listener() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(wait_port(port, Duration::from_secs(2)));
        drop(l);
        assert!(!wait_port(port, Duration::from_millis(300)));
    }

    // ---- manual cross-process check (run the two in separate `cargo test` invocations) ----
    // cargo test proc::tests::survive_1_start -- --ignored
    // cargo test proc::tests::survive_2_check_and_stop -- --ignored

    fn survive_root() -> PathBuf {
        std::env::temp_dir().join("litenv-survive-test")
    }

    #[test]
    #[ignore = "manual: starts a service and leaves it running after this process exits"]
    fn survive_1_start() {
        let sv = Supervisor::new(survive_root());
        let _ = sv.stop("t-survive", None, Duration::ZERO);
        sv.start("t-survive", &ping(), &long_ping(), &survive_root(), None)
            .unwrap();
    }

    #[test]
    #[ignore = "manual: second half of the survive check"]
    fn survive_2_check_and_stop() {
        let sv = Supervisor::new(survive_root());
        assert!(
            sv.running("t-survive").unwrap().is_some(),
            "service did not survive its parent exiting"
        );
        assert!(sv.stop("t-survive", None, Duration::ZERO).unwrap());
    }
}
