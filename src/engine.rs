//! Controller connection and audio routing engine.
//!
//! One supervisor thread finds the controller, then runs a session until it disconnects:
//! * reader thread: input reports -> headset-jack status + controller buttons;
//! * writer thread: queued output reports -> HID;
//! * loopback thread (while streaming): Windows mix -> PCM ring;
//! * the supervisor itself paces the audio reports: DualSense `0x39` (Opus) every
//!   21.333 ms, DualShock 4 `0x17` (SBC) every 16 ms.

use crate::audio::{self, SampleRing, Worker};
use crate::ds4;
use crate::protocol::{self, AudioState, Model, ReportBuilder};
use crate::sbc;
use crate::settings::{OutputRoute, Settings};
use crate::shared::{ControllerInfo, Shared, Stats};
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender};
use hidapi::{BusType, HidApi, HidDevice};
use std::ffi::CString;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WRITE_QUEUE: usize = 10;
const PCM_TARGET_MS: usize = 170;
const PCM_MAX_MS: usize = 380;

fn samples_for_ms(rate: usize, ms: usize) -> usize {
    rate * protocol::CHANNELS * ms / 1000
}

pub fn spawn(shared: Arc<Shared>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("engine".into())
        .spawn(move || {
            audio::com_init();
            raise_thread_priority();
            let _timer = TimerResolution::new();
            supervise(&shared);
            shared.status.lock().controller = None;
            shared.engine_stopped.store(true, Ordering::Release);
        })
        .expect("failed to spawn engine thread")
}

struct FoundController {
    path: CString,
    bluetooth: bool,
    model: Model,
    name: String,
}

fn supervise(shared: &Arc<Shared>) {
    let mut api: Option<HidApi> = None;
    let mut announced_usb = false;
    let mut announced_waiting = false;
    while !shared.quitting() {
        if api.is_none() {
            HidApi::disable_device_discovery();
            match HidApi::new() {
                Ok(a) => api = Some(a),
                Err(err) => {
                    shared.log(format!("HID unavailable: {err}"));
                    sleep_unless_quit(shared, Duration::from_secs(3));
                    continue;
                }
            }
        }
        let hid = api.as_mut().unwrap();
        match find_controller(hid) {
            Some(found) if found.bluetooth => {
                announced_usb = false;
                announced_waiting = false;
                shared.log(format!("Controller found: {} (Bluetooth)", found.name));
                if let Err(err) = run_session(shared, hid, &found) {
                    shared.log(format!("Session ended: {err:#}"));
                    shared.status.lock().last_error = Some(err.to_string());
                } else {
                    shared.log("Controller disconnected");
                }
                shared.status.lock().controller = None;
                sleep_unless_quit(shared, Duration::from_secs(1));
            }
            Some(found) => {
                if !announced_usb {
                    shared.log(
                        "Controller is connected over USB: Windows already exposes its speaker, \
                         and headset jack as a native audio device. Connect over \
                         Bluetooth to use this app.",
                    );
                    announced_usb = true;
                }
                shared.status.lock().controller = Some(ControllerInfo {
                    name: found.name,
                    bluetooth: false,
                    headphones_plugged: false,
                });
                sleep_unless_quit(shared, Duration::from_secs(2));
            }
            None => {
                if !announced_waiting {
                    shared.log("Waiting for a DualSense or DualShock 4 connected over Bluetooth...");
                    announced_waiting = true;
                }
                shared.status.lock().controller = None;
                sleep_unless_quit(shared, Duration::from_secs(2));
            }
        }
    }
}

