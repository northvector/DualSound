//! Session-scoped microphone. No audio is written to disk or sent off this PC.
use crate::{audio::Worker, shared::Shared, usb_mic};
use anyhow::{anyhow, bail, Context, Result};
use nanoaudio_core::codec::Decoder as SbcDecode;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

pub fn install() -> Result<()> {
    #[cfg(not(mic_bundled))]
    bail!("USBip setup not bundled. Build with mic/bundle.ps1 first.");
    #[cfg(mic_bundled)]
    {
        let dir = std::env::temp_dir().join(format!("DualSound-{:?}", windows_core::GUID::new()?));
        std::fs::create_dir(&dir)?;
        let setup = dir.join("USBip-0.9.8.1-x64.exe");
        std::fs::write(&setup, include_bytes!("../mic/usbip-setup.exe"))?;
        std::fs::write(
            dir.join("LICENSE.txt"),
            include_bytes!("../mic/LICENSE-usbip.txt"),
        )?;
        // Let the signed installer display its own UAC and installation UI.
        let script = r#"
            $ErrorActionPreference = 'Stop'
            $hash = (Get-FileHash -LiteralPath $env:DUALSOUND_SETUP).Hash
            if ($hash -ne '38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a') { exit 1 }
            $p = Start-Process -FilePath $env:DUALSOUND_SETUP -ArgumentList '/TYPE=compact','/NORESTART' -Verb RunAs -Wait -PassThru
            exit $p.ExitCode
        "#;
        let result = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("DUALSOUND_SETUP", &setup)
            .creation_flags(0x08000000)
            .status();
        let _ = std::fs::remove_file(setup);
        let _ = std::fs::remove_file(dir.join("LICENSE.txt"));
        let _ = std::fs::remove_dir(dir);
        if !result?.success() {
            bail!("USBip setup cancelled or failed");
        }
        Ok(())
    }
}

pub fn toggle(shared: &Shared) {
    let mut status = shared.status.lock();
    if status.mic_owner.is_some() {
        status.mic_enabled = !status.mic_enabled;
        status.mic_message = if status.mic_enabled {
            "Starting microphone".into()
        } else {
            String::new()
        };
    }
}

#[derive(Default)]
pub struct Frames {
    pub processing: crate::mic_dsp::Controls,
    queue: Mutex<VecDeque<[u8; 71]>>,
    ds4_pcm: Mutex<VecDeque<i16>>,
    last_input: Mutex<Option<Instant>>,
    last_output: Mutex<Option<(Instant, u16)>>,
    pub ready: AtomicBool,
}
impl Frames {
    pub fn push_ds4(&self, samples: &[i16]) {
        *self.last_input.lock() = Some(Instant::now());
        let mut queue = self.ds4_pcm.lock();
        if queue.len() > 4800 {
            queue.clear();
        }
        // The virtual microphone consumes 48 kHz mono; the DS4 supplies 16 kHz.
        for &sample in samples {
            queue.extend([sample; 3]);
        }
    }
    pub fn push(&self, packet: &[u8]) {
        *self.last_input.lock() = Some(Instant::now());
        let mut frames = self.queue.lock();
        if frames.len() >= 6 {
            frames.pop_front();
        }
        frames.push_back(packet.try_into().unwrap());
    }

    pub fn status(&self) -> String {
        if self.processing.failed() {
            return "echo cancellation unavailable · toggle Echo cancel to retry".into();
        }
        if !self
            .last_input
            .lock()
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return "waiting for controller audio".into();
        }
        match *self.last_output.lock() {
            Some((time, peak)) if time.elapsed() < Duration::from_millis(500) => {
                format!("live · peak {}%", (peak as u32 * 100 + 16384) / 32768)
            }
            _ => "receiving · select DualSound Microphone".into(),
        }
    }
}

pub struct Ds4Decoder(nanoaudio_sbc::SbcDecoder);
impl Ds4Decoder {
    pub fn new() -> Self {
        Self(nanoaudio_sbc::SbcDecoder::new())
    }
    pub fn push_report(&mut self, frames: &Frames, report: &[u8]) {
        crate::ds4::microphone_frames(report, |encoded| {
            let mut pcm = [0i16; 256];
            if let Ok(progress) = self.0.decode(encoded, &mut pcm) {
                if progress.consumed == encoded.len() && progress.produced > 0 {
                    frames.push_ds4(&pcm[..progress.produced]);
                }
            } else {
                self.0.reset();
            }
        });
    }
}

