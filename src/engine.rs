//! Controller connection and audio routing engine.
//!
//! The supervisor scans continuously. Each Bluetooth path gets an independent session:
//! * reader thread: input reports -> headset-jack status + controller buttons;
//! * writer thread: queued output reports -> HID;
//! * loopback thread (while streaming): Windows mix -> PCM ring;
//! * the session thread paces the audio reports: DualSense `0x39` (Opus) every
//!   21.333 ms, DualShock 4 `0x17` (SBC) every 16 ms.

use crate::audio::{self, SampleRing, Worker};
use crate::ds4;
use crate::protocol::{self, AudioState, Model, ReportBuilder};
use crate::sbc;
use crate::settings::{OutputRoute, Settings};
use crate::shared::{Shared, Stats};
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

            shared.engine_stopped.store(true, Ordering::Release);
        })
        .expect("failed to spawn engine thread")
}

struct FoundController {
    path: CString,
    bluetooth: bool,
    model: Model,
}

fn supervise(shared: &Arc<Shared>) {
    let mut api: Option<HidApi> = None;
    let mut sessions = std::collections::HashMap::<CString, std::thread::JoinHandle<()>>::new();
    let mut usb = std::collections::HashMap::new();
    let mut next_id = 0;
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
        sessions.retain(|_, handle| !handle.is_finished());
        if let Ok(found) = find_controllers(hid) {
            usb.retain(|path, id| {
                let present = found.iter().any(|c| !c.bluetooth && &c.path == path);
                if !present {
                    shared.status.lock().disconnect(*id);
                }
                present
            });
            for device in found {
                if sessions.contains_key(&device.path) || usb.contains_key(&device.path) {
                    continue;
                }
                next_id += 1;
                let id = next_id;
                if !device.bluetooth {
                    shared.status.lock().connect(id, device.model, false);
                    usb.insert(device.path, id);
                    continue;
                }
                let shared = shared.clone();
                sessions.insert(
                    device.path.clone(),
                    std::thread::spawn(move || {
                        audio::com_init();
                        raise_thread_priority();
                        let result = HidApi::new()
                            .map_err(anyhow::Error::from)
                            .and_then(|api| run_session(&shared, &api, &device, id));
                        shared.status.lock().disconnect(id);
                        if let Err(err) = result {
                            shared.log(format!("{} #{id}: {err:#}", device.model.name()));
                            shared.status.lock().last_error =
                                Some(format!("{}: {err:#}", device.model.name()));
                        } else {
                            shared.log(format!("Controller #{id} disconnected"));
                        }
                    }),
                );
            }
        }
        sleep_unless_quit(shared, Duration::from_secs(2));
    }
    for handle in sessions.into_values() {
        let _ = handle.join();
    }
}