fn sleep_unless_quit(shared: &Shared, duration: Duration) {
    let end = Instant::now() + duration;
    while !shared.quitting() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn find_controller(api: &mut HidApi) -> Option<FoundController> {
    api.reset_devices().ok()?;
    api.add_devices(protocol::VENDOR_ID, 0).ok()?;
    let mut best: Option<FoundController> = None;
    for info in api.device_list() {
        if info.vendor_id() != protocol::VENDOR_ID {
            continue;
        }
        let Some(model) = Model::from_product(info.product_id()) else {
            continue;
        };
        let bluetooth = matches!(info.bus_type(), BusType::Bluetooth);
        let candidate = FoundController {
            path: info.path().to_owned(),
            bluetooth,
            model,
            // Over Bluetooth both families report the generic "Wireless Controller".
            name: model.name().to_string(),
        };
        if bluetooth {
            return Some(candidate);
        }
        best.get_or_insert(candidate);
    }
    best
}

/// Connection-wide shared flags between the session and its I/O threads.
struct Link {
    alive: AtomicBool,
    headphones: AtomicBool,
    external_mic: AtomicBool,
    frames: Arc<crate::mic::Frames>,
}

/// Per-model encoder state of a running stream.
enum Codec {
    /// DualSense: two 480-frame Opus packets per `0x39` report.
    Opus {
        encoder: Box<opus1::OpusEncoder>,
        output: Vec<f32>,
        opus_a: [u8; protocol::OPUS_PACKET_BYTES],
        opus_b: [u8; protocol::OPUS_PACKET_BYTES],
    },
    /// DualShock 4: four SBC frames per `0x17` report.
    Sbc {
        encoder: Box<sbc::Encoder>,
        frames: [[u8; sbc::FRAME_BYTES]; ds4::FRAMES_PER_REPORT],
    },
}

struct Stream {
    capture: Worker,
    ring: Arc<SampleRing>,
    /// Capture sample rate.
    rate: usize,
    source_id: Option<String>,
    restore_default: Option<String>,
    clock: PacketClock,
    codec: Codec,
    input: Vec<f32>,
    primed: bool,
}

struct Session<'a> {
    shared: &'a Arc<Shared>,
    model: Model,
    link: Arc<Link>,
    tx: Sender<Vec<u8>>,
    builder: ReportBuilder,
    ds4_builder: ds4::AudioReportBuilder,
    applied: Option<AudioState>,
    stream: Option<Stream>,
    mic: Option<Worker>,
    stream_retry_at: Option<Instant>,
}

fn run_session(shared: &Arc<Shared>, api: &HidApi, found: &FoundController) -> Result<()> {
    let reader = api.open_path(&found.path).context("open controller (read)")?;
    let writer = api.open_path(&found.path).context("open controller (write)")?;

    // Reading the Bluetooth calibration feature report (0x05 on both families) switches
    // input to full reports (DualSense 0x31, DualShock 4 0x11).
    let mut feature = [0u8; 41];
    feature[0] = 0x05;
    let _ = reader.get_feature_report(&mut feature);

    shared.stats.reset();
    let link = Arc::new(Link {
        alive: AtomicBool::new(true),
        headphones: AtomicBool::new(false),
        external_mic: AtomicBool::new(false),
        frames: Arc::default(),
    });
    let (tx, rx) = bounded::<Vec<u8>>(WRITE_QUEUE);

    let reader_thread = spawn_reader(reader, found.model, link.clone(), shared.clone());
    let writer_thread = spawn_writer(writer, rx, link.clone(), shared.clone());

    {
        let mut status = shared.status.lock();
        status.mic_available = !found.model.is_ds4();
        status.controller = Some(ControllerInfo {
            name: found.name.clone(),
            bluetooth: true,
            headphones_plugged: false,
        });
        status.last_error = None;
    }

    let mut session = Session {
        shared,
        model: found.model,
        link: link.clone(),
        tx,
        builder: ReportBuilder::new(64),
        ds4_builder: ds4::AudioReportBuilder::new(),
        applied: None,
        stream: None,
        mic: None,
        stream_retry_at: None,
    };
    let result = session.run();
    session.shutdown();

    link.alive.store(false, Ordering::Release);
    drop(session);
    let _ = reader_thread.join();
    let _ = writer_thread.join();
    {
        let mut status = shared.status.lock();
        status.streaming = false;
        status.mic_available = false;
        status.mic_enabled = false;
        status.mic_message.clear();
        status.source_name = None;
    }
    result
}

