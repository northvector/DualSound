//! Handle tray actions on the message pump even when the hidden GUI stops repainting.
use crate::shared::Shared;
use crate::update::{self, UpdateState};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{menu::MenuEvent, MouseButton, MouseButtonState, TrayIconEvent};
use tray_icon::{Icon, TrayIconBuilder};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WM_HOTKEY,
};

pub const MENU_SHOW: &str = "show";
pub const MENU_STREAM: &str = "stream";
pub const MENU_QUIT: &str = "quit";
pub const MENU_UPDATE: &str = "update";
pub const MENU_WIDGET: &str = "widget";
pub const MENU_MIC: &str = "mic";
pub const MENU_MIC_SETUP: &str = "mic-setup";
const HOTKEY_OVERLAY: i32 = 1;

pub fn spawn(shared: Arc<Shared>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            if let Err(err) = run(&shared) {
                shared.log(format!("Tray icon unavailable: {err}"));
            }
        })
        .expect("failed to spawn tray thread")
}

pub fn check_update(shared: &Shared) {
    match shared.update.lock().clone() {
        UpdateState::Ready(_) => {
            update::RESTART.store(true, Ordering::Release);
            shared.quit.store(true, Ordering::Release);
        }
        UpdateState::Checking | UpdateState::Downloading(_) => (),
        _ => shared.update_requested.store(true, Ordering::Release),
    }
}

fn events(shared: &Arc<Shared>) {
    let mut toggle = TrayIconEvent::receiver().try_iter().any(|e| {
        matches!(
            e,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        )
    });
    let mut stream = false;
    while let Ok(event) = MenuEvent::receiver().try_recv() {
        match event.id.0.as_str() {
            MENU_SHOW => toggle = true,
            MENU_STREAM => stream = true,
            MENU_MIC => crate::mic::toggle(shared),
            MENU_QUIT => shared.quit.store(true, Ordering::Release),
            MENU_UPDATE => check_update(shared),
            MENU_WIDGET => {
                if let Err(e) = crate::widget::install(false) {
                    shared.log(format!("Widget setup: {e}"));
                }
            }
            MENU_MIC_SETUP => {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    if let Err(e) = crate::mic::install() {
                        shared.log(format!("Mic setup: {e}"));
                    }
                });
            }
            _ => (),
        }
    }
    if stream {
        shared.update_settings(|s| s.streaming_enabled = !s.streaming_enabled);
    }

    if toggle || shared.overlay_requested.load(Ordering::Acquire) {
        while shared.pad_rx.try_recv().is_ok() {}
        crate::console::toggle(shared.overlay_requested.swap(false, Ordering::AcqRel));
    }
}

fn run(shared: &Arc<Shared>) -> anyhow::Result<()> {
    let menu = Menu::new();
    let show = MenuItem::with_id(MENU_SHOW, "Show / hide window", true, None);
    let stream = CheckMenuItem::with_id(
        MENU_STREAM,
        "Stream audio to controllers",
        true,
        false,
        None,
    );
    let update = MenuItem::with_id(MENU_UPDATE, "Check for updates", true, None);
    let widget = MenuItem::with_id(
        MENU_WIDGET,
        "Install Xbox Game Bar widget",
        crate::widget::bundled(),
        None,
    );
    let mic = CheckMenuItem::with_id(MENU_MIC, "Controller microphone", false, false, None);
    let setup = MenuItem::with_id(
        MENU_MIC_SETUP,
        "Install mic driver (restarts USB hubs)...",
        cfg!(mic_bundled),
        None,
    );
    let quit = MenuItem::with_id(MENU_QUIT, "Quit", true, None);
    menu.append_items(&[
        &show,
        &PredefinedMenuItem::separator(),
        &stream,
        &mic,
        &setup,
        &update,
        &widget,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    let mut active = false;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("DualSound")
        .with_icon(make_icon(active))
        .build()?;

    // Game overlay hotkey: Ctrl+Alt+D, delivered to this thread's message queue.
    let hotkey = unsafe {
        RegisterHotKey(
            None,
            HOTKEY_OVERLAY,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            u32::from(b'D'),
        )
    };
    if let Err(err) = &hotkey {
        shared.log(format!("Ctrl+Alt+D overlay hotkey unavailable: {err}"));
    }

    let mut last_sync = Instant::now() - Duration::from_secs(1);
    let mut last_tooltip = String::new();
    while !shared.quitting() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 == HOTKEY_OVERLAY as usize {
                    shared
                        .overlay_requested
                        .store(true, std::sync::atomic::Ordering::Release);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        events(shared);
        if shared.quitting() {
            crate::console::close();
        }
        if last_sync.elapsed() >= Duration::from_millis(400) {
            last_sync = Instant::now();
            let settings = shared.settings();
            stream.set_checked(settings.streaming_enabled);

            let status = shared.status.lock().clone();
            mic.set_enabled(status.mic_owner.is_some());
            mic.set_checked(status.mic_enabled);
            let count = status
                .controllers
                .values()
                .filter(|c| c.source.is_some())
                .count();
            let streaming = count > 0;
            if streaming != active {
                active = streaming;
                let _ = tray.set_icon(Some(make_icon(active)));
            }
            let tooltip = format!(
                "DualSound - {} connected, {count} streaming",
                status.controllers.len()
            );
            let tooltip = if status.mic_enabled {
                format!("{tooltip} · mic on")
            } else {
                tooltip
            };
            if tooltip != last_tooltip {
                let _ = tray.set_tooltip(Some(&tooltip));
                last_tooltip = tooltip;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if hotkey.is_ok() {
        unsafe {
            let _ = UnregisterHotKey(None, HOTKEY_OVERLAY);
        }
    }
    drop(tray);
    Ok(())
}

/// The embedded app icon (resource 1), or its green-waves variant while streaming
/// (resource 2). Falls back to a drawn badge if the resources are missing.
fn make_icon(active: bool) -> Icon {
    Icon::from_resource(if active { 2 } else { 1 }, None).unwrap_or_else(|_| drawn_icon(active))
}

/// 32x32 icon: a rounded controller-ish badge, blue while streaming, grey when idle.
fn drawn_icon(active: bool) -> Icon {
    const SIZE: u32 = 32;
    let (r, g, b) = if active {
        (0x4C, 0x7D, 0xFF)
    } else {
        (0x8A, 0x8F, 0x98)
    };
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let c = (SIZE as f32 - 1.0) / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt();
            let (pr, pg, pb, pa) = if d <= 15.5 {
                // Inner "speaker" grille: three white bars.
                let bar = (dy.abs() <= 7.0)
                    && [-6.0f32, 0.0, 6.0].iter().any(|bx| (dx - bx).abs() <= 1.5);
                if bar {
                    (0xFF, 0xFF, 0xFF, 0xFF)
                } else {
                    (r, g, b, 0xFF)
                }
            } else {
                (0, 0, 0, 0)
            };
            rgba.extend_from_slice(&[pr, pg, pb, pa]);
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).expect("valid icon")
}
