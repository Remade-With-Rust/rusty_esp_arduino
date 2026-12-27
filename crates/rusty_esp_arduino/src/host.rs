//! The laptop board: the same sketch, no chip.
//!
//! The camera is a colour-bar test pattern JPEG-encoded by `rusty_jpeg`, or a
//! directory of JPEGs played in name order; the microphone is a tone, or a
//! PCM WAV file played on a loop. Both pace themselves to the configured
//! rate like a sensor would, unless [`HostBoard::unpaced`] (tests). Wi-Fi
//! "joins" instantly: the laptop is already on its network.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusty_esp_audio_core::codec::wav::{WavCodec, WavHeader};
use rusty_esp_core::error::Error as CoreError;
use rusty_esp_core::error::Result as CoreResult;
use rusty_esp_core::frame::{Geometry, PixelFormat};
use rusty_esp_core::hal::{Kv, Rng, check_key};
use rusty_esp_core::pcm::{PcmFormat, SampleFormat};
use rusty_esp_core::time::Micros;
use rusty_esp_image_core::source::{ImageSource, TestPattern};

use crate::board::{Board, Jpeg, Pcm};
use crate::error::{Error, Result};
use crate::{cam, mic};

/// Where the laptop's frames come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Camera {
    /// Colour bars at the configured size, JPEG-encoded per frame.
    Pattern,
    /// Every `*.jpg` / `*.jpeg` in a directory, in name order, looped.
    JpegDir(PathBuf),
}

/// Where the laptop's audio comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Microphone {
    /// A sine tone in the configured format (`I16` only).
    Sine {
        /// Frequency in Hz.
        freq_hz: f32,
        /// Peak amplitude.
        amplitude: i16,
    },
    /// A PCM WAV file, looped; its own format wins over the configured one.
    Wav(PathBuf),
}

/// The laptop board.
pub struct HostBoard {
    camera: Camera,
    microphone: Microphone,
    paced: bool,
    started: Instant,
    ssid: Option<String>,
    cam: Option<CamRun>,
    mic: Option<MicRun>,
    store: PathBuf,
    store_taken: bool,
    provisioning: Option<String>,
    settings: Option<(String, String)>,
    radar: Option<crate::radar::Config>,
}

/// What the installed laptop board was last asked to publish on the local
/// network: `(hostname, instance, service_type, port, txt)`. The laptop has
/// no mDNS of its own, and a device nothing can discover is exactly the
/// defect, so the ask is recorded and [`advertised`] hands it to a test.
type Advert = (String, String, String, u16, Vec<(String, String)>);
static ADVERTISED: Mutex<Option<Advert>> = Mutex::new(None);

/// Every TXT update the laptop board was asked for after publishing, oldest
/// first. Adoption must change the record, and [`advertised_updates`] is how
/// a test proves it did.
static ADVERTISED_UPDATES: Mutex<Vec<Vec<(String, String)>>> = Mutex::new(Vec::new());

