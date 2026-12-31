//! `litenv tray`: an icon next to the clock. Its menu runs the same commands a terminal would.

#![cfg_attr(not(windows), allow(dead_code))]

use anyhow::Result;
#[cfg(not(windows))]
use anyhow::bail;
use serde_json::Value;
#[cfg(any(windows, test))]
use serde_json::json;

#[derive(Debug, PartialEq, Clone, Copy)]
enum Action {
    Dashboard,
    StopAll,
    Exit,
    Open(usize),
    Start(usize),
    Stop(usize),
}

const FIRST_PROJECT: u32 = 100;

impl Action {
    fn id(self) -> u32 {
        match self {
            Action::Dashboard => 1,
            Action::StopAll => 2,
            Action::Exit => 3,
            Action::Open(i) => FIRST_PROJECT + 3 * i as u32,
            Action::Start(i) => FIRST_PROJECT + 3 * i as u32 + 1,
            Action::Stop(i) => FIRST_PROJECT + 3 * i as u32 + 2,
        }
    }

    fn from_id(id: u32) -> Option<Action> {
        match id {
            1 => Some(Action::Dashboard),
            2 => Some(Action::StopAll),
            3 => Some(Action::Exit),
            _ if id >= FIRST_PROJECT => {
                let (i, what) = ((id - FIRST_PROJECT) / 3, (id - FIRST_PROJECT) % 3);
                let i = i as usize;
                Some([Action::Open(i), Action::Start(i), Action::Stop(i)][what as usize])
            }
            _ => None,
        }
    }
}

#[cfg(windows)]
const ICON: &[u8] = include_bytes!("../assets/litenv.ico");

#[cfg(any(windows, test))]
/// The image inside an .ico file that fits `want` pixels: the smallest that is as large, else the largest.
fn icon_image(ico: &[u8], want: i32) -> Option<&[u8]> {
    let count = usize::from(u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?));
    let number = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let mut images = Vec::new();
    for i in 0..count {
        let entry = 6 + 16 * i;
        // 0 stands for 256.
        let size = match *ico.get(entry)? {
            0 => 256,
            n => i32::from(n),
        };
        let (len, at) = (number(entry + 8)?, number(entry + 12)?);
        images.push((size, ico.get(at..at.checked_add(len)?)?));
    }
    images.sort_by_key(|(size, _)| (*size < want, (*size - want).abs()));
    images.first().map(|(_, image)| *image)
}

struct Entry {
    label: String,
    url: String,
    path: String,
    running: bool,
}

/// What the menu shows of `litenv projects`. `&` marks a shortcut letter in a menu, so it is doubled.
fn entries(projects: &[Value]) -> Vec<Entry> {
    let mut all: Vec<Entry> = projects
        .iter()
        .filter_map(|p| {
            let name = p["domain"].as_str().or_else(|| p["name"].as_str())?;
            let state = p["state"].as_str().unwrap_or("stopped");
            Some(Entry {
                label: format!("{}  ({state})", name.replace('&', "&&")),
                url: p["url"].as_str().unwrap_or("").to_string(),
                path: p["path"].as_str()?.to_string(),
                running: matches!(state, "running" | "partial"),
            })
        })
        .collect();
    // Stable, so names stay in order within each group.
    all.sort_by_key(|e| !e.running);
    all
}

/// Ends the tray icon, which keeps the program file in use. False when there was none.
pub fn close() -> bool {
    #[cfg(windows)]
    return win::close();
    #[cfg(not(windows))]
    false
}

pub fn run(stop: bool, foreground: bool, json_out: bool) -> Result<()> {
    #[cfg(not(windows))]
    {
        let _ = (stop, foreground, json_out);
        bail!("the tray icon is Windows only; `litenv ui` does the same in a browser");
    }
    #[cfg(windows)]
    {
        if stop {
            let stopped = win::close();
            if json_out {
                println!("{}", json!({ "ok": true, "stopped": stopped }));
            } else {
                println!(
                    "{}",
                    if stopped {
                        "the tray icon is closed"
                    } else {
                        "there was no tray icon"
                    }
                );
            }
            return Ok(());
        }
        if foreground {
            return win::serve();
        }
        let already = win::find().is_some();
        if !already {
            win::spawn()?;
        }
        if json_out {
            println!("{}", json!({ "ok": true, "already_running": already }));
        } else if already {
            println!("the LitEnv tray icon is there already (next to the clock)");
        } else {
            println!(
                "LitEnv is next to the clock now; right-click it. Close it with `litenv tray --stop`"
            );
        }
        Ok(())
    }
}

