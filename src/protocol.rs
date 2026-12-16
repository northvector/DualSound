//! DualSense Bluetooth audio protocol: report layouts, CRC and input parsing.
//!
//! Output path (from the original C# engine, "Full39 + ClockFix"):
//! * `0x32` (142 bytes) state report: enables audio, sets route and volumes.
//! * `0x39` (547 bytes) audio report: two 200-byte CBR Opus frames (480 frames each,
//!   48 kHz stereo) plus two silent haptics blocks, every 21.333 ms.
//!
//! Headset-jack handling follows DualSenseClient:
//! * input report `0x31` byte 1 bit 0 (`HasHID`) marks a normal state report.
//! * byte 53 of the state payload (report byte 55) carries the jack status: bit 0 headphones.

pub const VENDOR_ID: u16 = 0x054C;
pub const PRODUCT_DUALSENSE: u16 = 0x0CE6;
pub const PRODUCT_DUALSENSE_EDGE: u16 = 0x0DF2;

/// Supported controller families.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    DualSense,
    DualSenseEdge,
    DualShock4,
}

impl Model {
    pub fn from_product(product: u16) -> Option<Self> {
        Some(match product {
            PRODUCT_DUALSENSE => Model::DualSense,
            PRODUCT_DUALSENSE_EDGE => Model::DualSenseEdge,
            crate::ds4::PRODUCT_DS4_V1 | crate::ds4::PRODUCT_DS4_V2 => Model::DualShock4,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Model::DualSense => "DualSense",
            Model::DualSenseEdge => "DualSense Edge",
            Model::DualShock4 => "DualShock 4",
        }
    }

    pub fn is_ds4(self) -> bool {
        self == Model::DualShock4
    }
}

pub const SAMPLE_RATE: usize = 48_000;
pub const CHANNELS: usize = 2;
/// PCM frames consumed per Opus packet (resampled down to 480, see `FRAMES_PER_OPUS`).
pub const INPUT_FRAMES_PER_OPUS: usize = 512;
pub const FRAMES_PER_OPUS: usize = 480;
pub const OPUS_PACKET_BYTES: usize = 200;
/// Interval between two `0x39` reports (two Opus packets each).
pub const REPORT_PERIOD_MS: f64 = 21.333_333;

pub const STATE_REPORT_LEN: usize = 142;
pub const AUDIO_REPORT_LEN: usize = 547;
pub const INPUT_REPORT_LEN: usize = 78;

/// CRC state after the HIDP header byte `0xA2` (output reports).
const SEED_OUTPUT: u32 = 0xEADA_2D49;
/// CRC state after the HIDP header byte `0xA1` (input reports).
const SEED_INPUT: u32 = 0x73D3_7CF3;

const AUDIO_CONTROL_OUTPUT_HEADPHONES: u8 = 0x00;
const AUDIO_CONTROL_OUTPUT_SPEAKER: u8 = 0x30;

const ROUTE_SPEAKER: u8 = 0x13;
const ROUTE_HEADSET: u8 = 0x16;

/// Continues a reflected CRC-32 (poly 0xEDB88320) from a previous CRC value.
pub fn crc32_continue(previous: u32, data: &[u8]) -> u32 {
    let mut crc = !previous;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

pub fn fill_output_crc(report: &mut [u8]) {
    let n = report.len();
    let crc = crc32_continue(SEED_OUTPUT, &report[..n - 4]);
    report[n - 4..].copy_from_slice(&crc.to_le_bytes());
}

pub fn input_crc_valid(report: &[u8]) -> bool {
    if report.len() < INPUT_REPORT_LEN {
        return false;
    }
    let expected = u32::from_le_bytes([report[74], report[75], report[76], report[77]]);
    crc32_continue(SEED_INPUT, &report[..74]) == expected
}

/// Byte 2 is a frame counter. The mono Opus payload ends immediately before the CRC.
pub fn mic_packet(report: &[u8]) -> Option<&[u8]> {
    if report.len() >= INPUT_REPORT_LEN && report[0] == 0x31
        && report[1] & 2 != 0 && input_crc_valid(report)
    {
        Some(&report[3..74])
    } else {
        None
    }
}

/// Audio configuration carried by the state report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioState {
    pub headset: bool,
    pub volume: u8,
    /// DualSense mic mute button light (the DualShock 4 has none).
    pub mute_led: bool,
}

/// Builds output reports. Owns the rolling sequence tag and packet counter, so every
/// report must come from the same builder, in send order.
pub struct ReportBuilder {
    sequence: u8,
    packet_counter: u8,
    pub buffer_length: u8,
    /// None when closed, otherwise whether to use the headset microphone.
    pub mic: Option<bool>,
    audio: [u8; AUDIO_REPORT_LEN],
}

impl ReportBuilder {
    pub fn new(buffer_length: u8) -> Self {
        Self {
            sequence: 0,
            packet_counter: 0,
            buffer_length,
            mic: None,
            audio: [0; AUDIO_REPORT_LEN],
        }
    }