/// The TXT updates the laptop board was asked for, oldest first.
#[must_use]
pub fn advertised_updates() -> Vec<Vec<(String, String)>> {
    ADVERTISED_UPDATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// What the laptop board was last asked to publish, if anything.
#[must_use]
pub fn advertised() -> Option<Advert> {
    ADVERTISED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Every `max_fds` the installed laptop board was asked to prepare for, in
/// order. The laptop has nothing to register, but a sketch that reached a
/// runtime without asking is the defect that stopped C2's first boot, so the
/// ask is recorded and [`async_prepared`] hands it to a test.
static ASYNC_PREPARED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// How many times the laptop board was told its running image is good.
static OTA_RUNNING_VALID: AtomicUsize = AtomicUsize::new(0);

/// The timeout the laptop board's liveness watchdog was armed with, if any.
static LIVENESS_ARMED: Mutex<Option<u32>> = Mutex::new(None);
/// Loop passes the laptop board was told about.
static LIVENESS_FEEDS: AtomicUsize = AtomicUsize::new(0);
/// Boots the laptop board has counted (one per `run`).
static BOOTS: AtomicUsize = AtomicUsize::new(0);

/// The timeout [`Board::liveness_begin`] was called with, if it was.
#[must_use]
pub fn liveness_armed() -> Option<u32> {
    *LIVENESS_ARMED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// How many times [`Board::liveness_feed`] was called: one per loop pass.
#[must_use]
pub fn liveness_feeds() -> usize {
    LIVENESS_FEEDS.load(Ordering::Relaxed)
}

/// How many times [`Board::ota_running_valid`] was called: once, after the
/// endpoint came up, on a board that handed over a slot.
#[must_use]
pub fn ota_running_valid_calls() -> usize {
    OTA_RUNNING_VALID.load(Ordering::Relaxed)
}

/// What the laptop board was asked to prepare for, oldest first.
#[must_use]
pub fn async_prepared() -> Vec<usize> {
    ASYNC_PREPARED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// What a "sensor" saw: the queue a test fills with
/// [`inject_presence`]; `radar_read` drains it.
static READINGS: Mutex<Vec<crate::radar::Presence>> = Mutex::new(Vec::new());

/// Act as the sensor: hand the installed laptop board this reading; the
/// sketch's next `radar::read` returns it.
pub fn inject_presence(reading: crate::radar::Presence) {
    READINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(reading);
}

/// What a "phone" wrote to the laptop board: the credential queue a test
/// fills with [`inject_credentials`]; `provision_poll` drains it.
static INJECTED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static LAST_PROVISIONING: Mutex<Option<String>> = Mutex::new(None);
static LAST_SETTINGS: Mutex<Option<(String, String)>> = Mutex::new(None);

/// Act as the phone: hand the installed laptop board these credentials; the
/// sketch's next `provision::poll` returns them.
pub fn inject_credentials(ssid: &str, psk: &str) {
    INJECTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((ssid.to_owned(), psk.to_owned()));
}

/// The name the laptop board last advertised under, for tests.
#[must_use]
pub fn provisioning_name() -> Option<String> {
    LAST_PROVISIONING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// How many times the sketch asked the laptop board to restart.
static RESTARTS: AtomicUsize = AtomicUsize::new(0);

/// How many restarts the laptop board was asked for, for tests.
#[must_use]
pub fn restarts() -> usize {
    RESTARTS.load(Ordering::Relaxed)
}

/// The settings the laptop board last stored, for tests.
#[must_use]
pub fn stored_settings() -> Option<(String, String)> {
    LAST_SETTINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

impl fmt::Debug for HostBoard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostBoard")
            .field("camera", &self.camera)
            .field("microphone", &self.microphone)
            .field("paced", &self.paced)
            .field("ssid", &self.ssid)
            .field("cam_begun", &self.cam.is_some())
            .field("mic_begun", &self.mic.is_some())
            .finish()
    }
}

impl Default for HostBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl HostBoard {
    /// Colour bars and a 440 Hz tone.
    #[must_use]
    pub fn new() -> Self {
        HostBoard {
            camera: Camera::Pattern,
            microphone: Microphone::Sine {
                freq_hz: 440.0,
                amplitude: 8000,
            },
            paced: true,
            started: Instant::now(),
            ssid: None,
            cam: None,
            mic: None,
            store: default_store(),
            store_taken: false,
            provisioning: None,
            settings: None,
            radar: None,
        }
    }

    /// [`Self::new`], then `JANUS_CAM_DIR` (a directory of JPEGs) and
    /// `JANUS_WAV` (a PCM WAV file) from the environment when set.
    #[must_use]
    pub fn from_env() -> Self {
        let mut board = Self::new();
        if let Some(dir) = std::env::var_os("JANUS_CAM_DIR") {
            board = board.with_camera(Camera::JpegDir(PathBuf::from(dir)));
        }
        if let Some(wav) = std::env::var_os("JANUS_WAV") {
            board = board.with_microphone(Microphone::Wav(PathBuf::from(wav)));
        }
        if let Some(dir) = std::env::var_os("JANUS_KV_DIR") {
            board = board.with_store(PathBuf::from(dir));
        }
        board
    }

    /// Where the device's keys live on the laptop (`JANUS_KV_DIR`, else a
    /// `janus-host-kv` directory in the temp dir). Plaintext; the directory
    /// is the host's stand-in for NVS, and a development one.
    #[must_use]
    pub fn with_store(mut self, dir: impl Into<PathBuf>) -> Self {
        self.store = dir.into();
        self
    }

    /// Use another frame source.
    #[must_use]
    pub fn with_camera(mut self, camera: Camera) -> Self {
        self.camera = camera;
        self
    }

    /// Use another audio source.
    #[must_use]
    pub fn with_microphone(mut self, microphone: Microphone) -> Self {
        self.microphone = microphone;
        self
    }

    /// Deliver frames and blocks as fast as they are asked for (tests).
    #[must_use]
    pub fn unpaced(mut self) -> Self {
        self.paced = false;
        self
    }

    fn now(&self) -> Micros {
        Micros(self.started.elapsed().as_micros() as u64)
    }

    /// Sleep until `due` after the board's start.
    fn pace(&self, due: Duration) {
        if !self.paced {
            return;
        }
        if let Some(wait) = (self.started + due).checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
}

/// When each item of a stream at a fixed interval is due, counted from the
/// board's start. The due time is carried and added to, not multiplied out of
/// the item's number: a `Duration` product divides 64-bit nanoseconds, which
/// on a 32-bit chip is a library call for every frame and block.
struct Schedule {
    interval: Duration,
    /// `interval` times the items so far, at most `u32::MAX` of them.
    due: Duration,
    items: u32,
}

impl Schedule {
    fn every(interval: Duration) -> Self {
        Schedule {
            interval,
            due: Duration::ZERO,
            items: 0,
        }
    }

    fn step(&mut self) {
        if let Some(items) = self.items.checked_add(1) {
            self.items = items;
            self.due = self.due.saturating_add(self.interval);
        }
    }
}

// ------------------------------------------------------------------ camera --

enum CamState {
    Pattern {
        pattern: TestPattern,
        rgb: Vec<u8>,
        width: u16,
        height: u16,
        quality: u8,
        /// The frames so far, for the time the pattern comes round again.
        cycle: Cycle,
    },
    Dir {
        frames: Vec<(Vec<u8>, u16, u16)>,
        next: usize,
    },
}

/// The most bytes of encoded frames the pattern camera keeps, on a laptop. A
/// pass of the pattern is as many frames as the picture has lines.
const CYCLE_BYTES: usize = 16 << 20;

/// The pattern's encoded frames. The marker moves down one line a frame and
/// starts again at the top, so frame `n` and frame `n + height` are the same
/// picture and, from the same encoder, the same bytes: after one pass there
/// is nothing left to draw or to encode.
struct Cycle {
    frames: Vec<Vec<u8>>,
    /// Frames in one pass; 0 once a pass turned out too big to keep.
    period: usize,
    bytes: usize,
    next: usize,
}

impl Cycle {
    fn of(period: usize) -> Self {
        Cycle {
            frames: Vec::new(),
            period,
            bytes: 0,
            next: 0,
        }
    }

    /// The next frame, once a whole pass is held.
    fn replay(&mut self) -> Option<Vec<u8>> {
        if self.period == 0 || self.frames.len() < self.period {
            return None;
        }
        let frame = self.frames.get(self.next)?.clone();
        self.next = (self.next + 1) % self.period;
        Some(frame)
    }

    fn keep(&mut self, frame: &[u8]) {
        if self.period == 0 {
            return;
        }
        self.bytes += frame.len();
        if self.bytes > CYCLE_BYTES {
            *self = Cycle::of(0);
        } else {
            self.frames.push(frame.to_vec());
        }
    }
}

struct CamRun {
    state: CamState,
    schedule: Schedule,
}

impl CamRun {
    fn grab(&mut self, timestamp: Micros) -> Result<Jpeg> {
        self.schedule.step();
        match &mut self.state {
            CamState::Pattern {
                pattern,
                rgb,
                width,
                height,
                quality,
                cycle,
            } => {
                if let Some(bytes) = cycle.replay() {
                    return Ok(Jpeg {
                        bytes,
                        width: *width,
                        height: *height,
                        timestamp,
                    });
                }
                pattern.grab(rgb)?;
                let mut jpeg = Vec::new();
                let enc = rusty_jpeg::encode::Encoder::new(&mut jpeg, *quality);
                enc.encode(rgb, *width, *height, rusty_jpeg::encode::ColorType::Rgb)
                    .map_err(|_| CoreError::Hardware)?;
                cycle.keep(&jpeg);
                Ok(Jpeg {
                    bytes: jpeg,
                    width: *width,
                    height: *height,
                    timestamp,
                })
            }
            CamState::Dir { frames, next } => {
                let (bytes, width, height) = &frames[*next % frames.len()];
                *next = (*next + 1) % frames.len();
                Ok(Jpeg {
                    bytes: bytes.clone(),
                    width: *width,
                    height: *height,
                    timestamp,
                })
            }
        }
    }
}

/// Width and height from a JPEG's SOF marker; `None` for anything that is
/// not a JPEG with a frame header before its scan.
#[must_use]
pub fn jpeg_size(bytes: &[u8]) -> Option<(u16, u16)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        let marker = bytes[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        let is_sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            if i + 9 > bytes.len() {
                return None;
            }
            let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]);
            return Some((width, height));
        }
        if matches!(marker, 0xD9 | 0xDA) {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn load_dir(dir: &Path) -> Result<Vec<(Vec<u8>, u16, u16)>> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
        })
        .collect();
    names.sort();
    let mut frames = Vec::with_capacity(names.len());
    for path in &names {
        let bytes = std::fs::read(path)?;
        let (w, h) = jpeg_size(&bytes).ok_or(CoreError::InvalidFormat)?;
        frames.push((bytes, w, h));
    }
    if frames.is_empty() {
        return Err(Error::Io(format!("{}: no JPEG files", dir.display())));
    }
    Ok(frames)
}

// -------------------------------------------------------------- microphone --

enum MicState {
    Sine {
        format: PcmFormat,
        step: f32,
        phase: f32,
        amplitude: i16,
    },
    Wav {
        format: PcmFormat,
        data: Vec<u8>,
        pos: usize,
    },
}

impl MicState {
    fn format(&self) -> PcmFormat {
        match self {
            MicState::Sine { format, .. } | MicState::Wav { format, .. } => *format,
        }
    }
}

struct MicRun {
    state: MicState,
    block_bytes: usize,
    schedule: Schedule,
}

impl MicRun {
    fn read(&mut self, timestamp: Micros) -> Pcm {
        self.schedule.step();
        let n = self.block_bytes;
        match &mut self.state {
            MicState::Sine {
                format,
                step,
                phase,
                amplitude,
            } => {
                let channels = usize::from(format.channels).max(1);
                let bytes = sine_block(n / (2 * channels), channels, *step, phase, *amplitude);
                Pcm {
                    format: *format,
                    bytes,
                    timestamp,
                }
            }
            MicState::Wav { format, data, pos } => {
                let mut bytes = Vec::with_capacity(n);
                while bytes.len() < n {
                    let take = (n - bytes.len()).min(data.len() - *pos);
                    bytes.extend_from_slice(&data[*pos..*pos + take]);
                    *pos = (*pos + take) % data.len();
                }
                Pcm {
                    format: *format,
                    bytes,
                    timestamp,
                }
            }
        }
    }
}

/// `frames` sample frames of a tone, every channel the same, continuing from
/// `phase` (in turns). The oscillator runs on locals and each frame's bytes
/// are written into a place that is already there: pushing them asked, two
/// bytes at a time, whether the block had room.
fn sine_block(
    frames: usize,
    channels: usize,
    step: f32,
    phase: &mut f32,
    amplitude: i16,
) -> Vec<u8> {
    let mut bytes = vec![0u8; frames * 2 * channels];
    let amplitude = f32::from(amplitude);
    let mut at = *phase;
    for frame in bytes.chunks_exact_mut(2 * channels) {
        let v = ((amplitude * (core::f32::consts::TAU * at).sin()) as i16).to_le_bytes();
        at += step;
        if at >= 1.0 {
            at -= 1.0;
        }
        for sample in frame.chunks_exact_mut(2) {
            sample.copy_from_slice(&v);
        }
    }
    *phase = at;
    bytes
}

fn load_wav(path: &Path) -> Result<(PcmFormat, Vec<u8>)> {
    let bytes = std::fs::read(path)?;
    let (header, data_at) = WavHeader::parse(&bytes)?;
    let WavCodec::Pcm(format) = header.codec else {
        return Err(CoreError::Unsupported.into());
    };
    let end = data_at
        .saturating_add(header.data_len as usize)
        .min(bytes.len());
    let mut data = bytes.get(data_at..end).unwrap_or(&[]).to_vec();
    // The file is played in a loop, so a partial frame at its end would shift
    // every sample of the next pass.
    data.truncate(data.len() - data.len() % format.frame_bytes());
    if data.is_empty() {
        return Err(Error::Io(format!("{}: no PCM data", path.display())));
    }
    Ok((format, data))
}

// ------------------------------------------------------------------- board --

impl Board for HostBoard {
    fn wifi_begin(&mut self, ssid: &str, _psk: &str) -> Result<()> {
        self.ssid = Some(ssid.to_owned());
        Ok(())
    }

    fn local_ip(&self) -> Option<IpAddr> {
        self.ssid.as_ref()?;
        // The address the OS would route a packet from; no packet is sent.
        let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
        probe.connect("192.0.2.1:9").ok()?;
        probe
            .local_addr()
            .ok()
            .map(|a| a.ip())
            .or(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)))
    }

    fn cam_begin(&mut self, config: &cam::Config) -> Result<()> {
        if config.fps == 0 || config.width == 0 || config.height == 0 {
            return Err(CoreError::Unsupported.into());
        }
        let state = match &self.camera {
            Camera::Pattern => {
                let g = Geometry::new(config.width, config.height, PixelFormat::Rgb888)?;
                let width = u16::try_from(config.width).map_err(|_| CoreError::Unsupported)?;
                let height = u16::try_from(config.height).map_err(|_| CoreError::Unsupported)?;
                CamState::Pattern {
                    pattern: TestPattern::new(g, config.fps)?,
                    rgb: vec![0u8; g.byte_len().ok_or(CoreError::Unsupported)?],
                    width,
                    height,
                    quality: config.quality.clamp(1, 100),
                    cycle: Cycle::of(usize::from(height)),
                }
            }
            Camera::JpegDir(dir) => CamState::Dir {
                frames: load_dir(dir)?,
                next: 0,
            },
        };
        self.cam = Some(CamRun {
            state,
            schedule: Schedule::every(Duration::from_micros(1_000_000 / u64::from(config.fps))),
        });
        Ok(())
    }

    fn cam_grab(&mut self) -> Result<Option<Jpeg>> {
        let Some(run) = self.cam.as_ref() else {
            return Err(Error::NotBegun("camera"));
        };
        self.pace(run.schedule.due);
        let timestamp = self.now();
        let Some(run) = self.cam.as_mut() else {
            return Err(Error::NotBegun("camera"));
        };
        run.grab(timestamp).map(Some)
    }

    fn mic_begin(&mut self, config: &mic::Config) -> Result<()> {
        if config.frame_ms == 0 {
            return Err(CoreError::Unsupported.into());
        }
        let state = match &self.microphone {
            Microphone::Sine { freq_hz, amplitude } => {
                if config.format.sample != SampleFormat::I16 {
                    return Err(CoreError::Unsupported.into());
                }
                MicState::Sine {
                    format: config.format,
                    step: freq_hz / config.format.sample_rate_hz as f32,
                    phase: 0.0,
                    amplitude: *amplitude,
                }
            }
            Microphone::Wav(path) => {
                let (format, data) = load_wav(path)?;
                MicState::Wav {
                    format,
                    data,
                    pos: 0,
                }
            }
        };
        let block_bytes = state
            .format()
            .bytes_for_micros(u64::from(config.frame_ms) * 1000)
            .max(1);
        self.mic = Some(MicRun {
            state,
            block_bytes,
            schedule: Schedule::every(Duration::from_millis(u64::from(config.frame_ms))),
        });
        Ok(())
    }

    fn mic_read(&mut self) -> Result<Option<Pcm>> {
        let Some(run) = self.mic.as_ref() else {
            return Err(Error::NotBegun("microphone"));
        };
        self.pace(run.schedule.due);
        let timestamp = self.now();
        let Some(run) = self.mic.as_mut() else {
            return Err(Error::NotBegun("microphone"));
        };
        Ok(Some(run.read(timestamp)))
    }

    fn millis(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn take_kv(&mut self) -> Option<Box<dyn Kv + Send>> {
        if self.store_taken {
            return None;
        }
        self.store_taken = true;
        FileKv::open(&self.store)
            .ok()
            .map(|kv| Box::new(kv) as Box<dyn Kv + Send>)
    }

    fn advertise(
        &mut self,
        hostname: &str,
        instance: &str,
        service_type: &str,
        port: u16,
        txt: &[(String, String)],
    ) -> Result<()> {
        *ADVERTISED.lock().unwrap_or_else(PoisonError::into_inner) = Some((
            hostname.to_owned(),
            instance.to_owned(),
            service_type.to_owned(),
            port,
            txt.to_vec(),
        ));
        Ok(())
    }

    fn advertise_txt(&mut self, _service_type: &str, txt: &[(String, String)]) -> Result<()> {
        ADVERTISED_UPDATES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(txt.to_vec());
        Ok(())
    }

    #[cfg(feature = "mesh")]
    fn ota_sink(&mut self) -> Option<Box<dyn rusty_esp_iroh_core::ota::OtaSink + Send>> {
        // Two 1 MiB slots in memory, the running one holding this crate's
        // own version string -- the iroh package's host model of `esp-ota`.
        let running = rusty_esp_iroh_core::ota::MemorySlots::image(
            concat!("rusty_esp_arduino ", env!("CARGO_PKG_VERSION")),
            b"laptop",
        );
        Some(Box::new(rusty_esp_iroh_core::ota::MemorySlots::new(
            running,
            1 << 20,
        )))
    }

    fn ota_running_valid(&mut self) -> Result<()> {
        OTA_RUNNING_VALID.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn liveness_begin(&mut self, timeout_s: u32) -> Result<()> {
        *LIVENESS_ARMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(timeout_s);
        Ok(())
    }

    fn liveness_feed(&mut self) -> Result<()> {
        LIVENESS_FEEDS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn boot_record(&mut self) -> Result<Option<crate::board::BootRecord>> {
        // A laptop boots on power, every time, and never crashes into a run.
        let boots = BOOTS.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(Some(crate::board::BootRecord {
            reason: crate::board::ResetReason::PowerOn,
            boots: u32::try_from(boots).unwrap_or(u32::MAX),
            crashes: 0,
        }))
    }

    fn prepare_async(&mut self, max_fds: usize) -> Result<()> {
        ASYNC_PREPARED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(max_fds);
        Ok(())
    }

    fn take_rng(&mut self) -> Option<Box<dyn Rng + Send>> {
        Some(Box::new(HostRng))
    }

    fn provision_begin(&mut self, name: &str) -> Result<()> {
        self.provisioning = Some(name.to_owned());
        *LAST_PROVISIONING
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(name.to_owned());
        Ok(())
    }

    fn provision_poll(&mut self) -> Result<Option<(String, String)>> {
        if self.provisioning.is_none() {
            return Ok(None);
        }
        let mut q = INJECTED.lock().unwrap_or_else(PoisonError::into_inner);
        if q.is_empty() {
            Ok(None)
        } else {
            Ok(Some(q.remove(0)))
        }
    }

    fn provision_report(&mut self, joined: bool) -> Result<()> {
        if joined {
            self.provisioning = None;
        }
        Ok(())
    }

    /// The laptop cannot restart itself and must not try; it records the
    /// request so a test can see the sketch asked.
    fn restart(&mut self) -> Result<()> {
        RESTARTS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn radar_begin(&mut self, config: &crate::radar::Config) -> Result<()> {
        self.radar = Some(*config);
        Ok(())
    }

    fn radar_read(&mut self) -> Result<Option<crate::radar::Presence>> {
        if self.radar.is_none() {
            return Ok(None);
        }
        let mut q = READINGS.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(if q.is_empty() {
            None
        } else {
            Some(q.remove(0))
        })
    }

    fn store_settings(&mut self, ssid: &str, psk: &str) -> Result<()> {
        self.settings = Some((ssid.to_owned(), psk.to_owned()));
        *LAST_SETTINGS.lock().unwrap_or_else(PoisonError::into_inner) = self.settings.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_carried_due_time_is_the_multiplied_one() {
        for interval in [
            Duration::ZERO,
            Duration::from_nanos(1),
            Duration::from_micros(1_000_000 / 15),
            Duration::from_micros(33_333),
            Duration::from_millis(20),
            Duration::new(4_294_967_295, 999_999_999),
        ] {
            let mut s = Schedule::every(interval);
            for seq in 0..50_000u32 {
                assert_eq!(s.due, interval.saturating_mul(seq), "{interval:?} x {seq}");
                s.step();
            }
            // and the last item that counts stays the last, as the product's did
            s.items = u32::MAX - 1;
            s.due = interval.saturating_mul(u32::MAX - 1);
            for _ in 0..3 {
                s.step();
                assert_eq!(s.due, interval.saturating_mul(u32::MAX));
            }
        }
    }

    #[test]
    fn jpeg_size_reads_sof0_and_refuses_non_jpegs() {
        // SOI, APP0 (2 bytes), SOF0 with 8 bytes of payload: precision 8,
        // height 240, width 320, 1 component
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02];
        j.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0xF0, 0x01, 0x40, 0x01, 0x01, 0x11, 0x00,
        ]);
        assert_eq!(jpeg_size(&j), Some((320, 240)));
        assert_eq!(jpeg_size(b"RIFF"), None);
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xD9]), None);
    }

    #[test]
    fn pattern_camera_delivers_jpegs_of_the_configured_size() {
        let mut board = HostBoard::new().unpaced();
        assert_eq!(board.cam_grab().unwrap_err(), Error::NotBegun("camera"));
        board.cam_begin(&cam::Config::qvga_jpeg()).unwrap();
        let frame = board.cam_grab().unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (320, 240));
        assert_eq!(jpeg_size(&frame.bytes), Some((320, 240)));
        assert!(frame.bytes.len() > 1000 && frame.bytes.len() < 100_000);
    }

    /// The pattern frames of a camera, and the same frames all drawn and
    /// encoded, which is how the camera made them.
    fn pattern_frames(config: &cam::Config, frames: u32) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut board = HostBoard::new().unpaced();
        board.cam_begin(config).unwrap();
        let g = Geometry::new(config.width, config.height, PixelFormat::Rgb888).unwrap();
        let mut pattern = TestPattern::new(g, config.fps).unwrap();
        let mut rgb = vec![0u8; g.byte_len().unwrap()];
        let (w, h) = (config.width as u16, config.height as u16);
        (0..frames)
            .map(|_| {
                let frame = board.cam_grab().unwrap().unwrap();
                assert_eq!((frame.width, frame.height), (w, h));
                let mut pushed = Vec::new();
                pattern.grab(&mut rgb).unwrap();
                rusty_jpeg::encode::Encoder::new(&mut pushed, config.quality)
                    .encode(&rgb, w, h, rusty_jpeg::encode::ColorType::Rgb)
                    .unwrap();
                (frame.bytes, pushed)
            })
            .unzip()
    }

    #[test]
    fn a_pattern_that_comes_round_is_the_encoded_one_byte_for_byte() {
        let config = cam::Config {
            width: 32,
            height: 24,
            fps: 1000,
            quality: 80,
        };
        // two and a half passes of the marker
        let (frames, encoded) = pattern_frames(&config, 60);
        assert!(frames == encoded);
        assert!(frames[0] != frames[1] && frames[1] == frames[25]);
    }

    #[test]
    fn a_cycle_too_big_to_keep_is_dropped_once() {
        let mut cycle = Cycle::of(3);
        cycle.keep(&[1]);
        assert!(cycle.replay().is_none());
        cycle.keep(&vec![2; CYCLE_BYTES]);
        assert!(cycle.frames.is_empty());
        for _ in 0..4 {
            cycle.keep(&[3]);
            assert!(cycle.replay().is_none());
        }
    }

    #[test]
    fn sine_microphone_fills_blocks_of_the_configured_length() {
        let mut board = HostBoard::new().unpaced();
        assert_eq!(board.mic_read().unwrap_err(), Error::NotBegun("microphone"));
        let config = mic::Config::pcm16_16k();
        board.mic_begin(&config).unwrap();
        let block = board.mic_read().unwrap().unwrap();
        assert_eq!(block.bytes.len(), config.block_bytes());
        assert_eq!(block.frames(), 320);
        let peak = block
            .bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap();
        assert!(peak > 7000 && peak <= 8000, "peak {peak}");
    }

    /// The block as it was first written, one push at a time.
    fn sine_block_pushed(
        frames: usize,
        channels: usize,
        step: f32,
        phase: &mut f32,
        amplitude: i16,
    ) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(frames * 2 * channels);
        for _ in 0..frames {
            let v = (f32::from(amplitude) * (core::f32::consts::TAU * *phase).sin()) as i16;
            *phase += step;
            if *phase >= 1.0 {
                *phase -= 1.0;
            }
            for _ in 0..channels {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn the_tone_is_the_pushed_one_bit_for_bit() {
        for channels in 1..=6 {
            for freq in [0.0f32, 1.0, 440.0, 7_999.5, 15_999.0, 40_000.0, -300.0] {
                for amplitude in [0, 1, 8000, i16::MAX, i16::MIN] {
                    let step = freq / 16_000.0;
                    let (mut a, mut b) = (0.0f32, 0.0f32);
                    for frames in [0, 1, 7, 320, 333] {
                        assert_eq!(
                            sine_block(frames, channels, step, &mut a, amplitude),
                            sine_block_pushed(frames, channels, step, &mut b, amplitude),
                            "{channels} ch, {freq} Hz, {amplitude}"
                        );
                        assert_eq!(a.to_bits(), b.to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn wav_microphone_loops_the_file_in_its_own_format() {
        let format = PcmFormat::new(8000, 1, SampleFormat::I16).unwrap();
        let data: Vec<u8> = (0..100i16).flat_map(i16::to_le_bytes).collect();
        let header = WavHeader::pcm(format, data.len() as u32);
        let mut file = vec![0u8; 64];
        let n = header.write(&mut file).unwrap();
        file.truncate(n);
        file.extend_from_slice(&data);
        let dir = std::env::temp_dir().join(format!("janus-arduino-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        std::fs::write(&path, &file).unwrap();
        let mut board = HostBoard::new()
            .with_microphone(Microphone::Wav(path))
            .unpaced();
        board
            .mic_begin(&mic::Config::pcm16_16k().blocks_of_ms(30))
            .unwrap();
        let block = board.mic_read().unwrap().unwrap();
        assert_eq!(block.format, format, "the file's format wins");
        assert_eq!(block.bytes.len(), 480, "30 ms at 8 kHz mono i16");
        assert_eq!(&block.bytes[..200], &data[..], "then it wraps");
        assert_eq!(&block.bytes[200..400], &data[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recording cut off mid-frame (a full card, a killed recorder) loops
    /// on whole frames: a stray byte at its end used to shift every sample
    /// after the first pass, and a stray sample swapped left and right.
    #[test]
    fn a_wav_cut_off_mid_frame_loops_on_whole_frames() {
        let dir = std::env::temp_dir().join(format!("janus-arduino-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cut.wav");
        let format = PcmFormat::new(8000, 2, SampleFormat::I16).unwrap();
        let data: Vec<u8> = (0..50i16)
            .flat_map(|i| [i, -i])
            .flat_map(i16::to_le_bytes)
            .collect();
        for cut in 0..4 {
            let kept = &data[..data.len() - cut];
            // the header still promises all of it
            let header = WavHeader::pcm(format, data.len() as u32);
            let mut file = vec![0u8; 64];
            let n = header.write(&mut file).unwrap();
            file.truncate(n);
            file.extend_from_slice(kept);
            std::fs::write(&path, &file).unwrap();
            let mut board = HostBoard::new()
                .with_microphone(Microphone::Wav(path.clone()))
                .unpaced();
            board.mic_begin(&mic::Config::pcm16_16k()).unwrap();
            let whole = &kept[..kept.len() / 4 * 4];
            let mut expect = whole.iter().copied().cycle();
            for _ in 0..3 {
                let block = board.mic_read().unwrap().unwrap();
                assert_eq!(block.bytes.len(), 640);
                let want: Vec<u8> = expect.by_ref().take(640).collect();
                assert_eq!(block.bytes, want, "{cut} bytes short");
            }
        }
        // less than one frame is no audio
        std::fs::write(&path, {
            let mut file = vec![0u8; 64];
            let n = WavHeader::pcm(format, 3).write(&mut file).unwrap();
            file.truncate(n);
            file.extend_from_slice(&data[..3]);
            file
        })
        .unwrap();
        let mut board = HostBoard::new().with_microphone(Microphone::Wav(path));
        assert!(board.mic_begin(&mic::Config::pcm16_16k()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn default_store() -> PathBuf {
    std::env::temp_dir().join("janus-host-kv")
}

/// A [`Kv`] over a directory: one file per key, the value its bytes. The
/// laptop's stand-in for NVS — nothing here is encrypted, which is why the
/// default directory is a temp one and a firmware never uses this type.
#[derive(Debug, Clone)]
pub struct FileKv {
    dir: PathBuf,
}

impl FileKv {
    /// Open (creating) `dir`.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(FileKv {
            dir: dir.to_path_buf(),
        })
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }
}

impl Kv for FileKv {
    fn get(&self, key: &str, out: &mut [u8]) -> CoreResult<Option<usize>> {
        check_key(key)?;
        match std::fs::read(self.path(key)) {
            Ok(value) => {
                if out.len() < value.len() {
                    return Err(CoreError::BufferTooSmall {
                        needed: value.len(),
                    });
                }
                out[..value.len()].copy_from_slice(&value);
                Ok(Some(value.len()))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(CoreError::Hardware),
        }
    }

    fn put(&mut self, key: &str, value: &[u8]) -> CoreResult<()> {
        check_key(key)?;
        std::fs::write(self.path(key), value).map_err(|_| CoreError::Hardware)
    }

    fn remove(&mut self, key: &str) -> CoreResult<bool> {
        check_key(key)?;
        match std::fs::remove_file(self.path(key)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(CoreError::Hardware),
        }
    }
}

/// The operating system's random source as the family's [`Rng`] seam.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostRng;

impl Rng for HostRng {
    fn fill(&mut self, buf: &mut [u8]) -> CoreResult<()> {
        rand::RngCore::fill_bytes(&mut rand::rng(), buf);
        Ok(())
    }
}
