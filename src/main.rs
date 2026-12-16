//! DualSound: streams Windows audio to a Bluetooth DualSense (speaker or headset
//! jack, switched automatically), from a terminal UI that minimizes to the system tray.

mod audio;
mod console;
mod ds4;
mod engine;
mod mic;
mod mic_dsp;
mod usb_mic;
mod protocol;
mod sbc;
mod settings;
mod shared;
mod tray;
mod tui;
mod update;
mod art;
mod api;
mod widget;

use shared::Shared;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const HELP: &str = "\
DualSound - Bluetooth audio router for the DualSense controller

USAGE: dualsound [--minimized] [--no-conhost] [--install-widget] [--install-mic]

By Northvector - https://github.com/northvector/DualSound

  --minimized        start hidden in the system tray
  --no-conhost       stay in the current terminal (Windows Terminal cannot hide to the tray)
  --install-widget   install the bundled Xbox Game Bar widget (asks for administrator rights)
  --install-mic      launch USBip driver setup (administrator rights, restarts USB hubs)

Settings: %APPDATA%\\DualSenseAudio\\settings.json
Log:      %APPDATA%\\DualSenseAudio\\dualsound.log
";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--help") || has("-h") {
        print!("{HELP}");
        return Ok(());
    }
    if has("--install-widget") {
        return widget::install(true);
    }
    if has("--install-mic") {
        return mic::install();
    }

    if !has("--no-conhost") && console::needs_conhost_relaunch() && console::relaunch_in_conhost() {
        return Ok(());
    }

    let instance = if has("--after-update") {
        console::single_instance_after_update()
    } else {
        console::single_instance()
    };
    let Some(_instance) = instance else {
        eprintln!("DualSound is already running.");
        return Ok(());
    };

    update::cleanup_old();
    audio::com_init();
    console::set_title();
    console::disable_quick_edit();

    let settings = settings::load();
    let shared = Arc::new(Shared::new(settings.clone()));
    shared.log(format!(
        "DualSound {} - settings: {}",
        env!("CARGO_PKG_VERSION"),
        settings::settings_path().display()
    ));
    console::install_close_handler(shared.clone());

    let _engine = engine::spawn(shared.clone());
    let tray = tray::spawn(shared.clone());
    let _updater = update::spawn(shared.clone());
    let _api = api::spawn(shared.clone());
    if let Err(err) = api::register_protocol() {
        shared.log(format!("Could not register the dualsound: link: {err}"));
    }

    if settings.start_minimized || has("--minimized") {
        console::hide();
    }

    let result = tui::run(shared.clone());

    shared.quit.store(true, Ordering::Release);
    let end = Instant::now() + Duration::from_secs(3);
    while !shared.engine_stopped.load(Ordering::Acquire) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = tray.join();
    if update::RESTART.load(Ordering::Acquire) {
        if let Err(err) = update::restart() {
            shared.log(format!("Could not restart into the update: {err}"));
        }
    }
    result
}