#[cfg(windows)]
mod win {
    use super::{Action, Entry, ICON, entries, icon_image};
    use crate::{paths, projects};
    use anyhow::{Context, Result, bail};
    use std::cell::RefCell;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
        ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const CLASS: &str = "LitEnvTray";
    /// What the icon sends to our window.
    const WM_TRAY: u32 = WM_APP + 1;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    struct State {
        projects: Vec<Entry>,
        /// Explorer's "the taskbar is new" message: the icon has to be added again.
        restarted: u32,
    }

    thread_local! {
        static STATE: RefCell<State> = const {
            RefCell::new(State { projects: Vec::new(), restarted: 0 })
        };
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn find() -> Option<HWND> {
        let class = wide(CLASS);
        // SAFETY: a valid zero-terminated class name; no window title.
        let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
        (!hwnd.is_null()).then_some(hwnd)
    }

    pub fn close() -> bool {
        // SAFETY: posting to a window that may be gone only fails.
        find().is_some_and(|w| unsafe { PostMessageW(w, WM_CLOSE, 0, 0) } != 0)
    }

    /// Starts the icon as a process of its own, so the terminal is free again.
    pub fn spawn() -> Result<()> {
        crate::proc::keep_std_handles_private();
        let mut child = Command::new(crate::paths::this_exe()?)
            .args(["tray", "--foreground"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("starting the tray process")?;
        for _ in 0..50 {
            if find().is_some() {
                return Ok(());
            }
            if let Some(status) = child.try_wait()? {
                bail!("the tray process ended at once ({status})");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("the tray icon did not appear")
    }

    fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
        // SAFETY: all zero is a valid NOTIFYICONDATAW; the fields used are set below.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data
    }

    /// LitEnv's logo at the size of the notification area; Windows' plain icon if that fails.
    fn logo() -> HICON {
        // SAFETY: asks Windows for a number.
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let loaded = icon_image(ICON, size).map_or(std::ptr::null_mut(), |image| {
            // SAFETY: `image` is one whole image of the .ico and lives as long as the program.
            unsafe {
                CreateIconFromResourceEx(
                    image.as_ptr(),
                    image.len() as u32,
                    1,
                    0x0003_0000,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            }
        });
        if !loaded.is_null() {
            return loaded;
        }
        // SAFETY: a stock icon of Windows.
        unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
    }

    fn add_icon(hwnd: HWND) -> bool {
        let mut data = icon_data(hwnd);
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = logo();
        for (slot, c) in data
            .szTip
            .iter_mut()
            .zip(wide(concat!("LitEnv ", env!("CARGO_PKG_VERSION"))))
        {
            *slot = c;
        }
        // SAFETY: `data` is initialised.
        unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 }
    }

    pub fn serve() -> Result<()> {
        if find().is_some() {
            return Ok(());
        }
        let class = wide(CLASS);
        // SAFETY: plain Win32 calls with pointers that outlive them; the window and its messages
        // stay on this thread.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(window);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            if RegisterClassW(&wc) == 0 {
                bail!("could not register the tray window");
            }
            // Never shown; a top-level window also hears that Explorer restarted.
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                bail!("could not create the tray window");
            }
            let created = wide("TaskbarCreated");
            let restarted = RegisterWindowMessageW(created.as_ptr());
            STATE.with_borrow_mut(|s| s.restarted = restarted);
            if !add_icon(hwnd) {
                DestroyWindow(hwnd);
                bail!("Windows refused the tray icon");
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        match msg {
            WM_TRAY => match l as u32 {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONDBLCLK => act(hwnd, Action::Dashboard),
                _ => {}
            },
            WM_CLOSE => {
                // SAFETY: our own window.
                unsafe { DestroyWindow(hwnd) };
            }
            WM_DESTROY => {
                let data = icon_data(hwnd);
                // SAFETY: removes the icon this window added.
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                    PostQuitMessage(0);
                }
            }
            _ if msg != 0 && msg == STATE.with_borrow(|s| s.restarted) => {
                add_icon(hwnd);
            }
            // SAFETY: passing on what we were given.
            _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
        0
    }

    fn item(menu: HMENU, action: Action, label: &str, enabled: bool) {
        let label = wide(label);
        let flags = if enabled {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        // SAFETY: a menu we created and a zero-terminated label.
        unsafe { AppendMenuW(menu, flags, action.id() as usize, label.as_ptr()) };
    }

    fn separator(menu: HMENU) {
        // SAFETY: a menu we created.
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()) };
    }

    fn show_menu(hwnd: HWND) {
        let list = paths::home()
            .map(|home| entries(&projects::collect(&home, projects::ca_trusted(&home))))
            .unwrap_or_default();
        // SAFETY: menus are created, shown and destroyed here; the handles do not leave.
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            // A heading, not a command.
            let title = wide(concat!("LitEnv ", env!("CARGO_PKG_VERSION")));
            AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, title.as_ptr());
            separator(menu);
            item(menu, Action::Dashboard, "Open dashboard", true);
            separator(menu);
            for (i, p) in list.iter().enumerate() {
                let sub = CreatePopupMenu();
                item(sub, Action::Open(i), "Open in browser", p.running);
                item(sub, Action::Start(i), "Start", !p.running);
                item(sub, Action::Stop(i), "Stop", p.running);
                let label = wide(&p.label);
                AppendMenuW(menu, MF_POPUP, sub as usize, label.as_ptr());
            }
            if !list.is_empty() {
                separator(menu);
            }
            item(menu, Action::StopAll, "Stop everything", true);
            item(menu, Action::Exit, "Close this icon", true);
            STATE.with_borrow_mut(|s| s.projects = list);
            let mut at = POINT { x: 0, y: 0 };
            GetCursorPos(&mut at);
            // Without this the menu stays open when the user clicks elsewhere.
            SetForegroundWindow(hwnd);
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            id
        };
        if let Some(action) = Action::from_id(chosen as u32) {
            act(hwnd, action);
        }
    }

