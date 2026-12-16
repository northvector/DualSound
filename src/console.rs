use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

pub const WINDOW_TITLE: &str = "DualSound";

fn show_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
}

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

use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
    WM_CLOSE, WS_EX_TOPMOST,
};
fn window() -> Option<HWND> {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), &HSTRING::from(WINDOW_TITLE)).ok()?;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid == std::process::id()).then_some(hwnd)
    }
}
pub fn close() {
    if let Some(hwnd) = window() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default());
        }
    }
}
pub fn toggle(overlay: bool) {
    if let Some(hwnd) = window() {
        unsafe {
            let topmost = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let hide = IsWindowVisible(hwnd).as_bool()
                && (!overlay || (topmost && GetForegroundWindow() == hwnd));
            let level = if overlay && !hide {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(hwnd, Some(level), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            if hide {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                show_window(hwnd);
            }
        }
    }
}
