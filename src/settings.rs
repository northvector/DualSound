//! User settings, persisted as JSON in `%APPDATA%\DualSenseAudio\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const MAX_MIC_BOOST_DB: u8 = 24;

/// Where the controller plays the forwarded audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputRoute {
    /// Follow the headset jack: headset when something is plugged in, speaker otherwise.
    #[default]
    Auto,
    Speaker,
    Headset,
}

impl OutputRoute {
    pub const ALL: [OutputRoute; 3] = [OutputRoute::Auto, OutputRoute::Speaker, OutputRoute::Headset];
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Stream audio whenever a controller is connected.
    pub streaming_enabled: bool,
    /// Windows output whose mix is captured (loopback). `None` = the Windows default output.
    pub source_device_id: Option<String>,
    pub route: OutputRoute,
    /// Controller volume, 0-127.
    pub volume: u8,
    pub mic_boost_db: u8,
    pub echo_cancellation: bool,
    /// Controller-side audio buffer length (16-127).
    pub buffer_length: u8,
    /// Hide to the tray immediately on launch.
    pub start_minimized: bool,
    /// Download and install new releases from GitHub automatically.
    pub auto_update: bool,
    /// Show the log panel.
    pub show_log: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            streaming_enabled: false,
            source_device_id: None,
            route: OutputRoute::Auto,
            volume: 100,
            mic_boost_db: 0,
            echo_cancellation: false,
            buffer_length: 64,
            start_minimized: false,
            auto_update: true,
            show_log: false,
        }
    }
}

impl Settings {
    pub fn sanitized(mut self) -> Self {
        self.volume = self.volume.min(127);
        self.mic_boost_db = self.mic_boost_db.min(MAX_MIC_BOOST_DB);
        self.buffer_length = self.buffer_length.clamp(16, 127);
        self
    }
}

pub fn app_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("DualSenseAudio")
}

pub fn settings_path() -> PathBuf {
    app_dir().join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .unwrap_or_default()
        .sanitized()
}

pub fn save(settings: &Settings) -> anyhow::Result<()> {
    let dir = app_dir();
    std::fs::create_dir_all(&dir)?;
    let path = settings_path();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(settings)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_preserve_unprocessed_audio() {
        let mut settings: Settings = serde_json::from_str(r#"{"volume":73}"#).unwrap();
        assert_eq!(settings.volume, 73);
        assert_eq!(settings.mic_boost_db, 0);
        assert!(!settings.echo_cancellation);
        settings.mic_boost_db = 255;
        settings.echo_cancellation = true;
        let json = serde_json::to_string(&settings).unwrap();
        let loaded = serde_json::from_str::<Settings>(&json).unwrap().sanitized();
        assert_eq!(loaded.mic_boost_db, MAX_MIC_BOOST_DB);
        assert!(loaded.echo_cancellation);
    }
}
