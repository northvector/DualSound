//! Windows audio: device listing, loopback capture and the default-endpoint switch used
//! to route Windows audio into a virtual cable.

use crate::protocol::CHANNELS;
use crate::shared::Shared;
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

/// Name fragments of common virtual audio cable drivers.
const VIRTUAL_MARKERS: [&str; 7] = [
    "cable", "vb-audio", "voicemeeter", "virtual", "line 1", "vac", "hi-fi cable",
];

#[derive(Clone, Debug)]
pub struct DeviceEntry {
    pub id: String,
    pub name: String,
    pub is_virtual: bool,
}

pub fn com_init() {
    let _ = wasapi::initialize_mta();
}

fn float_format(sample_rate: usize) -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, sample_rate, CHANNELS, None)
}

pub fn is_virtual_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    VIRTUAL_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn list_devices(direction: Direction) -> Result<Vec<DeviceEntry>> {
    let enumerator = DeviceEnumerator::new()?;
    let collection = enumerator.get_device_collection(direction)?;
    let mut devices = Vec::new();
    for device in &collection {
        let device = device?;
        let id = device.get_id()?;
        let name = device.get_friendlyname().unwrap_or_else(|_| id.clone());
        let adapter = device.get_interface_friendlyname().unwrap_or_default();
        devices.push(DeviceEntry {
            is_virtual: is_virtual_name(&name) || is_virtual_name(&adapter),
            id,
            name,
        });
    }
    Ok(devices)
}

/// Active playback devices.
pub fn list_render_devices() -> Result<Vec<DeviceEntry>> {
    list_devices(Direction::Render)
}

pub fn is_virtual_render(id: &str) -> bool {
    list_render_devices()
        .map(|devices| devices.iter().any(|d| d.id == id && d.is_virtual))
        .unwrap_or(false)
}

fn open_device(id: Option<&str>, direction: Direction) -> Result<wasapi::Device> {
    let enumerator = DeviceEnumerator::new()?;
    Ok(match id {
        Some(id) => enumerator
            .get_device(id)
            .context("the selected audio device is not available")?,
        None => enumerator.get_default_device(direction)?,
    })
}

fn open_render_device(id: Option<&str>) -> Result<wasapi::Device> {
    open_device(id, Direction::Render)
}

pub fn device_name(id: Option<&str>) -> Option<String> {
    open_render_device(id).ok()?.get_friendlyname().ok()
}

/// Interleaved stereo float ring shared by the capture thread and the stream clock.
pub struct SampleRing {
    data: Mutex<VecDeque<f32>>,
    capacity: usize,
}

impl SampleRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            data: Mutex::new(VecDeque::with_capacity(capacity)),
            capacity,
        }
    }

    pub fn push(&self, samples: impl Iterator<Item = f32>) {
        let mut data = self.data.lock();
        for sample in samples {
            if data.len() == self.capacity {
                data.pop_front();
            }
            data.push_back(sample);
        }
    }

    pub fn len(&self) -> usize {
        self.data.lock().len()
    }

    /// Fills `out` from the front; returns how many samples were real.
    pub fn read(&self, out: &mut [f32]) -> usize {
        let mut data = self.data.lock();
        let n = out.len().min(data.len());
        for (slot, sample) in out.iter_mut().zip(data.drain(..n)) {
            *slot = sample;
        }
        n
    }

    pub fn discard(&self, count: usize) -> usize {
        let mut data = self.data.lock();
        let n = count.min(data.len());
        data.drain(..n);
        n
    }
}

/// A worker thread with a stop flag.
pub struct Worker {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn spawn(name: &str, body: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || body(flag))
            .expect("failed to spawn thread");
        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Captures the mix of a playback device (WASAPI loopback) as stereo float at `sample_rate`.
pub fn spawn_loopback(
    device_id: Option<String>,
    sample_rate: usize,
    ring: Arc<SampleRing>,
    shared: Arc<Shared>,
) -> Worker {
    Worker::spawn("loopback-capture", move |stop| {
        com_init();
        if let Err(err) = loopback_loop(device_id.as_deref(), sample_rate, &ring, &stop) {
            shared.log(format!("Audio capture stopped: {err:#}"));
            shared.status.lock().last_error = Some(format!("Capture: {err}"));
        }
    })
}

fn loopback_loop(device_id: Option<&str>, sample_rate: usize, ring: &SampleRing, stop: &AtomicBool) -> Result<()> {
    let device = open_render_device(device_id)?;
    let mut client = device.get_iaudioclient()?;
    let format = float_format(sample_rate);
    client
        .initialize_client(
            &format,
            Direction::Capture,
            StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: 1_000_000, // 100 ms
            },
            None,
        )
        .context("could not open loopback capture")?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let mut bytes: VecDeque<u8> = VecDeque::with_capacity(64 * 1024);
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(3));
        while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            capture.read_from_device_to_deque(&mut bytes)?;
        }
        let whole = bytes.len() / 4 * 4;
        if whole > 0 {
            let (a, b) = bytes.as_slices();
            let mut flat = Vec::with_capacity(whole);
            flat.extend_from_slice(a);
            flat.extend_from_slice(b);
            flat.truncate(whole);
            bytes.drain(..whole);
            ring.push(
                flat.chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            );
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Default endpoint switching via the undocumented IPolicyConfig interface (used by the
// Windows Sound control panel itself).
// ---------------------------------------------------------------------------------------

mod policy {
    #![allow(non_snake_case)]
    use std::ffi::c_void;
    use windows::core::{GUID, HRESULT, PCWSTR};

    #[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    pub unsafe trait IPolicyConfig: windows::core::IUnknown {
        fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
        fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
        fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
        fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
        fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, a: *mut i64, b: *mut i64) -> HRESULT;
        fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
        fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        fn GetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
        fn SetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *const c_void) -> HRESULT;
        pub fn SetDefaultEndpoint(&self, id: PCWSTR, role: i32) -> HRESULT;
        fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
    }

    pub const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
}

/// Makes `device_id` (playback or recording) the Windows default for every role.
pub fn set_default_device(device_id: &str) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    let config: policy::IPolicyConfig =
        unsafe { CoCreateInstance(&policy::CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)? };
    let id = HSTRING::from(device_id);
    for role in 0..3 {
        unsafe { config.SetDefaultEndpoint(windows::core::PCWSTR(id.as_ptr()), role).ok()? };
    }
    Ok(())
}

fn default_id(direction: Direction) -> Option<String> {
    DeviceEnumerator::new()
        .ok()?
        .get_default_device(direction)
        .ok()?
        .get_id()
        .ok()
}

pub fn default_output_id() -> Option<String> {
    default_id(Direction::Render)
}
