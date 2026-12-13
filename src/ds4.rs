//! DualShock 4 Bluetooth audio protocol (as used by DS4-Sound-Link).
//!
//! * `0x11` (78 bytes) control report: arms the audio path (`0x85`) and sets the
//!   headphone / speaker volumes. Sent again to switch route or volume, and with audio
//!   disabled to disarm.
//! * `0x17` (462 bytes) audio report: four 109-byte SBC frames (32 kHz joint stereo,
//!   128 frames each) every 16 ms, plus the output target (speaker or jack).
//!
//! Input `0x11` reports carry the controller state from byte 3 on; byte 32 holds the
//! status bits (bit 5: headphones plugged in, per the DS4 report documentation).

use crate::protocol::{fill_output_crc, input_crc_valid, AudioState, PadInput};
use crate::sbc;

pub const PRODUCT_DS4_V1: u16 = 0x05C4;
pub const PRODUCT_DS4_V2: u16 = 0x09CC;

pub const SAMPLE_RATE: usize = 32_000;
pub const FRAMES_PER_REPORT: usize = 4;
/// PCM frames (per channel) carried by one `0x17` report.
pub const PCM_FRAMES_PER_REPORT: usize = FRAMES_PER_REPORT * sbc::FRAME_SAMPLES;
/// 512 frames at 32 kHz.
pub const REPORT_PERIOD_MS: f64 = 16.0;

pub const CONTROL_REPORT_LEN: usize = 78;
pub const AUDIO_REPORT_LEN: usize = 462;
const AUDIO_DATA_OFFSET: usize = 6;

const TARGET_HEADPHONES: u8 = 0x24;
const TARGET_SPEAKER: u8 = 0x02;
const ARM: u8 = 0x85;

/// `0x11` control report. `armed: false` turns the audio path off again.
pub fn control_report(state: &AudioState, armed: bool) -> Vec<u8> {
    let mut r = vec![0u8; CONTROL_REPORT_LEN];
    r[0] = 0x11;
    r[1] = 0xC0;
    if armed {
        r[2] = 0xA0;
        r[3] = 0xF3;
        let (headphones, speaker) = if state.headset { (state.volume, 0) } else { (0, state.volume) };
        r[21] = headphones;
        r[22] = headphones;
        r[23] = 0; // microphone
        r[24] = speaker;
        r[25] = ARM;
    } else {
        r[3] = 0xF0;
    }
    fill_output_crc(&mut r);
    r
}

/// Builds `0x17` audio reports; owns the running SBC frame counter.
pub struct AudioReportBuilder {
    frame_number: u16,
    report: [u8; AUDIO_REPORT_LEN],
}

impl Default for AudioReportBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioReportBuilder {
    pub fn new() -> Self {
        Self {
            frame_number: 0,
            report: [0; AUDIO_REPORT_LEN],
        }
    }

    pub fn reset(&mut self) {
        self.frame_number = 0;
    }

    pub fn audio_report(&mut self, frames: &[[u8; sbc::FRAME_BYTES]; FRAMES_PER_REPORT], headset: bool) -> &[u8] {
        let r = &mut self.report;
        r.fill(0);
        r[0] = 0x17;
        r[1] = 0x40;
        r[2] = 0xA0;
        r[3..5].copy_from_slice(&self.frame_number.to_le_bytes());
        r[5] = if headset { TARGET_HEADPHONES } else { TARGET_SPEAKER };
        for (k, frame) in frames.iter().enumerate() {
            let at = AUDIO_DATA_OFFSET + k * sbc::FRAME_BYTES;
            r[at..at + sbc::FRAME_BYTES].copy_from_slice(frame);
        }
        self.frame_number = self.frame_number.wrapping_add(FRAMES_PER_REPORT as u16);
        fill_output_crc(r);
        &self.report
    }
}

pub fn parse_input(report: &[u8]) -> Option<PadInput> {
    let (state, headphones) = match report.first()? {
        // Full Bluetooth report.
        0x11 if report.len() >= 78 => {
            if !input_crc_valid(report) {
                return None;
            }
            (&report[3..], Some(report[32] & 0x20 != 0))
        }
        // Reduced report sent before the controller is switched to full reports.
        0x01 if report.len() >= 10 => (&report[1..], None),
        _ => return None,
    };
    // DS4: sticks, then D-pad/face, shoulder/menu, PS/touchpad.
    // DualSense: sticks, triggers, counter, then the same three button bytes.
    let pad = [state[0], state[1], state[2], state[3], 0, 0, 0, state[4], state[5], state[6] & 0x03];
    Some(PadInput { headphones, pad })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{crc32_continue, decode_buttons, BTN_CROSS, BTN_PS};

    #[test]
    fn audio_report_layout() {
        let mut builder = AudioReportBuilder::new();
        let frames = [[7u8; sbc::FRAME_BYTES]; FRAMES_PER_REPORT];
        builder.audio_report(&frames, false);
        let r = builder.audio_report(&frames, true).to_vec();
        assert_eq!(r.len(), AUDIO_REPORT_LEN);
        assert_eq!(&r[..6], &[0x17, 0x40, 0xA0, 4, 0, 0x24]);
        assert_eq!(r[6], 7);
        assert_eq!(r[6 + 4 * sbc::FRAME_BYTES - 1], 7);
        assert_eq!(r[6 + 4 * sbc::FRAME_BYTES], 0);
        let crc = crc32_continue(0, &[0xA2]);
        let crc = crc32_continue(crc, &r[..AUDIO_REPORT_LEN - 4]);
        assert_eq!(&r[AUDIO_REPORT_LEN - 4..], &crc.to_le_bytes());
    }

    #[test]
    fn control_report_routes_volume() {
        let r = control_report(&AudioState { headset: false, volume: 90, mute_led: false }, true);
        assert_eq!((r[21], r[22], r[24], r[25]), (0, 0, 90, 0x85));
        let r = control_report(&AudioState { headset: true, volume: 90, mute_led: false }, true);
        assert_eq!((r[21], r[22], r[24]), (90, 90, 0));
        let r = control_report(&AudioState { headset: true, volume: 90, mute_led: false }, false);
        assert_eq!((r[2], r[3], r[21], r[25]), (0, 0xF0, 0, 0));
    }

    #[test]
    fn input_maps_buttons_and_jack() {
        let mut r = [0u8; 78];
        r[0] = 0x11;
        r[3..7].fill(128);
        r[7] = 0x08 | 0x20; // D-pad released, cross
        r[9] = 0x01; // PS
        r[32] = 0x20;
        let crc = crc32_continue(crc32_continue(0, &[0xA1]), &r[..74]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        let input = parse_input(&r).unwrap();
        assert_eq!(input.headphones, Some(true));
        assert_eq!(decode_buttons(&input.pad, 0), BTN_CROSS | BTN_PS);
        r[74] ^= 1;
        assert!(parse_input(&r).is_none());
    }
}
