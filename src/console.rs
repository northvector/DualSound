//! Console window management: hiding to the tray, single instance, clean shutdown.
//!
//! Hiding needs a real console window. Windows Terminal hosts console apps through a
//! pseudo console whose window cannot be hidden, so on start the app relaunches itself in
//! the classic console host (`conhost.exe`) unless `--no-conhost` is given.

use crate::shared::Shared;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Console::{
    GetConsoleMode, GetConsoleWindow, GetStdHandle, SetConsoleCtrlHandler, SetConsoleMode,
    SetConsoleTitleW, ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE, STD_INPUT_HANDLE,
};
use windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, GA_ROOTOWNER, HWND_NOTOPMOST,
    HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_RESTORE, SW_SHOW,
};
use std::sync::atomic::AtomicBool;

pub const WINDOW_TITLE: &str = "DualSense Audio";
pub const CHILD_ENV: &str = "DUALSENSE_AUDIO_CONHOST";

fn window() -> Option<HWND> {
    let hwnd = unsafe { GetConsoleWindow() };
    (!hwnd.0.is_null()).then_some(hwnd)
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// True when running under a pseudo console (Windows Terminal) rather than conhost.
pub fn needs_conhost_relaunch() -> bool {
    if std::env::var_os(CHILD_ENV).is_some() {
        return false;
    }
    match window() {
        Some(hwnd) => class_name(hwnd) != "ConsoleWindowClass",
        None => true,
    }
}

/// Starts this program inside conhost.exe. Returns true when the relaunched copy is
/// running and this process should exit.
pub fn relaunch_in_conhost() -> bool {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let conhost = std::path::Path::new(&system_root).join("System32").join("conhost.exe");
    let child = std::process::Command::new(conhost)
        .arg(exe)
        .args(std::env::args_os().skip(1))
        .env(CHILD_ENV, "1")
        .creation_flags(DETACHED_PROCESS)
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    // If conhost exits right away the relaunch did not work: stay in this terminal.
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end {
        if let Ok(Some(_)) = child.try_wait() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

pub fn hide() {
    if let Some(hwnd) = window() {
        unsafe {
            if OVERLAY.swap(false, Ordering::AcqRel) {
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn show() {
    if let Some(hwnd) = window() {
        show_window(hwnd);
    }
}

fn show_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn is_visible() -> bool {
    window().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
}

/// True when this window has the keyboard focus. Under a pseudo console (Windows
/// Terminal with `--no-conhost`) the console window is owned by the terminal's window.
pub fn is_foreground() -> bool {
    let Some(hwnd) = window() else {
        return false;
    };
    unsafe {
        let foreground = GetForegroundWindow();
        !foreground.0.is_null() && (foreground == hwnd || foreground == GetAncestor(hwnd, GA_ROOTOWNER))
    }
}

pub fn is_minimized() -> bool {
    window().is_some_and(|hwnd| unsafe { IsIconic(hwnd).as_bool() })
}

pub fn toggle() {
    if is_visible() {
        hide();
    } else {
        show();
    }
}

pub fn set_title() {
    unsafe {
        let _ = SetConsoleTitleW(&HSTRING::from(WINDOW_TITLE));
    }
}

/// Stops a mouse click in the console from freezing the UI (QuickEdit selection).
pub fn disable_quick_edit() {
    unsafe {
        let Ok(input) = GetStdHandle(STD_INPUT_HANDLE) else {
            return;
        };
        let mut mode = Default::default();
        if GetConsoleMode(input, &mut mode).is_ok() {
            let _ = SetConsoleMode(input, (mode & !ENABLE_QUICK_EDIT_MODE) | ENABLE_EXTENDED_FLAGS);
        }
    }
}

/// Holds the named mutex for the process lifetime. `None` if another instance runs;
/// that instance's window is brought to the front.
pub fn single_instance() -> Option<HANDLE> {
    let name = HSTRING::from("Local\\DualSenseAudioRs.SingleInstance");
    let handle = unsafe { CreateMutexW(None, true, &name) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let title = HSTRING::from(WINDOW_TITLE);
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR::null(), &title) } {
            show_window(hwnd);
        }
        return None;
    }
    Some(handle)
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

unsafe extern "system" fn on_console_event(_event: u32) -> BOOL {
    if let Some(shared) = SHARED.get() {
        // Closing the window kills the process once this returns; let the engine restore
        // the Windows default output first.
        shared.quit.store(true, Ordering::Release);
        let end = Instant::now() + Duration::from_secs(3);
        while !shared.engine_stopped.load(Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    BOOL(1)
}

pub fn install_close_handler(shared: Arc<Shared>) {
    let _ = SHARED.set(shared);
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_console_event), true);
    }
}

/// The window is shown as an always-on-top overlay (see `toggle_overlay`).
static OVERLAY: AtomicBool = AtomicBool::new(false);

/// Game overlay: shows the window above a (borderless / windowed) game and gives it the
/// focus so the controller can drive it, or hides it again. Bound to Ctrl+Alt+D and to
/// PS + Triangle on the controller; works while a game has the focus.
pub fn toggle_overlay() {
    let Some(hwnd) = window() else {
        return;
    };
    if is_visible() && (OVERLAY.load(Ordering::Acquire) || is_foreground()) {
        hide();
        return;
    }
    OVERLAY.store(true, Ordering::Release);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        // Windows only lets the foreground thread hand out the focus: borrow its input
        // queue for the call.
        let foreground = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(foreground, None);
        let this_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != this_thread
            && AttachThreadInput(this_thread, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(this_thread, fg_thread, false);
        }
    }
}

/// Like `single_instance`, but after an update the previous instance may still be
/// shutting down: keep trying for a few seconds.
pub fn single_instance_after_update() -> Option<HANDLE> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let name = HSTRING::from("Local\\DualSenseAudioRs.SingleInstance");
        let handle = unsafe { CreateMutexW(None, true, &name) }.ok()?;
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return Some(handle);
        }
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
        }
        if Instant::now() >= end {
            return single_instance();
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