    fn open(url: &str) {
        let (verb, file) = (wide("open"), wide(url));
        // SAFETY: both strings outlive the call.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
    }

    fn complain(text: &str) {
        let (text, title) = (wide(text), wide("LitEnv"));
        // SAFETY: both strings outlive the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
            )
        };
    }

    /// Runs `litenv <args>` without a window; a failure is shown to the user. On its own thread:
    /// starting a site takes seconds and the menu must keep working.
    fn command(args: &'static [&'static str], dir: Option<String>) {
        std::thread::spawn(move || {
            let Ok(exe) = crate::paths::this_exe() else {
                return;
            };
            let mut c = Command::new(exe);
            c.args(args).creation_flags(CREATE_NO_WINDOW);
            if let Some(dir) = dir {
                c.current_dir(dir);
            }
            match c.output() {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    let why = serde_json::from_str::<serde_json::Value>(&text)
                        .ok()
                        .and_then(|v| v["error"].as_str().map(String::from))
                        .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).into_owned());
                    complain(&format!("litenv {} failed:\n\n{why}", args.join(" ")));
                }
                Err(e) => complain(&format!("could not run litenv: {e}")),
            }
        });
    }

    /// `litenv ui` starts the dashboard if it is not running and says where it is. It stays on when
    /// this icon is closed.
    fn dashboard() -> Result<String> {
        let out = Command::new(crate::paths::this_exe()?)
            .args(["ui", "--no-open", "--json"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["url"].as_str().map(String::from))
            .with_context(|| format!("the dashboard did not start: {text}"))
    }

    fn act(hwnd: HWND, action: Action) {
        let project = |i: usize| {
            STATE.with_borrow(|s| s.projects.get(i).map(|p| (p.url.clone(), p.path.clone())))
        };
        match action {
            Action::Dashboard => match dashboard() {
                Ok(url) => open(&url),
                Err(e) => complain(&format!("{e:#}")),
            },
            Action::StopAll => command(&["down", "--all", "--json"], None),
            // SAFETY: our own window.
            Action::Exit => unsafe {
                DestroyWindow(hwnd);
            },
            Action::Open(i) => {
                if let Some((url, _)) = project(i).filter(|(url, _)| !url.is_empty()) {
                    open(&url);
                }
            }
            Action::Start(i) => {
                if let Some((_, path)) = project(i) {
                    command(&["up", "--json"], Some(path));
                }
            }
            Action::Stop(i) => {
                if let Some((_, path)) = project(i) {
                    command(&["down", "--json"], Some(path));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_has_an_image_for_every_tray_size() {
        let ico = include_bytes!("../assets/litenv.ico");
        // A 40-byte bitmap header starts each image; its second number is the width.
        for (want, got) in [(16, 16), (20, 20), (28, 32), (96, 64)] {
            let image = icon_image(ico, want).unwrap();
            assert_eq!(image[4], got, "for {want}");
        }
        assert!(icon_image(&ico[..20], 16).is_none());
    }

    #[test]
    fn every_menu_item_has_its_own_number() {
        let all = [
            Action::Dashboard,
            Action::StopAll,
            Action::Exit,
            Action::Open(0),
            Action::Start(0),
            Action::Stop(0),
            Action::Open(41),
            Action::Stop(41),
        ];
        for a in all {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert_eq!(Action::from_id(0), None);
    }

    #[test]
    fn the_menu_lists_projects_with_their_state() {
        let list = entries(&[
            json!({ "domain": "a.test", "state": "running", "url": "http://a.test", "path": "C:/a" }),
            json!({ "name": "b&c", "state": "error", "path": "C:/b" }),
            json!({ "name": "nopath" }),
        ]);
        assert_eq!(list.len(), 2);
        assert!(list[0].running && list[0].label == "a.test  (running)");
        assert!(!list[1].running && list[1].label.starts_with("b&&c"));
    }
}