struct Decoder {
    processor: crate::mic_dsp::Processor,
    opus: opus1::OpusDecoder,
    frame: [i16; 480],
    position: usize,
    last_request: Option<Instant>,
    ds4: bool,
}
impl Decoder {
    fn new(ds4: bool) -> Result<Self> {
        Ok(Self {
            processor: Default::default(),
            opus: opus1::OpusDecoder::new(opus1::SampleRate::Hz48000, opus1::Channels::Mono)
                .map_err(|e| anyhow!("Opus decoder: {e:?}"))?,
            frame: [0; 480],
            position: 480,
            last_request: None,
            ds4,
        })
    }
    fn packet(&mut self, frames: &Frames) -> [i16; 48] {
        if self.ds4 {
            let mut output = [0; 48];
            let mut queue = frames.ds4_pcm.lock();
            let excess = queue.len().saturating_sub(4800);
            queue.drain(..excess);
            for sample in &mut output {
                *sample = queue.pop_front().unwrap_or(0);
            }
            *frames.last_output.lock() = Some((
                Instant::now(),
                output.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0),
            ));
            return output;
        }
        // A game can close and reopen the endpoint without detaching it.
        // Discard old speech before serving a new capture stream.
        if self
            .last_request
            .replace(Instant::now())
            .is_none_or(|t| t.elapsed() > Duration::from_millis(100))
        {
            self.position = 480;
            self.processor = Default::default();
            let stale = frames
                .last_input
                .lock()
                .is_none_or(|t| t.elapsed() > Duration::from_millis(100));
            let mut queue = frames.queue.lock();
            if stale {
                queue.clear();
            } else if queue.len() > 2 {
                let discard = queue.len() - 2;
                queue.drain(..discard);
            }
        }
        if self.position == 480 {
            let Some(frame) = frames.queue.lock().pop_front() else {
                return [0; 48];
            };
            if !matches!(self.opus.decode_i16(&frame, 480, &mut self.frame), Ok(480)) {
                return [0; 48];
            }
            self.processor.process(&frames.processing, &mut self.frame);
            let peak = self
                .frame
                .iter()
                .map(|s| s.unsigned_abs())
                .max()
                .unwrap_or(0);
            *frames.last_output.lock() = Some((Instant::now(), peak));
            self.position = 0;
        }
        let start = self.position;
        self.position += 48;
        self.frame[start..self.position].try_into().unwrap()
    }
}

pub fn start(shared: Arc<Shared>, frames: Arc<Frames>, ds4: bool) -> Worker {
    frames.queue.lock().clear();
    frames.ds4_pcm.lock().clear();
    *frames.last_input.lock() = None;
    *frames.last_output.lock() = None;
    Worker::spawn("microphone", move |stop| {
        let result = run(&shared, &frames, &stop, ds4);
        frames.ready.store(false, Ordering::Release);
        if !stop.load(Ordering::Acquire) {
            let message = match result {
                Err(e) => format!("{e:#}"),
                Ok(()) => "Microphone disconnected".into(),
            };
            shared.log(format!("Mic: {message}"));
            let mut status = shared.status.lock();
            status.mic_enabled = false;
            status.mic_message = message;
        }
    })
}

