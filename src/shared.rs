//! State shared between the engine, the terminal UI and the tray icon.

use crate::settings::{self, Settings};
use crate::update::UpdateState;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::Write;
use crate::protocol::Buttons;
use crossbeam_channel::{Receiver, Sender};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

const LOG_LINES: usize = 300;

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub mic_available: bool,
    pub mic_enabled: bool,
    pub mic_message: String,
    pub controller: Option<ControllerInfo>,
    pub streaming: bool,
    /// Route currently used for the audio stream.
    pub active_headset: bool,
    /// Capture source in use while streaming.
    pub source_name: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ControllerInfo {
    pub name: String,
    pub bluetooth: bool,
    pub headphones_plugged: bool,
}

#[derive(Default)]
pub struct Stats {
    pub reports_produced: AtomicU64,
    pub reports_written: AtomicU64,
    pub queue_depth: AtomicU64,
    pub queue_max: AtomicU64,
    /// PCM buffered in the capture ring, microseconds.
    pub pcm_buffered_us: AtomicU64,
    pub underflows: AtomicU64,
    pub dropped_us: AtomicU64,
    pub hid_write_total_us: AtomicU64,
    pub hid_write_max_us: AtomicU64,
}

impl Stats {
    pub fn reset(&self) {
        for counter in [
            &self.reports_produced,
            &self.reports_written,
            &self.queue_depth,
            &self.queue_max,
            &self.pcm_buffered_us,
            &self.underflows,
            &self.dropped_us,
            &self.hid_write_total_us,
            &self.hid_write_max_us,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }

    pub fn max(counter: &AtomicU64, value: u64) {
        counter.fetch_max(value, Ordering::Relaxed);
    }
}

pub struct Shared {
    settings: Mutex<Settings>,
    settings_generation: AtomicU64,
    pub status: Mutex<Status>,
    pub stats: Stats,
    log: Mutex<VecDeque<String>>,
    log_file: Mutex<Option<std::fs::File>>,
    pub quit: AtomicBool,
    /// Set by the engine once it has released the controller and restored Windows defaults.
    pub engine_stopped: AtomicBool,
    /// Controller buttons held right now (`protocol::BTN_*`), 0 without a controller.
    pub pad_buttons: AtomicU32,
    /// Buttons newly pressed on the controller, in order, for the UI.
    pad_tx: Sender<Buttons>,
    pub pad_rx: Receiver<Buttons>,
    pub update: Mutex<UpdateState>,
    /// Set by the UI to run an update check now.
    pub update_requested: AtomicBool,
}

impl Shared {
    pub fn new(settings: Settings) -> Self {
        let log_file = std::fs::create_dir_all(settings::app_dir())
            .ok()
            .and_then(|_| std::fs::File::create(settings::app_dir().join("dualsound.log")).ok());
        let (pad_tx, pad_rx) = crossbeam_channel::bounded(64);
        Self {
            settings: Mutex::new(settings),
            settings_generation: AtomicU64::new(1),
            status: Mutex::new(Status::default()),
            stats: Stats::default(),
            log: Mutex::new(VecDeque::with_capacity(LOG_LINES)),
            log_file: Mutex::new(log_file),
            quit: AtomicBool::new(false),
            engine_stopped: AtomicBool::new(false),
            pad_buttons: AtomicU32::new(0),
            pad_tx,
            pad_rx,
            update: Mutex::new(UpdateState::Idle),
            update_requested: AtomicBool::new(false),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().clone()
    }

    pub fn settings_generation(&self) -> u64 {
        self.settings_generation.load(Ordering::Acquire)
    }

    /// Applies a change, bumps the generation and saves to disk.
    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        let snapshot = {
            let mut guard = self.settings.lock();
            change(&mut guard);
            *guard = guard.clone().sanitized();
            guard.clone()
        };
        self.settings_generation.fetch_add(1, Ordering::AcqRel);
        if let Err(err) = settings::save(&snapshot) {
            self.log(format!("Could not save settings: {err}"));
        }
    }

    pub fn log(&self, message: impl Into<String>) {
        let line = format!("{} {}", timestamp(), message.into());
        if let Some(file) = self.log_file.lock().as_mut() {
            let _ = writeln!(file, "{line}");
        }
        let mut log = self.log.lock();
        if log.len() == LOG_LINES {
            log.pop_front();
        }
        log.push_back(line);
    }

    pub fn log_lines(&self, count: usize) -> Vec<String> {
        let log = self.log.lock();
        log.iter().rev().take(count).rev().cloned().collect()
    }

    /// Records the controller's buttons and queues the ones that just went down.
    pub fn set_pad_buttons(&self, buttons: Buttons) {
        let previous = self.pad_buttons.swap(buttons, Ordering::AcqRel);
        let pressed = buttons & !previous;
        if pressed != 0 {
            let _ = self.pad_tx.try_send(pressed);
        }
    }

    pub fn quitting(&self) -> bool {
        self.quit.load(Ordering::Acquire)
    }
}

fn timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}