fn spawn_reader(
    device: HidDevice,
    model: Model,
    link: Arc<Link>,
    shared: Arc<Shared>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("hid-reader".into())
        .spawn(move || {
            let mut buf = [0u8; 256];
            let mut buttons = 0;
            while link.alive.load(Ordering::Acquire) {
                match device.read_timeout(&mut buf, 100) {
                    Ok(0) => {}
                    Ok(n) => {
                        if !model.is_ds4() {
                            if let Some(packet) = protocol::mic_packet(&buf[..n]) {
                                if link.frames.ready.load(Ordering::Acquire) {
                                    link.frames.push(packet);
                                }
                                continue;
                            }
                        }
                        if let Some(input) = protocol::parse_input(model, &buf[..n]) {
                            if !model.is_ds4() {
                                link.external_mic.store(buf[55] & 2 != 0, Ordering::Relaxed);
                            }
                            if let Some(headphones) = input.headphones {
                                link.headphones.store(headphones, Ordering::Relaxed);
                            }
                            let previous = buttons;
                            buttons = protocol::decode_buttons(&input.pad, buttons);
                            shared.set_pad_buttons(buttons);
                            if buttons & !previous & protocol::BTN_MUTE != 0 {
                                let mut status = shared.status.lock();
                                if status.mic_enabled {
                                    status.mic_enabled = false;
                                    status.mic_message.clear();
                                } else {
                                    drop(status);
                                    toggle_streaming(&shared);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if link.alive.swap(false, Ordering::AcqRel) {
                            shared.log(format!("HID read failed: {err}"));
                        }
                        break;
                    }
                }
            }
            shared.set_pad_buttons(0);
        })
        .expect("failed to spawn HID reader")
}

fn toggle_streaming(shared: &Shared) {
    let mut enabled = false;
    shared.update_settings(|s| {
        s.streaming_enabled = !s.streaming_enabled;
        enabled = s.streaming_enabled;
    });
    shared.log(format!(
        "Mute button: streaming {}",
        if enabled { "on" } else { "off" }
    ));
}

fn spawn_writer(
    device: HidDevice,
    rx: Receiver<Vec<u8>>,
    link: Arc<Link>,
    shared: Arc<Shared>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("hid-writer".into())
        .spawn(move || {
            raise_thread_priority();
            let stats = &shared.stats;
            while link.alive.load(Ordering::Acquire) {
                let report = match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(r) => r,
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                    Err(_) => break,
                };
                let started = Instant::now();
                if let Err(err) = device.write(&report) {
                    if link.alive.swap(false, Ordering::AcqRel) {
                        shared.log(format!("HID write failed: {err}"));
                    }
                    break;
                }
                let us = started.elapsed().as_micros() as u64;
                stats.reports_written.fetch_add(1, Ordering::Relaxed);
                stats.hid_write_total_us.fetch_add(us, Ordering::Relaxed);
                Stats::max(&stats.hid_write_max_us, us);
                stats.queue_depth.store(rx.len() as u64, Ordering::Relaxed);
            }
        })
        .expect("failed to spawn HID writer")
}

impl Session<'_> {
    fn alive(&self) -> bool {
        self.link.alive.load(Ordering::Acquire) && !self.shared.quitting()
    }

    fn send(&self, report: Vec<u8>) -> Result<()> {
        self.tx
            .send_timeout(report, Duration::from_secs(1))
            .map_err(|_| anyhow!("controller stopped accepting reports"))?;
        let depth = self.tx.len() as u64;
        self.shared.stats.queue_depth.store(depth, Ordering::Relaxed);
        Stats::max(&self.shared.stats.queue_max, depth);
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        let mut generation = 0;
        let mut settings = Settings::default();
        let mut last_jack: Option<bool> = None;
        let mut next_mic_status = Instant::now();

        while self.alive() {
            if self.shared.settings_generation() != generation {
                generation = self.shared.settings_generation();
                settings = self.shared.settings();
                self.builder.buffer_length = settings.buffer_length;
                // A changed choice deserves an immediate retry.
                self.stream_retry_at = None;
            }

            let jack = self.link.headphones.load(Ordering::Relaxed);
            if last_jack != Some(jack) {
                if last_jack.is_some() {
                    self.shared.log(if jack {
                        "Headset plugged into the controller"
                    } else {
                        "Headset unplugged from the controller"
                    });
                }
                last_jack = Some(jack);
                if let Some(c) = self.shared.status.lock().controller.as_mut() {
                    c.headphones_plugged = jack;
                }
            }
            let headset = match settings.route {
                OutputRoute::Auto => jack,
                OutputRoute::Speaker => false,
                OutputRoute::Headset => true,
            };

            self.sync_stream(&settings)?;
            let enabled = self.shared.status.lock().mic_enabled;
            if enabled && self.mic.as_ref().is_none_or(Worker::finished) {
                self.mic = Some(crate::mic::start(self.shared.clone(), self.link.frames.clone()));
            } else if !enabled {
                self.mic = None;
            }
            let mic = (enabled && self.link.frames.ready.load(Ordering::Acquire))
                .then(|| self.link.external_mic.load(Ordering::Relaxed));
            let mic_changed = self.builder.mic != mic;
            self.builder.mic = mic;
            if !self.model.is_ds4() {
                self.link.frames.processing.configure(
                    settings.mic_boost_db,
                    settings.echo_cancellation && mic.is_some() && self.stream.is_some(),
                    mic_changed || self.applied.is_none_or(|s| s.headset != headset),
                );
            }
            if mic.is_some() && Instant::now() >= next_mic_status {
                let mut status = self.shared.status.lock();
                if status.mic_enabled {
                    status.mic_message = self.link.frames.status();
                }
                next_mic_status = Instant::now() + Duration::from_millis(100);
            }

            let desired = AudioState {
                headset,
                volume: settings.volume,
                // The mute button light shows that audio streams to the controller.
                mute_led: !self.model.is_ds4() && self.stream.is_some() && mic.is_none(),
            };
            // The DualShock 4 control report arms its audio path: only send it while streaming.
            let ds4_idle = self.model.is_ds4() && self.stream.is_none();
            if !ds4_idle && (self.applied != Some(desired) || mic_changed) {
                if let Some(previous) = self.applied {
                    if previous.headset != desired.headset {
                        self.shared.log(if desired.headset {
                            "Audio output switched to the headset jack"
                        } else {
                            "Audio output switched to the controller speaker"
                        });
                    }
                }
                let report = self.state_report(&desired);
                self.send(report)?;
                if mic_changed {
                    let report = self.builder.mic_control();
                    self.send(report)?;
                }
                self.applied = Some(desired);
                self.shared.status.lock().active_headset = headset;
            }

            if self.stream.is_some() {
                self.stream_tick(headset)?;
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    // ---- audio stream -------------------------------------------------------------------

    fn sync_stream(&mut self, settings: &Settings) -> Result<()> {
        if let Some(stream) = &self.stream {
            let source_changed = stream.source_id != settings.source_device_id;
            let failed = stream.capture.finished();
            if !settings.streaming_enabled || source_changed || failed {
                if failed {
                    self.stream_retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
                self.stop_stream();
            }
        }
        if self.stream.is_none()
            && settings.streaming_enabled
            && self.stream_retry_at.is_none_or(|t| Instant::now() >= t)
        {
            self.start_stream(settings)?;
        }
        Ok(())
    }

    /// The report that sets route and volume: DualSense `0x32`, DualShock 4 `0x11` (armed).
    fn state_report(&mut self, state: &AudioState) -> Vec<u8> {
        if self.model.is_ds4() {
            ds4::control_report(state, true)
        } else {
            self.builder.state_report(state)
        }
    }

    fn start_stream(&mut self, settings: &Settings) -> Result<()> {
        let (codec, rate, period_ms, input_frames) = if self.model.is_ds4() {
            let codec = Codec::Sbc {
                encoder: Box::new(sbc::Encoder::new()),
                frames: [[0; sbc::FRAME_BYTES]; ds4::FRAMES_PER_REPORT],
            };
            (codec, ds4::SAMPLE_RATE, ds4::REPORT_PERIOD_MS, ds4::PCM_FRAMES_PER_REPORT)
        } else {
            let mut encoder = Box::new(
                opus1::OpusEncoder::new(
                    opus1::SampleRate::Hz48000,
                    opus1::Channels::Stereo,
                    opus1::Application::Audio,
                )
                .map_err(|e| anyhow!("Opus encoder: {e:?}"))?,
            );
            encoder.set_expert_frame_duration(opus1::FrameDuration::Ms10);
            encoder.set_bitrate(opus1::Bitrate::BitsPerSecond(
                NonZeroU32::new((protocol::OPUS_PACKET_BYTES * 8 * 100) as u32).unwrap(),
            ));
            encoder.set_vbr(false);
            let codec = Codec::Opus {
                encoder,
                output: vec![0.0; protocol::FRAMES_PER_OPUS * 2 * protocol::CHANNELS],
                opus_a: [0; protocol::OPUS_PACKET_BYTES],
                opus_b: [0; protocol::OPUS_PACKET_BYTES],
            };
            (
                codec,
                protocol::SAMPLE_RATE,
                protocol::REPORT_PERIOD_MS,
                protocol::INPUT_FRAMES_PER_OPUS * 2,
            )
        };

        // A virtual cable as source: route all Windows audio into it while streaming.
        let mut restore_default = None;
        if let Some(id) = settings.source_device_id.as_deref().filter(|id| audio::is_virtual_render(id)) {
            let previous = audio::default_output_id();
            if previous.as_deref() != Some(id) {
                match audio::set_default_device(id) {
                    Ok(()) => {
                        self.shared.log("Source set as the Windows default output");
                        restore_default = previous;
                    }
                    Err(err) => self.shared.log(format!("Could not change the default output: {err}")),
                }
            }
        }

        let ring = Arc::new(SampleRing::new(samples_for_ms(rate, 1000)));
        let capture =
            audio::spawn_loopback(settings.source_device_id.clone(), rate, ring.clone(), self.shared.clone());
        let source_name = audio::device_name(settings.source_device_id.as_deref())
            .unwrap_or_else(|| "Windows default output".into());

        // Opening the audio session. DualSense: repeat the state report, as the reference
        // does. DualShock 4: the run loop arms audio with its control report right away.
        if !self.model.is_ds4() {
            self.builder.reset();
            let state = AudioState {
                mute_led: self.builder.mic.is_none(),
                ..self.applied.unwrap_or(AudioState {
                    headset: false,
                    volume: settings.volume,
                    mute_led: true,
                })
            };
            for _ in 0..8 {
                let report = self.builder.state_report(&state);
                self.send(report)?;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.ds4_builder.reset();
        self.applied = None;

        self.stream = Some(Stream {
            capture,
            ring,
            rate,
            source_id: settings.source_device_id.clone(),
            restore_default,
            clock: PacketClock::new(period_ms),
            codec,
            input: vec![0.0; input_frames * protocol::CHANNELS],
            primed: false,
        });
        self.shared.log(format!("Streaming \"{source_name}\" to the controller"));
        let mut status = self.shared.status.lock();
        status.streaming = true;
        status.source_name = Some(source_name);
        status.last_error = None;
        Ok(())
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            if let Some(previous) = &stream.restore_default {
                match audio::set_default_device(previous) {
                    Ok(()) => self.shared.log("Previous Windows default output restored"),
                    Err(err) => self.shared.log(format!("Could not restore the default output: {err}")),
                }
            }
            drop(stream);
            if self.model.is_ds4() {
                // Disarm the audio path; the next stream re-arms it.
                if let Some(state) = self.applied.take() {
                    let _ = self.send(ds4::control_report(&state, false));
                }
            } else if let Some(applied) = self.applied {
                // Turn the mute button light off, also when the app is quitting.
                let state = AudioState { mute_led: false, ..applied };
                let report = self.builder.state_report(&state);
                if self.send(report).is_ok() {
                    self.applied = Some(state);
                }
            }
            self.shared.log("Streaming stopped");
            let mut status = self.shared.status.lock();
            status.streaming = false;
            status.source_name = None;
        }
    }

    fn stream_tick(&mut self, headset: bool) -> Result<()> {
        let stats = &self.shared.stats;
        let stream = self.stream.as_mut().unwrap();
        let rate = stream.rate;
        let target = samples_for_ms(rate, PCM_TARGET_MS);
        let maximum = samples_for_ms(rate, PCM_MAX_MS);
        let need = stream.input.len();

        let buffered = stream.ring.len();
        if buffered > maximum {
            let dropped = stream.ring.discard(buffered - target);
            stats
                .dropped_us
                .fetch_add(samples_to_us(rate, dropped), Ordering::Relaxed);
        }

        // Jitter buffer: after silence, wait until the target latency is buffered.
        if !stream.primed && stream.ring.len() >= target {
            stream.primed = true;
        }
        if stream.primed {
            let deadline = Instant::now() + Duration::from_millis(8);
            while stream.ring.len() < need && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let got = stream.ring.read(&mut stream.input);
            if got < need {
                stream.input[got..].fill(0.0);
                stream.primed = false;
                stats.underflows.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            stream.input.fill(0.0);
        }

        let report = match &mut stream.codec {
            Codec::Opus {
                encoder,
                output,
                opus_a,
                opus_b,
            } => {
                protocol::resample_stereo_linear(&stream.input, output);
                let half = protocol::FRAMES_PER_OPUS * protocol::CHANNELS;
                encode_frame(encoder, &output[..half], opus_a)?;
                encode_frame(encoder, &output[half..], opus_b)?;
                self.builder.audio_report(opus_a, opus_b, headset).to_vec()
            }
            Codec::Sbc { encoder, frames } => {
                if !headset {
                    // The DualShock 4 speaker is mono.
                    for frame in stream.input.chunks_exact_mut(protocol::CHANNELS) {
                        let mono = (frame[0] + frame[1]) * 0.5;
                        frame.fill(mono);
                    }
                }
                let chunk = sbc::FRAME_SAMPLES * protocol::CHANNELS;
                for (pcm, frame) in stream.input.chunks_exact(chunk).zip(frames.iter_mut()) {
                    encoder.encode(pcm, frame);
                }
                self.ds4_builder.audio_report(frames, headset).to_vec()
            }
        };

        stream.clock.wait();
        if self.builder.mic.is_some() {
            // Use the 48 kHz playback timeline before the controller's 512-to-480 ClockFix.
            self.link.frames.processing.render(&stream.input);
        }
        stats
            .pcm_buffered_us
            .store(samples_to_us(rate, stream.ring.len()), Ordering::Relaxed);
        self.send(report)?;
        stats.reports_produced.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn shutdown(&mut self) {
        self.mic = None;
        if self.builder.mic.take().is_some() {
            let report = self.builder.mic_control();
            let _ = self.send(report);
        }
        self.stop_stream();
        // Give the writer a moment to flush the final reports.
        let end = Instant::now() + Duration::from_millis(300);
        while !self.tx.is_empty() && Instant::now() < end && self.link.alive.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn samples_to_us(rate: usize, samples: usize) -> u64 {
    (samples as u64 * 1_000_000) / (rate * protocol::CHANNELS) as u64
}

fn encode_frame(encoder: &mut opus1::OpusEncoder, pcm: &[f32], out: &mut [u8; protocol::OPUS_PACKET_BYTES]) -> Result<()> {
    out.fill(0);
    let n = encoder
        .encode(pcm, protocol::FRAMES_PER_OPUS, out)
        .map_err(|e| anyhow!("Opus encode failed: {e:?}"))?;
    if n == 0 || n > protocol::OPUS_PACKET_BYTES {
        return Err(anyhow!("Opus produced an invalid packet size: {n}"));
    }
    Ok(())
}

/// Fixed-rate scheduler with drift recovery.
struct PacketClock {
    start: Instant,
    period: f64,
    next: f64,
}

impl PacketClock {
    fn new(period_ms: f64) -> Self {
        Self {
            start: Instant::now(),
            period: period_ms / 1000.0,
            next: 0.0,
        }
    }

    fn wait(&mut self) {
        self.next += self.period;
        loop {
            let now = self.start.elapsed().as_secs_f64();
            let remaining = self.next - now;
            if remaining <= 0.0 {
                // Far behind (e.g. after a stall): resynchronise instead of bursting.
                if -remaining > 0.1 {
                    self.next = now;
                }
                return;
            }
            if remaining > 0.002 {
                std::thread::sleep(Duration::from_millis(1));
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

struct TimerResolution;

impl TimerResolution {
    fn new() -> Self {
        unsafe { windows::Win32::Media::timeBeginPeriod(1) };
        Self
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe { windows::Win32::Media::timeEndPeriod(1) };
    }
}

fn raise_thread_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}