    pub fn reset(&mut self) {
        self.sequence = 0;
        self.packet_counter = 0;
    }

    fn next_sequence(&mut self) -> u8 {
        let tag = self.sequence << 4;
        self.sequence = (self.sequence + 1) & 0x0F;
        tag
    }

    /// `0x32` report with a 63-byte state sub-packet: route and volumes.
    pub fn state_report(&mut self, state: &AudioState) -> Vec<u8> {
        let mut r = vec![0u8; STATE_REPORT_LEN];
        r[0] = 0x32;
        r[1] = self.next_sequence();
        r[2] = 0x90;
        r[3] = 0x3F;
        let s = 4;

        // Valid flag 0: AllowHeadphoneVolume | AllowSpeakerVolume | AllowAudioControl.
        r[s] = 0x10 | 0x20 | 0x80;
        // Valid flag 1: AllowMuteLight | AllowAudioMute | AllowAudioControl2.
        r[s + 1] = 0x01 | 0x02 | 0x80;

        r[s + 4] = if state.headset { state.volume } else { 0x3F };
        r[s + 5] = state.volume;

        r[s + 7] = if state.headset {
            AUDIO_CONTROL_OUTPUT_HEADPHONES
        } else {
            AUDIO_CONTROL_OUTPUT_SPEAKER
        };
        // Mute button light: 0 off, 1 on.
        r[s + 8] = state.mute_led as u8;
        // Mute control: nothing muted.
        r[s + 9] = 0x00;
        if let Some(external) = self.mic {
            r[s] |= 0x40; // AllowMicVolume
            r[s + 6] = 8;
            r[s + 7] |= if external { 0x08 } else { 0x09 };
        }
        // Audio control 2: speaker pre-amp gain.
        r[s + 37] = 0x02;

        fill_output_crc(&mut r);
        r
    }

    /// Open or close capture independently of speaker playback.
    pub fn mic_control(&mut self) -> Vec<u8> {
        let mut r = vec![0; STATE_REPORT_LEN];
        r[0] = 0x32;
        r[1] = self.next_sequence();
        r[2..5].copy_from_slice(&[0x91, 7, 0xFE | self.mic.is_some() as u8]);
        r[5..10].fill(self.buffer_length);
        r[10] = self.packet_counter;
        fill_output_crc(&mut r);
        r
    }