fn sleep_unless_quit(shared: &Shared, duration: Duration) {
    let end = Instant::now() + duration;
    while !shared.quitting() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn find_controllers(api: &mut HidApi) -> Result<Vec<FoundController>> {
    api.reset_devices()?;
    api.add_devices(protocol::VENDOR_ID, 0)?;
    Ok(api
        .device_list()
        .filter(|info| {
            info.vendor_id() == protocol::VENDOR_ID
                && (info.usage_page() == 0 || (info.usage_page() == 1 && info.usage() == 5))
        })
        .filter_map(|info| {
            Some(FoundController {
                model: Model::from_product(info.product_id())?,
                path: info.path().to_owned(),
                bluetooth: matches!(info.bus_type(), BusType::Bluetooth),
            })
        })
        .collect())
}

// A virtual output is a process-wide choice. Wait for old captures to drain
// before opening a different source, including the Windows default.
#[derive(Default)]
pub struct Routing {
    users: usize,
    source: Option<String>,
    restore: Option<String>,
}
struct RouteLease(Arc<Shared>);
impl RouteLease {
    fn acquire(shared: &Arc<Shared>, source: &Option<String>) -> Option<Self> {
        let mut routing = shared.routing.lock();
        if routing.users != 0 && &routing.source != source {
            return None;
        }
        if routing.users == 0 {
            routing.source = source.clone();
            if let Some(id) = source.as_deref().filter(|id| audio::is_virtual_render(id)) {
                if let Some(previous) = audio::default_output_id().filter(|p| p != id) {
                    match audio::set_default_device(id) {
                        Ok(()) => routing.restore = Some(previous),
                        Err(err) => {
                            shared.log(format!("Could not change the default output: {err}"))
                        }
                    }
                }
            }
        }
        routing.users += 1;
        Some(Self(shared.clone()))
    }
}
impl Drop for RouteLease {
    fn drop(&mut self) {
        let mut routing = self.0.routing.lock();
        routing.users -= 1;
        if routing.users == 0 {
            if let Some(previous) = routing.restore.take() {
                if audio::default_output_id() == routing.source {
                    if let Err(err) = audio::set_default_device(&previous) {
                        self.0
                            .log(format!("Could not restore the default output: {err}"));
                    }
                }
            }
        }
    }
}

/// Connection-wide shared flags between the session and its I/O threads.
struct Link {
    id: u64,
    stats: Stats,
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
    _route: RouteLease,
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
    pending_writes: Receiver<Vec<u8>>,
    builder: ReportBuilder,
    ds4_builder: ds4::AudioReportBuilder,
    applied: Option<AudioState>,
    stream: Option<Stream>,
    mic: Option<Worker>,
    stream_retry_at: Option<Instant>,
}

fn run_session(shared: &Arc<Shared>, api: &HidApi, found: &FoundController, id: u64) -> Result<()> {
    let reader = api
        .open_path(&found.path)
        .context("open controller (read)")?;
    let writer = api
        .open_path(&found.path)
        .context("open controller (write)")?;

    // Reading the Bluetooth calibration feature report (0x05 on both families) switches
    // input to full reports (DualSense 0x31, DualShock 4 0x11).
    let mut feature = [0u8; 41];
    feature[0] = 0x05;
    let _ = reader.get_feature_report(&mut feature);

    shared.log(format!("{} #{id} connected", found.model.name()));
    shared.status.lock().connect(id, found.model, true);
    let link = Arc::new(Link {
        id,
        stats: Stats::default(),
        alive: AtomicBool::new(true),
        headphones: AtomicBool::new(false),
        external_mic: AtomicBool::new(false),
        frames: Arc::default(),
    });
    let (tx, rx) = bounded::<Vec<u8>>(WRITE_QUEUE);

    let reader_thread = spawn_reader(reader, found.model, link.clone(), shared.clone());
    let writer_thread = spawn_writer(writer, rx.clone(), link.clone(), shared.clone());

    shared.status.lock().last_error = None;
    let mut session = Session {
        shared,
        model: found.model,
        link: link.clone(),
        tx,
        pending_writes: rx,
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
            let mut buf = [0u8; 600];
            let mut buttons = 0;
            let mut ds4_mic = crate::mic::Ds4Decoder::new();
            while link.alive.load(Ordering::Acquire) {
                match device.read_timeout(&mut buf, 100) {
                    Ok(0) => {}
                    Ok(n) => {
                        if model.is_ds4() && link.frames.ready.load(Ordering::Acquire) {
                            ds4_mic.push_report(&link.frames, &buf[..n]);
                        }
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
                            let pressed = buttons & !previous;
                            if buttons & protocol::BTN_PS != 0 {
                                if pressed & protocol::BTN_TRIANGLE != 0 {
                                    shared.overlay_requested.store(true, Ordering::Release);
                                }
                            } else if pressed != 0 {
                                let _ = shared.pad_tx.try_send(pressed);
                            }
                            if buttons & !previous & protocol::BTN_MUTE != 0 {
                                let mut status = shared.status.lock();
                                if status.mic_enabled && status.mic_owner == Some(link.id) {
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
            let stats = &link.stats;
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
        self.link.stats.queue_depth.store(depth, Ordering::Relaxed);
        Stats::max(&self.link.stats.queue_max, depth);
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        let mut generation = 0;
        let mut settings = Settings::default();
        let mut last_jack: Option<bool> = None;
        let mut next_mic_status = Instant::now();
        let mut next_ds4_mic_refresh = Instant::now();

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
                if let Some(c) = self.shared.status.lock().controllers.get_mut(&self.link.id) {
                    c.headphones_plugged = jack;
                }
            }
            let headset = match settings.route {
                OutputRoute::Auto => jack,
                OutputRoute::Speaker => false,
                OutputRoute::Headset => true,
            };

            let was_streaming = self.stream.is_some();
            self.sync_stream(&settings)?;
            let playing = self.stream.is_some();
            let ds4 = self.model.is_ds4();
            let enabled = {
                let status = self.shared.status.lock();
                status.mic_enabled && status.mic_owner == Some(self.link.id)
            };
            if enabled && self.mic.as_ref().is_none_or(Worker::finished) {
                self.mic = Some(crate::mic::start(
                    self.shared.clone(),
                    self.link.frames.clone(),
                    ds4,
                ));
            } else if !enabled {
                self.mic = None;
            }
            // A DS4 headset can start delivering microphone reports only after arming.
            // Each session only arms while its explicitly enabled USB capture endpoint is ready.
            let mic = (enabled && self.link.frames.ready.load(Ordering::Acquire))
                .then(|| ds4 || self.link.external_mic.load(Ordering::Relaxed));
            let mic_changed = self.builder.mic != mic;
            self.builder.mic = mic;
            if !ds4 {
                self.link.frames.processing.configure(
                    settings.mic_boost_db,
                    settings.echo_cancellation && mic.is_some() && playing,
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
                volume: if ds4 && !playing { 0 } else { settings.volume },
                // The mute button light shows that audio streams to the controller.
                mute_led: !ds4 && playing && mic.is_none(),
            };
            let ds4_idle = ds4 && !playing && mic.is_none();
            let ds4_refresh = ds4 && mic.is_some() && Instant::now() >= next_ds4_mic_refresh;
            let route_changed = self.applied.is_some_and(|s| s.headset != headset);
            if ds4 && (route_changed || mic_changed) {
                self.discard_ds4_writes();
            }
            if ds4_idle {
                if let Some(state) = self.applied {
                    self.send(ds4::control_report(&state, false, false))?;
                    self.applied = None;
                }
            } else if self.applied != Some(desired)
                || mic_changed
                || ds4_refresh
                || (ds4 && was_streaming != playing)
            {
                if route_changed {
                    if let Some(Stream {
                        codec: Codec::Sbc { encoder, .. },
                        ring,
                        primed,
                        ..
                    }) = &mut self.stream
                    {
                        ring.discard(usize::MAX);
                        encoder.reset();
                        *primed = false;
                    }
                    self.shared.log(if headset {
                        "Audio output switched to the headset jack"
                    } else {
                        "Audio output switched to the controller speaker"
                    });
                }
                let report = self.state_report(&desired);
                self.send(report)?;
                if mic_changed && !ds4 {
                    let report = self.builder.mic_control();
                    self.send(report)?;
                }
                self.applied = Some(desired);
                if ds4 && mic.is_some() {
                    next_ds4_mic_refresh = Instant::now() + Duration::from_secs(1);
                }
                self.shared
                    .status
                    .lock()
                    .controllers
                    .get_mut(&self.link.id)
                    .unwrap()
                    .active_headset = headset;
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

    fn discard_ds4_writes(&self) {
        // The next control report replaces the queued DS4 state. The writer
        // finishes any in-flight write before sending that control report.
        while self.pending_writes.try_recv().is_ok() {}
    }

    /// The report that sets route and volume: DualSense `0x32`, DualShock 4 `0x11`.
    fn state_report(&mut self, state: &AudioState) -> Vec<u8> {
        if self.model.is_ds4() {
            ds4::control_report(state, self.stream.is_some(), self.builder.mic.is_some())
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
            (
                codec,
                ds4::SAMPLE_RATE,
                ds4::REPORT_PERIOD_MS,
                ds4::PCM_FRAMES_PER_REPORT,
            )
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

        let Some(route) = RouteLease::acquire(self.shared, &settings.source_device_id) else {
            return Ok(());
        };
        let ring = Arc::new(SampleRing::new(samples_for_ms(rate, 1000)));
        let capture = audio::spawn_loopback(
            settings.source_device_id.clone(),
            rate,
            ring.clone(),
            self.shared.clone(),
        );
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
            _route: route,
            clock: PacketClock::new(period_ms),
            codec,
            input: vec![0.0; input_frames * protocol::CHANNELS],
            primed: false,
        });
        self.shared
            .log(format!("Streaming \"{source_name}\" to the controller"));
        let mut status = self.shared.status.lock();
        status.controllers.get_mut(&self.link.id).unwrap().source = Some(source_name);
        status.last_error = None;
        Ok(())
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            if self.model.is_ds4() {
                self.discard_ds4_writes();
            }
            drop(stream);
            if let Some(applied) = self.applied.filter(|_| !self.model.is_ds4()) {
                // Turn the mute button light off, also when the app is quitting.
                let state = AudioState {
                    mute_led: false,
                    ..applied
                };
                let report = self.builder.state_report(&state);
                if self.send(report).is_ok() {
                    self.applied = Some(state);
                }
            }
            self.shared.log("Streaming stopped");
            let mut status = self.shared.status.lock();
            status.controllers.get_mut(&self.link.id).unwrap().source = None;
        }
    }

    fn stream_tick(&mut self, headset: bool) -> Result<()> {
        let stats = &self.link.stats;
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
                self.ds4_builder
                    .audio_report(frames, headset, self.builder.mic.is_some())
                    .to_vec()
            }
        };

        stream.clock.wait();
        if !self.model.is_ds4() && self.builder.mic.is_some() {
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
        if self.model.is_ds4() {
            self.stop_stream();
            self.discard_ds4_writes();
            if let Some(state) = self.applied.take() {
                let _ = self.send(ds4::control_report(&state, false, false));
            }
        } else {
            if self.builder.mic.take().is_some() {
                let report = self.builder.mic_control();
                let _ = self.send(report);
            }
            self.stop_stream();
        }
        // Give the writer a moment to flush the final reports.
        let end = Instant::now() + Duration::from_millis(300);
        while !self.tx.is_empty() && Instant::now() < end && self.link.alive.load(Ordering::Acquire)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn samples_to_us(rate: usize, samples: usize) -> u64 {
    (samples as u64 * 1_000_000) / (rate * protocol::CHANNELS) as u64
}

fn encode_frame(
    encoder: &mut opus1::OpusEncoder,
    pcm: &[f32],
    out: &mut [u8; protocol::OPUS_PACKET_BYTES],
) -> Result<()> {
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
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_switch_waits_for_last_session() {
        let shared = Arc::new(Shared::new(Settings::default()));
        let first = RouteLease::acquire(&shared, &None).unwrap();
        let second = RouteLease::acquire(&shared, &None).unwrap();
        drop(first);
        assert!(RouteLease::acquire(&shared, &Some("other".into())).is_none());
        assert_eq!(shared.routing.lock().users, 1);
        drop(second);
        assert_eq!(shared.routing.lock().users, 0);
    }
}
