//! State shared between the engine, the GUI and the tray icon.

use crate::protocol::Buttons;
use crate::settings::{self, Settings};
use crate::update::UpdateState;
use crossbeam_channel::{Receiver, Sender};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const LOG_LINES: usize = 300;

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub mic_owner: Option<u64>,
    pub mic_enabled: bool,
    pub mic_message: String,
    pub controllers: std::collections::BTreeMap<u64, ControllerInfo>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ControllerInfo {
    pub model: crate::protocol::Model,
    pub bluetooth: bool,
    pub headphones_plugged: bool,
    pub active_headset: bool,
    pub source: Option<String>,
}

impl Status {
    pub fn connect(&mut self, id: u64, model: crate::protocol::Model, bluetooth: bool) {
        self.controllers.insert(
            id,
            ControllerInfo {
                model,
                bluetooth,
                headphones_plugged: false,
                active_headset: false,
                source: None,
            },
        );
        if bluetooth {
            self.mic_owner.get_or_insert(id);
        }
    }

    pub fn disconnect(&mut self, id: u64) {
        self.controllers.remove(&id);
        if self.mic_owner == Some(id) {
            self.mic_enabled = false;
            self.mic_message.clear();
            self.mic_owner = self
                .controllers
                .iter()
                .find(|(_, c)| c.bluetooth)
                .map(|(&id, _)| id);
        }
    }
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
    pub fn max(counter: &AtomicU64, value: u64) {
        counter.fetch_max(value, Ordering::Relaxed);
    }
}

pub struct Shared {
    settings: Mutex<Settings>,
    settings_generation: AtomicU64,
    pub status: Mutex<Status>,
    pub routing: Mutex<crate::engine::Routing>,
    log: Mutex<VecDeque<String>>,
    log_file: Mutex<Option<std::fs::File>>,
    pub quit: AtomicBool,
    /// Set by the engine once it has released the controller and restored Windows defaults.
    pub engine_stopped: AtomicBool,
    pub overlay_requested: AtomicBool,
    pub pad_tx: Sender<Buttons>,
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
            routing: Mutex::default(),
            log: Mutex::new(VecDeque::with_capacity(LOG_LINES)),
            log_file: Mutex::new(log_file),
            quit: AtomicBool::new(false),
            engine_stopped: AtomicBool::new(false),
            overlay_requested: AtomicBool::new(false),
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
        let mut guard = self.settings.lock();

        change(&mut guard);
        *guard = guard.clone().sanitized();

        self.settings_generation.fetch_add(1, Ordering::AcqRel);
        if let Err(err) = settings::save(&guard) {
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

    pub fn quitting(&self) -> bool {
        self.quit.load(Ordering::Acquire)
    }
}

fn timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Model::*;

    #[test]
    fn mixed_controllers_keep_independent_routes_and_one_mic() {
        let mut status = Status::default();
        status.connect(1, DualSense, false);
        status.connect(2, DualShock4, true);
        status.connect(3, DualSense, true);
        status.connect(4, DualSense, true);
        assert_eq!(status.mic_owner, Some(2));
        status.mic_enabled = true;
        status.controllers.get_mut(&4).unwrap().active_headset = true;
        status.controllers.get_mut(&4).unwrap().source = Some("Speakers".into());
        assert!(!status.controllers[&3].active_headset);
        status.disconnect(2);
        assert!(!status.mic_enabled);
        assert_eq!(status.mic_owner, Some(3));
        status.mic_enabled = true;
        status.disconnect(3);
        assert!(!status.mic_enabled);
        assert_eq!(status.mic_owner, Some(4));
        assert_eq!(status.controllers[&4].source.as_deref(), Some("Speakers"));
        status.disconnect(4);
        assert_eq!(status.mic_owner, None);
    }
}