    /// `0x39` report: two Opus frames and two silent haptics blocks.
    pub fn audio_report(&mut self, opus_a: &[u8], opus_b: &[u8], headset: bool) -> &[u8] {
        debug_assert_eq!(opus_a.len(), OPUS_PACKET_BYTES);
        debug_assert_eq!(opus_b.len(), OPUS_PACKET_BYTES);
        let sequence = self.next_sequence();
        self.packet_counter = self.packet_counter.wrapping_add(2);

        let r = &mut self.audio;
        r.fill(0);
        r[0] = 0x39;
        r[1] = sequence;
        r[2] = 0x91;
        r[3] = 0x06;
        r[4] = 0x7E | self.mic.is_some() as u8;
        r[5..9].fill(self.buffer_length);
        r[9] = self.packet_counter;

        // Two silent 64-byte haptics blocks (two-frame flag).
        r[10] = 0xD2;
        r[11] = 64;

        let route = if headset { ROUTE_HEADSET } else { ROUTE_SPEAKER };
        r[140] = route | 0xC0;
        r[141] = OPUS_PACKET_BYTES as u8;
        r[142..342].copy_from_slice(opus_a);
        r[342..542].copy_from_slice(opus_b);

        fill_output_crc(r);
        &self.audio
    }
}

/// Buttons of a state report, as one bit mask (see the `BTN_*` constants).
pub type Buttons = u32;

pub const BTN_UP: Buttons = 1 << 0;
pub const BTN_DOWN: Buttons = 1 << 1;
pub const BTN_LEFT: Buttons = 1 << 2;
pub const BTN_RIGHT: Buttons = 1 << 3;
#[allow(dead_code)]
pub const BTN_SQUARE: Buttons = 1 << 4;
pub const BTN_CROSS: Buttons = 1 << 5;
pub const BTN_CIRCLE: Buttons = 1 << 6;
pub const BTN_TRIANGLE: Buttons = 1 << 7;
#[allow(dead_code)]
pub const BTN_L1: Buttons = 1 << 8;
#[allow(dead_code)]
pub const BTN_R1: Buttons = 1 << 9;
#[allow(dead_code)]
pub const BTN_L2: Buttons = 1 << 10;
#[allow(dead_code)]
pub const BTN_R2: Buttons = 1 << 11;
#[allow(dead_code)]
pub const BTN_CREATE: Buttons = 1 << 12;
#[allow(dead_code)]
pub const BTN_OPTIONS: Buttons = 1 << 13;
#[allow(dead_code)]
pub const BTN_L3: Buttons = 1 << 14;
#[allow(dead_code)]
pub const BTN_R3: Buttons = 1 << 15;
#[allow(dead_code)]
pub const BTN_PS: Buttons = 1 << 16;
#[allow(dead_code)]
pub const BTN_TOUCHPAD: Buttons = 1 << 17;
#[allow(dead_code)]
pub const BTN_MUTE: Buttons = 1 << 18;

/// Left stick deflection (from centre 128) that counts as a direction press, and the
/// smaller one it has to fall back under to be released again.
const STICK_PRESS: i32 = 80;
const STICK_RELEASE: i32 = 50;

/// Decodes the buttons of a state payload (the report from byte 2 on). The left stick
/// counts as the D-pad; `previous` gives it hysteresis so it does not chatter.
pub fn decode_buttons(state: &[u8], previous: Buttons) -> Buttons {
    if state.len() < 10 {
        return 0;
    }
    let mut buttons = match state[7] & 0x0F {
        0 => BTN_UP,
        1 => BTN_UP | BTN_RIGHT,
        2 => BTN_RIGHT,
        3 => BTN_DOWN | BTN_RIGHT,
        4 => BTN_DOWN,
        5 => BTN_DOWN | BTN_LEFT,
        6 => BTN_LEFT,
        7 => BTN_UP | BTN_LEFT,
        _ => 0,
    };
    buttons |= ((state[7] >> 4) as Buttons) << 4; // square, cross, circle, triangle
    buttons |= (state[8] as Buttons) << 8; // L1 R1 L2 R2 create options L3 R3
    buttons |= ((state[9] & 0x07) as Buttons) << 16; // PS, touchpad, mute

    let axis = |value: u8, negative: Buttons, positive: Buttons| {
        let d = value as i32 - 128;
        let held = |bit: Buttons, beyond: bool| {
            let threshold = if previous & bit != 0 { STICK_RELEASE } else { STICK_PRESS };
            beyond && d.abs() >= threshold
        };
        (if held(negative, d < 0) { negative } else { 0 }) | (if held(positive, d > 0) { positive } else { 0 })
    };
    buttons | axis(state[0], BTN_LEFT, BTN_RIGHT) | axis(state[1], BTN_UP, BTN_DOWN)
}

/// What an input report carried, in a model-independent form.
pub struct PadInput {
    /// Headset jack status, when the report carries it.
    pub headphones: Option<bool>,
    /// Controller state in the DualSense layout read by [`decode_buttons`].
    pub pad: [u8; 10],
}

pub fn parse_input(model: Model, report: &[u8]) -> Option<PadInput> {
    if model.is_ds4() {
        return crate::ds4::parse_input(report);
    }
    if report.len() < 2 + 63 || report[0] != 0x31 {
        return None;
    }
    // Audio replaces the pad state, even when both tag bits are set.
    if report[1] & 0x02 != 0 || report[1] & 0x01 == 0 {
        return None;
    }
    if report.len() >= INPUT_REPORT_LEN && !input_crc_valid(report) {
        return None;
    }
    let mut pad = [0u8; 10];
    pad.copy_from_slice(&report[2..12]);
    Some(PadInput {
        headphones: Some(jack_headphones(report[2 + 53])),
        pad,
    })
}

fn jack_headphones(jack: u8) -> bool {
    jack & 0x01 != 0
}

/// Linear resampler used by the "ClockFix": 512 captured frames become 480 Opus frames.
pub fn resample_stereo_linear(input: &[f32], output: &mut [f32]) {
    let in_frames = input.len() / CHANNELS;
    let out_frames = output.len() / CHANNELS;
    let step = in_frames as f64 / out_frames as f64;
    for frame in 0..out_frames {
        let position = frame as f64 * step;
        let source = position as usize;
        let fraction = (position - source as f64) as f32;
        let next = (source + 1).min(in_frames - 1);
        for channel in 0..CHANNELS {
            let a = input[source * CHANNELS + channel];
            let b = input[next * CHANNELS + channel];
            output[frame * CHANNELS + channel] = a + (b - a) * fraction;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_is_separate_from_pad_input() {
        let mut r = [0; INPUT_REPORT_LEN];
        r[..4].copy_from_slice(&[0x31, 3, 42, 0xd4]);
        let crc = crc32_continue(SEED_INPUT, &r[..74]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(mic_packet(&r), Some(&r[3..74]));
        assert!(parse_input(Model::DualSense, &r).is_none());
        assert!(mic_packet(&r[..77]).is_none());
        r[10] ^= 1;
        assert!(mic_packet(&r).is_none());
    }

    #[test]
    fn mic_control_and_playback_agree() {
        let mut b = ReportBuilder::new(64);
        let opus = [0; OPUS_PACKET_BYTES];
        for mic in [None, Some(false), Some(true), None] {
            b.mic = mic;
            let control = b.mic_control();
            assert_eq!(control[4] & 1, mic.is_some() as u8);
            assert_eq!(b.audio_report(&opus, &opus, false)[4] & 1, control[4] & 1);
        }
    }

    #[test]
    fn state_report_sets_mute_light() {
        let mut builder = ReportBuilder::new(0);
        let on = builder.state_report(&AudioState { headset: false, volume: 90, mute_led: true });
        assert_eq!((on[5] & 0x01, on[12]), (0x01, 1));
        let off = builder.state_report(&AudioState { headset: false, volume: 90, mute_led: false });
        assert_eq!((off[5] & 0x01, off[12]), (0x01, 0));
    }

    #[test]
    fn seeds_are_crc_of_hidp_headers() {
        assert_eq!(crc32_continue(0, &[0xA2]), SEED_OUTPUT);
        assert_eq!(crc32_continue(0, &[0xA1]), SEED_INPUT);
    }

    #[test]
    fn audio_report_layout() {
        let mut builder = ReportBuilder::new(64);
        let a = [1u8; OPUS_PACKET_BYTES];
        let b = [2u8; OPUS_PACKET_BYTES];
        let r = builder.audio_report(&a, &b, true).to_vec();
        assert_eq!(r.len(), AUDIO_REPORT_LEN);
        assert_eq!(r[0], 0x39);
        assert_eq!(r[140], 0xD6);
        assert_eq!(r[142], 1);
        assert_eq!(r[342], 2);
        let crc = crc32_continue(SEED_OUTPUT, &r[..AUDIO_REPORT_LEN - 4]);
        assert_eq!(&r[AUDIO_REPORT_LEN - 4..], &crc.to_le_bytes());
    }

    #[test]
    fn opus_cbr_packets_are_200_bytes() {
        let mut encoder = opus1::OpusEncoder::new(
            opus1::SampleRate::Hz48000,
            opus1::Channels::Stereo,
            opus1::Application::Audio,
        )
        .unwrap();
        encoder.set_expert_frame_duration(opus1::FrameDuration::Ms10);
        encoder.set_bitrate(opus1::Bitrate::BitsPerSecond(
            std::num::NonZeroU32::new((OPUS_PACKET_BYTES * 8 * 100) as u32).unwrap(),
        ));
        encoder.set_vbr(false);
        let mut out = [0u8; OPUS_PACKET_BYTES];
        for i in 0..20 {
            let pcm: Vec<f32> = (0..FRAMES_PER_OPUS * CHANNELS)
                .map(|n| if i % 2 == 0 { 0.0 } else { (n as f32 * 0.05).sin() * 0.3 })
                .collect();
            let n = encoder.encode(&pcm, FRAMES_PER_OPUS, &mut out).unwrap();
            assert_eq!(n, OPUS_PACKET_BYTES, "packet {i}");
        }
    }

    #[test]
    fn button_decoding() {
        let mut s = [0u8; 63];
        s[0] = 128;
        s[1] = 128;
        s[7] = 0x08 | 0x20; // D-pad released, cross
        s[9] = 0x04; // mute
        assert_eq!(decode_buttons(&s, 0), BTN_CROSS | BTN_MUTE);
        s[7] = 0x03; // D-pad down-right
        s[8] = 0x01; // L1
        s[9] = 0;
        assert_eq!(decode_buttons(&s, 0), BTN_DOWN | BTN_RIGHT | BTN_L1);
        s[7] = 0x08;
        s[8] = 0;
        s[9] = 0;
        s[1] = 128 - 60; // stick a bit up: not enough to press, enough to stay held
        assert_eq!(decode_buttons(&s, 0), 0);
        assert_eq!(decode_buttons(&s, BTN_UP), BTN_UP);
        s[1] = 0;
        assert_eq!(decode_buttons(&s, 0), BTN_UP);
    }
}