fn run(shared: &Shared, frames: &Frames, stop: &AtomicBool, ds4: bool) -> Result<()> {
    let exe = std::path::PathBuf::from(
        std::env::var_os("ProgramFiles").context("Program Files unavailable")?,
    )
    .join("USBip/usbip.exe");
    if !exe.is_file() {
        bail!("Run dualsound --install-mic first");
    }
    let mut decoder = Decoder::new(ds4)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port().to_string();
    let guid = windows_core::GUID::new()?;
    let id = format!("1-{:024x}", guid.to_u128() >> 32);
    let mut attach = Command::new(exe)
        .args([
            "--tcp-port",
            &port,
            "attach",
            "--once",
            "-r",
            "127.0.0.1",
            "-b",
            &id,
        ])
        .creation_flags(0x08000000)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let socket = loop {
        if stop.load(Ordering::Acquire) || Instant::now() > deadline {
            let _ = attach.kill();
            let _ = attach.wait();
            bail!("USBip attach timed out");
        }
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(code) = attach.try_wait()? {
            bail!("USBip attach failed ({code}). Check the driver installation.");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(listener);
    usb_mic::serve(
        socket,
        &id,
        stop,
        || {
            let mut status = shared.status.lock();
            if status.mic_enabled {
                frames.ready.store(true, Ordering::Release);
                status.mic_message = "waiting for controller audio".into();
            }
        },
        || decoder.packet(frames),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn ds4_headset_report_reaches_virtual_microphone_as_mono_pcm() {
        use nanoaudio_core::codec::Encoder;
        use nanoaudio_sbc::{SbcEncoder, SbcParameters};

        let mut report = [0; 547];
        report[..3].copy_from_slice(&[0x13, 0x80, 0x80]);
        report[32] = 0x60; // Headphones and microphone connected.
        report[80] = 0x01;
        let mut encoder = SbcEncoder::new(SbcParameters::MSBC).unwrap();
        let mono: [i16; 120] = std::array::from_fn(|i| ((i as f32 * 0.3).sin() * 8000.0) as i16);
        let encoded = encoder.encode(&mono, &mut report[81..138]).unwrap();
        assert_eq!(encoded.produced, 57);
        let crc = crate::protocol::crc32_continue(0, &[0xA1]);
        let crc = crate::protocol::crc32_continue(crc, &report[..202]);
        report[202..206].copy_from_slice(&crc.to_le_bytes());

        let frames = Frames::default();
        Ds4Decoder::new().push_report(&frames, &report);
        let sample_count = mono.len() * 3;
        assert_eq!(frames.ds4_pcm.lock().len(), sample_count);
        let mut decoder = Decoder::new(true).unwrap();
        let pcm: Vec<_> = (0..8).flat_map(|_| decoder.packet(&frames)).collect();
        let (audio, silence) = pcm.split_at(sample_count);
        assert!(audio.chunks_exact(3).all(|s| s[0] == s[1] && s[1] == s[2]));
        assert!(audio.iter().any(|&sample| sample.unsigned_abs() > 1000));
        assert!(silence.iter().all(|&sample| sample == 0));
    }

    #[test]
    fn microphone_status_distinguishes_input_and_delivery() {
        let frames = Frames::default();
        assert!(frames.status().contains("waiting"));
        for _ in 0..10 {
            frames.push(&[0; 71]);
        }
        assert_eq!(frames.queue.lock().len(), 6);
        assert!(frames.status().contains("receiving"));
        *frames.last_output.lock() = Some((Instant::now(), 16384));
        assert!(frames.status().contains("50%"));
        *frames.last_input.lock() = Some(Instant::now() - Duration::from_secs(2));
        assert!(frames.status().contains("waiting"));
        assert_eq!(Decoder::new(false).unwrap().packet(&frames), [0; 48]);
        assert!(frames.queue.lock().is_empty());
    }

    #[test]
    fn usb_host_receives_decoded_opus_then_silence() -> Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let mut host = TcpStream::connect(listener.local_addr()?)?;
        host.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut encoder = opus1::OpusEncoder::new(
            opus1::SampleRate::Hz48000,
            opus1::Channels::Mono,
            opus1::Application::Audio,
        )
        .unwrap();
        encoder.set_vbr(false);
        encoder.set_bitrate(opus1::Bitrate::BitsPerSecond(
            std::num::NonZeroU32::new(56800).unwrap(),
        ));
        let tone: Vec<f32> = (0..480).map(|i| (i as f32 * 0.1).sin() * 0.5).collect();
        let mut opus = [0; 71];
        assert_eq!(encoder.encode(&tone, 480, &mut opus).unwrap(), 71);
        let socket = listener.accept()?.0;
        // Force the mode that Winsock inherits from the listener.
        socket.set_nonblocking(true)?;
        let (serve_started, start) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || -> Result<()> {
            let frames = Frames::default();
            frames.push(&opus);
            let mut decoder = Decoder::new(false)?;
            serve_started.send(())?;
            usb_mic::serve(
                socket,
                "1-1",
                &AtomicBool::new(false),
                || {},
                || decoder.packet(&frames),
            )
        });
        let mut import = [0; 40];
        import[..4].copy_from_slice(&[1, 17, 128, 3]);
        import[8..11].copy_from_slice(b"1-1");
        start.recv_timeout(Duration::from_secs(2))?;
        host.write_all(&import[..8])?;
        std::thread::sleep(Duration::from_millis(50));
        host.write_all(&import[8..])?;
        let mut device = [0; 320];
        host.read_exact(&mut device)?;
        assert_eq!(&device[..4], &[1, 17, 0, 3]);
        let mut h = [0; 48];
        h[3] = 1;
        h[7] = 1;
        h[15] = 1;
        h[27] = 255;
        h[40..].copy_from_slice(&[128, 6, 0, 2, 0, 0, 255, 0]);
        host.write_all(&h)?;
        let mut config = [0; 148];
        host.read_exact(&mut config)?;
        assert_eq!(config[27], 100);
        assert_eq!(config[50], 100);
        h[40..].fill(0);
        h[7] = 2;
        h[19] = 1;
        h[24..28].copy_from_slice(&1056u32.to_be_bytes());
        h[35] = 11;
        let mut submit = h.to_vec();
        for n in 0..11u32 {
            submit.extend((96 * n).to_be_bytes());
            submit.extend(96u32.to_be_bytes());
            submit.extend([0; 8]);
        }
        host.write_all(&submit)?;
        let mut response = [0; 48 + 1056 + 176];
        host.read_exact(&mut response)?;
        assert_eq!(&response[..8], &[0, 0, 0, 3, 0, 0, 0, 2]);
        assert!(response[48..1008].iter().any(|&v| v != 0));
        assert_eq!(response[1008..1104], [0; 96]);
        assert_eq!(response[1115], 96);
        drop(host);
        worker.join().unwrap()
    }
}
