//! Process supervisor: start a service detached from the terminal, remember it in
//! `run/<name>.json`, check that it is still the same process, stop it.
//!
//! A pid alone is not trusted: Windows reuses pids, so a service counts as alive only if the pid exists,
//! has not exited, runs the executable we started, and was created when we started it. The last part
//! matters for shared programs: `npm` runs in `cmd.exe`, and so does the user's own terminal.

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
    /// Creation time of the process, in Unix seconds.
    pub started: u64,
    /// Linux: which start of the system, and when in it. Unlike `started` it does not move when the clock
    /// is corrected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<String>,
}

pub struct Supervisor {
    root: PathBuf,
}

/// How to start a service again, kept beside its record while `watch` should look after it.
#[derive(Serialize, Deserialize)]
struct Spec {
    exe: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    port: Option<u16>,
    envs: Vec<(String, String)>,
}

/// Only one `litenv` at a time may start or stop services: two at once would pick the same free ports.
/// Released when the returned file is dropped, also if the process dies. Never take it twice in one
/// command; the second call would wait for the first.
pub fn lock(home: &Path) -> Result<fs::File> {
    fs::create_dir_all(home)?;
    let path = home.join(".lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    if file.try_lock().is_err() {
        eprintln!("waiting for another litenv command to finish...");
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
    }
    Ok(file)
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

    /// The saved record for `name`, whether or not the process still exists. A damaged record (a power
    /// cut can leave an empty file) counts as none: it must not block every command.
    pub fn load(&self, name: &str) -> Result<Option<Svc>> {
        check_name(name)?;
        match fs::read(self.state_path(name)) {
            Ok(t) => Ok(serde_json::from_slice(&t).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The record for `name` only if that exact process is still running.
    pub fn running(&self, name: &str) -> Result<Option<Svc>> {
        Ok(self.load(name)?.filter(alive))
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
                let up = alive(&s);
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
            started: created(child.id()).unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            }),
            stamp: stamp(child.id()),
        };
        // Dropping `child` does not kill it; the service now outlives this process.
        drop(child);
        let state = self.state_path(name);
        let tmp = state.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&svc)?)?;
        fs::rename(&tmp, &state)?;
        Ok(svc)
    }

    fn spec_path(&self, name: &str) -> PathBuf {
        self.root.join("run").join(format!("{name}.restart"))
    }

    /// Lets `watch` start `name` again with these, should it end on its own.
    pub fn keep_alive(
        &self,
        name: &str,
        exe: &Path,
        args: &[String],
        cwd: &Path,
        port: Option<u16>,
        envs: &[(&str, &str)],
    ) -> Result<()> {
        check_name(name)?;
        let spec = Spec {
            exe: exe.to_path_buf(),
            args: args.to_vec(),
            cwd: cwd.to_path_buf(),
            port,
            envs: envs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let path = self.spec_path(name);
        fs::write(&path, serde_json::to_string(&spec)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    pub fn kept_alive(&self, name: &str) -> bool {
        check_name(name).is_ok() && self.spec_path(name).is_file()
    }

    pub fn let_go(&self, name: &str) {
        let _ = fs::remove_file(self.spec_path(name));
    }

    /// Starts a service that ended, as it was started before.
    pub fn restart(&self, name: &str) -> Result<Svc> {
        check_name(name)?;
        let text =
            fs::read(self.spec_path(name)).with_context(|| format!("no record of {name}"))?;
        let spec: Spec = serde_json::from_slice(&text)?;
        let envs: Vec<(&str, &str)> = spec
            .envs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.start_with_env(name, &spec.exe, &spec.args, &spec.cwd, spec.port, &envs)
    }

    /// Stops `name`. `graceful` (for example `nginx -s quit`) is tried first and given `grace` to work;
    /// whatever is still running after that is terminated. Returns false if it was not running.
    pub fn stop(&self, name: &str, graceful: Option<Command>, grace: Duration) -> Result<bool> {
        check_name(name)?;
        // First, so that `watch` does not take the stop for a crash.
        self.let_go(name);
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
            wait_until(grace, || !alive(&svc));
        }
        if alive(&svc) {
            terminate(svc.pid)?;
            if !wait_until(Duration::from_secs(5), || !alive(&svc)) {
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

/// Sets a named event of another process. Apache is told to reload and stop this way.
#[cfg(windows)]
pub fn set_event(name: &str) -> Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: `wide` ends in a zero and outlives the call; a null handle is checked before use.
    let ok = unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr());
        if h.is_null() {
            false
        } else {
            let set = SetEvent(h) != 0;
            CloseHandle(h);
            set
        }
    };
    if !ok {
        bail!(
            "could not signal '{name}': {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_event(name: &str) -> Result<()> {
    bail!("'{name}': events are a Windows thing")
}

/// Process `pid` is running the program `exe`.
#[cfg(windows)]
pub fn runs(pid: u32, exe: &str) -> bool {
    sys::image(pid).is_some_and(|path| same_file(&path, exe))
}

/// Ends `pid` if its program lies in `dir`. For a child that outlived the service that started it.
#[cfg(windows)]
pub fn end_if_from(pid: u32, dir: &Path) -> bool {
    let from_dir = sys::image(pid).is_some_and(|exe| {
        let real = |p: &Path| p.canonicalize().map(|p| p.to_string_lossy().to_lowercase());
        match (real(Path::new(&exe)), real(dir)) {
            (Ok(exe), Ok(dir)) => Path::new(&exe).starts_with(dir),
            _ => false,
        }
    });
    from_dir
        && terminate(pid).is_ok()
        && wait_until(Duration::from_secs(5), || sys::image(pid).is_none())
}

#[cfg(unix)]
pub fn end_if_from(pid: u32, dir: &Path) -> bool {
    let from_dir = sys::image(pid).is_some_and(|exe| {
        matches!((exe.canonicalize(), dir.canonicalize()), (Ok(exe), Ok(root)) if exe.starts_with(&root))
    });
    from_dir
        && terminate(pid).is_ok()
        && wait_until(Duration::from_secs(5), || sys::image(pid).is_none())
}

/// How far a recorded start may be from the creation time of the process.
const START_SLACK: u64 = 5;

/// Whether the process that has the pid now is the one that was recorded.
#[cfg(any(unix, test))]
fn same_start(recorded: u64, stamp: Option<&str>, now: u64, now_stamp: Option<&str>) -> bool {
    match (stamp, now_stamp) {
        (Some(recorded), Some(now)) => recorded == now,
        _ => now.abs_diff(recorded) <= START_SLACK,
    }
}

#[cfg(windows)]
fn stamp(_pid: u32) -> Option<String> {
    None
}

#[cfg(unix)]
use sys::stamp;

#[cfg(windows)]
fn alive(s: &Svc) -> bool {
    runs(s.pid, &s.exe) && created(s.pid).is_some_and(|t| t.abs_diff(s.started) <= START_SLACK)
}

/// An update renames the running program to `name.exe.old` (or `name.exe.<number>.old`) and puts the
/// new one in its place. The process is still the same service.
#[cfg(windows)]
fn before_update(image: &str) -> &str {
    let Some(rest) = image.strip_suffix(".old") else {
        return image;
    };
    match rest.rsplit_once('.') {
        Some((name, number)) if number.chars().all(|c| c.is_ascii_digit()) => name,
        _ => rest,
    }
}

/// Windows reports the real path of a program, also when it was started through a junction, so both
/// sides are resolved first.
#[cfg(windows)]
fn same_file(a: &str, b: &str) -> bool {
    let real = |p: &str| {
        let r = fs::canonicalize(p).map_or(p.to_string(), |r| r.to_string_lossy().into_owned());
        let r = r.strip_prefix(r"\\?\").unwrap_or(&r);
        r.replace('/', "\\").to_lowercase()
    };
    real(before_update(a)) == real(before_update(b))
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
    // Its own console, without a window. Not DETACHED_PROCESS: with no console at all, every program the
    // service starts (npm -> node) opens a console window of its own and writes there, not to our log.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
    sys::stop_inheriting_std_handles();
}

#[cfg(unix)]
pub(crate) fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid is async-signal-safe, which is all that may run between fork and exec. A session of
    // its own: closing the terminal does not reach it, and it can be ended with everything it started.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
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

    /// Executable path of `pid`, if it is still running.
    pub fn image(pid: u32) -> Option<String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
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
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// When `pid` was created, in Unix seconds.
    pub fn created(pid: u32) -> Option<u64> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut made, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: `h` is a valid handle we own; the four structs outlive the call.
        let ok = unsafe { GetProcessTimes(h, &mut made, &mut exit, &mut kernel, &mut user) } != 0;
        // SAFETY: closing the handle opened above.
        unsafe { CloseHandle(h) };
        // 100 ns ticks since 1601.
        let ticks = (u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime);
        ok.then(|| (ticks / 10_000_000).saturating_sub(11_644_473_600))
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
pub use sys::created;

#[cfg(windows)]
fn terminate(pid: u32) -> Result<()> {
    sys::terminate(pid).with_context(|| format!("terminating pid {pid}"))
}

#[cfg(unix)]
pub fn runs(pid: u32, exe: &str) -> bool {
    sys::image(pid).is_some_and(|path| {
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        real(&path) == real(Path::new(exe))
    })
}

/// The pid and the moment it was created. Not the program's path: a launcher script (`npm`) runs as its
/// interpreter.
#[cfg(unix)]
fn alive(s: &Svc) -> bool {
    created(s.pid)
        .is_some_and(|t| same_start(s.started, s.stamp.as_deref(), t, stamp(s.pid).as_deref()))
}

#[cfg(unix)]
pub use sys::created;

/// Asks the service and everything it started to end; what has not after a few seconds is killed.
#[cfg(unix)]
fn terminate(pid: u32) -> Result<()> {
    sys::signal_group(pid, libc::SIGTERM).with_context(|| format!("terminating pid {pid}"))?;
    if !wait_until(Duration::from_secs(3), || created(pid).is_none()) {
        sys::signal_group(pid, libc::SIGKILL).with_context(|| format!("killing pid {pid}"))?;
    }
    Ok(())
}

#[cfg(unix)]
mod sys {
    use std::fs;
    use std::path::PathBuf;

    /// What `/proc/<pid>/stat` says after the program's name: the state, then numbers. `None` once the
    /// process has ended, also while nobody has collected its exit status.
    fn stat(pid: u32) -> Option<Vec<String>> {
        // Collects our own child if it has ended; does nothing for any other process.
        if let Ok(own) = libc::pid_t::try_from(pid) {
            // SAFETY: waiting for one given pid without blocking; a null status pointer is allowed.
            unsafe { libc::waitpid(own, std::ptr::null_mut(), libc::WNOHANG) };
        }
        let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name is in brackets and may itself hold spaces and brackets.
        let rest = &text[text.rfind(')')? + 1..];
        let fields: Vec<String> = rest.split_whitespace().map(String::from).collect();
        (!matches!(fields.first()?.as_str(), "Z" | "X")).then_some(fields)
    }

    /// Executable path of `pid`, if it is still running.
    pub fn image(pid: u32) -> Option<PathBuf> {
        stat(pid)?;
        let path = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        // The file was replaced (an update) while the program runs.
        let text = path.to_string_lossy();
        Some(match text.strip_suffix(" (deleted)") {
            Some(before) => PathBuf::from(before),
            None => path,
        })
    }

    /// The boot and the clock tick `pid` was started at.
    pub fn stamp(pid: u32) -> Option<String> {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(format!("{}:{}", boot.trim(), stat(pid)?.get(19)?))
    }

    /// When `pid` was created, in Unix seconds.
    pub fn created(pid: u32) -> Option<u64> {
        // The 22nd field of the file, counted in clock ticks since the system started.
        let ticks: u64 = stat(pid)?.get(19)?.parse().ok()?;
        let boot: u64 = fs::read_to_string("/proc/stat")
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        // SAFETY: asking for a constant of the system.
        let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        Some(boot + ticks / per_second.max(1))
    }

    /// Signals the process group `pid` leads, or just `pid` if it leads none.
    pub fn signal_group(pid: u32, signal: i32) -> std::io::Result<()> {
        // 0 and 1 would reach far more than one service.
        let pid = libc::pid_t::try_from(pid)
            .ok()
            .filter(|p| *p > 1)
            .ok_or_else(|| std::io::Error::other("not a service's pid"))?;
        // SAFETY: plain system calls with a checked pid.
        if unsafe { libc::kill(-pid, signal) } == 0 || unsafe { libc::kill(pid, signal) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        // It ended on its own meanwhile.
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        Err(error)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_step_of_the_clock_does_not_change_which_process_it_is() {
        assert!(same_start(1000, Some("boot:7"), 4600, Some("boot:7")));
        assert!(!same_start(1000, Some("boot:7"), 1000, Some("boot:8")));
        // A record from an earlier LitEnv has only the time.
        assert!(same_start(1000, None, 1002, Some("boot:7")));
        assert!(!same_start(1000, None, 4600, Some("boot:7")));
    }

    fn ping() -> PathBuf {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        PathBuf::from(root).join("System32\\ping.exe")
    }

    fn long_ping() -> Vec<String> {
        ["-n", "120", "127.0.0.1"].map(String::from).to_vec()
    }

    #[test]
    fn a_program_renamed_by_an_update_is_still_its_service() {
        let d = tempfile::tempdir().unwrap();
        let sup = Supervisor::new(d.path());
        let exe = d.path().join("tool.exe");
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/PING.EXE");
        fs::copy(ping, &exe).unwrap();
        let args = ["-n", "30", "127.0.0.1"].map(String::from);
        sup.start("a", &exe, &args, d.path(), None).unwrap();
        for aside in ["tool.exe.old", "tool.exe.41.old"] {
            let current = sup.running("a").unwrap().expect("running");
            assert_eq!(current.exe, exe.to_string_lossy());
            let from = if aside == "tool.exe.old" {
                "tool.exe"
            } else {
                "tool.exe.old"
            };
            fs::rename(d.path().join(from), d.path().join(aside)).unwrap();
            assert!(sup.running("a").unwrap().is_some(), "{aside}");
        }
        sup.stop("a", None, Duration::from_secs(2)).unwrap();
        assert!(sup.running("a").unwrap().is_none());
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
        assert!(!alive(&svc));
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
        assert!(wait_until(Duration::from_secs(10), || !alive(&svc)));
        let log = fs::read_to_string(sv.log_path("t-log")).unwrap();
        assert!(log.contains("127.0.0.1"), "{log}");
    }

    #[test]
    fn output_of_a_grandchild_goes_to_the_log_file_too() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let cmd = PathBuf::from(root).join("System32\\cmd.exe");
        let args = ["/d", "/c", "ping", "-n", "1", "127.0.0.1"].map(String::from);
        let svc = sv.start("t-child", &cmd, &args, d.path(), None).unwrap();
        assert!(wait_until(Duration::from_secs(10), || !alive(&svc)));
        let log = fs::read_to_string(sv.log_path("t-child")).unwrap();
        assert!(log.contains("127.0.0.1"), "{log}");
    }

    #[test]
    fn only_a_program_from_the_given_folder_is_ended() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start("t-orphan", &ping(), &long_ping(), d.path(), None)
            .unwrap();
        assert!(!end_if_from(svc.pid, d.path()));
        assert!(alive(&svc));
        assert!(end_if_from(svc.pid, ping().parent().unwrap()));
        assert!(!alive(&svc));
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
        // same pid and program, created at another time: not ours either (the user's own cmd.exe, say)
        let mut old = svc.clone();
        old.started -= 3600;
        fs::write(
            sv.state_path("t-stale"),
            serde_json::to_string(&old).unwrap(),
        )
        .unwrap();
        assert!(sv.running("t-stale").unwrap().is_none());
        assert!(!sv.stop("t-stale", None, Duration::ZERO).unwrap());
        assert!(
            alive(&svc),
            "stop must not touch a process we did not start"
        );
        // clean up the real process
        terminate(svc.pid).unwrap();
        // a pid that cannot exist
        let mut gone = svc;
        gone.pid = u32::MAX - 1;
        assert!(!alive(&gone));
    }

    #[test]
    fn a_program_started_through_a_junction_is_recognised() {
        let d = tempfile::tempdir().unwrap();
        let (real, link) = (d.path().join("real"), d.path().join("link"));
        fs::create_dir_all(&real).unwrap();
        fs::copy(ping(), real.join("ping.exe")).unwrap();
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink failed");
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start(
                "t-link",
                &link.join("ping.exe"),
                &long_ping(),
                d.path(),
                None,
            )
            .unwrap();
        let seen = sv.running("t-link").unwrap().is_some();
        terminate(svc.pid).unwrap();
        assert!(seen);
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
        assert!(!alive(&svc));
    }

    #[test]
    fn a_second_command_waits_for_the_first() {
        let d = tempfile::tempdir().unwrap();
        let first = lock(d.path()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let home = d.path().to_path_buf();
        let second = std::thread::spawn(move || {
            let _held = lock(&home).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        drop(first);
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok());
        second.join().unwrap();
    }

    #[test]
    fn a_damaged_record_does_not_block_the_others() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = sv
            .start("t-good", &ping(), &long_ping(), d.path(), None)
            .unwrap();
        fs::write(sv.state_path("t-bad"), "").unwrap();
        let names: Vec<String> = sv
            .list()
            .unwrap()
            .into_iter()
            .map(|(s, _)| s.name)
            .collect();
        let bad = sv.running("t-bad").unwrap();
        terminate(svc.pid).unwrap();
        assert_eq!(names, ["t-good"]);
        assert!(bad.is_none());
        assert!(!sv.stop("t-bad", None, Duration::ZERO).unwrap());
        assert!(!sv.state_path("t-bad").exists());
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

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;

    fn start(sv: &Supervisor, name: &str, dir: &Path, script: &str) -> Svc {
        let args = ["-c".to_string(), script.to_string()];
        sv.start(name, Path::new("/bin/sh"), &args, dir, None)
            .unwrap()
    }

    #[test]
    fn start_check_stop_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = start(&sv, "a", d.path(), "sleep 60");
        assert_eq!(sv.running("a").unwrap().unwrap().pid, svc.pid);
        assert!(sv.stop("a", None, Duration::ZERO).unwrap());
        assert!(!alive(&svc));
        assert!(!sv.stop("a", None, Duration::ZERO).unwrap());
    }

    #[test]
    fn a_program_that_ended_is_not_running() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = start(&sv, "a", d.path(), "echo hello");
        assert!(wait_until(Duration::from_secs(10), || !alive(&svc)));
        assert_eq!(fs::read_to_string(sv.log_path("a")).unwrap(), "hello\n");
    }

    #[test]
    fn stopping_ends_what_the_service_started_too() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        start(&sv, "a", d.path(), "sleep 60 & echo $! > child; wait");
        let file = d.path().join("child");
        assert!(wait_until(Duration::from_secs(10), || {
            fs::read_to_string(&file).is_ok_and(|t| t.ends_with('\n'))
        }));
        let child: u32 = fs::read_to_string(&file).unwrap().trim().parse().unwrap();
        assert!(created(child).is_some());
        sv.stop("a", None, Duration::ZERO).unwrap();
        assert!(wait_until(Duration::from_secs(10), || created(child).is_none()));
    }

    #[test]
    fn a_reused_pid_does_not_count() {
        let d = tempfile::tempdir().unwrap();
        let sv = Supervisor::new(d.path());
        let svc = start(&sv, "a", d.path(), "sleep 60");
        let mut old = svc.clone();
        old.stamp = Some("another start".into());
        assert!(!alive(&old));
        // A record from an earlier LitEnv has only the time.
        old.stamp = None;
        old.started -= 3600;
        assert!(!alive(&old));
        terminate(svc.pid).unwrap();
    }
}
