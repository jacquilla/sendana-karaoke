//! Vocal Audio I/O Engine (Fase 1A + 1B) — see `docs/prd/vocal-audio-mixer-v1.md`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, SizedSample, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use serde::{Deserialize, Serialize};

pub const AUDIO_FILENAME: &str = "audio.json";
pub const CLIP_THRESHOLD: f32 = 0.89125; // -1 dBFS
const SOFT_KNEE: f32 = 0.75;
pub const MAX_GAIN: f32 = 1.5;
const RING_CAPACITY: usize = 16384; // mono samples, pre-allocated
const DRIFT_COOLDOWN: u32 = 64;
const RAMP_SECONDS: f32 = 0.012;
const RECONNECT_DELAY: Duration = Duration::from_millis(2500);
const WATCHDOG_LOG_EVERY: Duration = Duration::from_secs(10);

// ───────────────────────── Config ─────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub sample_rate: u32,
    pub buffer_size: u32,
    pub input_channel: u16,
    pub secondary_input_enabled: bool,
    pub vocal_gain: f32,
    pub vocal_mute: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            sample_rate: 48000,
            buffer_size: 256,
            input_channel: 0,
            secondary_input_enabled: false,
            vocal_gain: 1.0,
            vocal_mute: false,
        }
    }
}

impl AudioConfig {
    pub fn sanitize(&mut self) {
        if !matches!(self.buffer_size, 128 | 256 | 512) {
            self.buffer_size = 256;
        }
        // Sample rate mengikuti kapabilitas device; di sini hanya batasi ke nilai wajar.
        if !(8000..=192_000).contains(&self.sample_rate) {
            self.sample_rate = 48000;
        }
        self.vocal_gain = if self.vocal_gain.is_finite() {
            self.vocal_gain.clamp(0.0, MAX_GAIN)
        } else {
            1.0
        };
        for slot in [&mut self.input_device, &mut self.output_device] {
            if slot.as_deref().is_some_and(|s| s.trim().is_empty()) {
                *slot = None;
            }
        }
    }

    pub fn load(data_dir: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(data_dir.join(AUDIO_FILENAME)) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| format!("Gagal membuat folder audio: {e}"))?;
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Gagal memformat audio.json: {e}"))?;
        std::fs::write(data_dir.join(AUDIO_FILENAME), json)
            .map_err(|e| format!("Gagal menulis audio.json: {e}"))
    }
}

// ───────────────────────── Pure DSP ─────────────────────────

#[derive(Debug, Default, Clone, Copy)]
pub struct DcState {
    x1: f32,
    y1: f32,
}

/// y[n] = x[n] - x[n-1] + 0.995*y[n-1], flush |y| < 1e-15; non-finite → 0.
#[inline]
pub fn dc_block_sample(x: f32, st: &mut DcState) -> f32 {
    let x = if x.is_finite() { x } else { 0.0 };
    let mut y = x - st.x1 + 0.995 * st.y1;
    st.x1 = x;
    if y.abs() < 1e-15 {
        y = 0.0;
    }
    st.y1 = y;
    y
}

/// Geser `current` menuju `target` maksimal `max_step` per sample.
#[inline]
pub fn step_gain_ramp(current: f32, target: f32, max_step: f32) -> f32 {
    let d = target - current;
    if d > max_step {
        current + max_step
    } else if d < -max_step {
        current - max_step
    } else {
        target
    }
}

/// Rational soft clip: transparan ≤ 0.75, plafon asimtotik 0.89125 (-1 dBFS).
#[inline]
pub fn soft_clip_vocal(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= SOFT_KNEE {
        return x;
    }
    let h = CLIP_THRESHOLD - SOFT_KNEE;
    let d = a - SOFT_KNEE;
    let y = (SOFT_KNEE + h * d / (d + h)).min(CLIP_THRESHOLD);
    y.copysign(x)
}

#[inline]
pub fn is_clip_pre(peak_pre: f32) -> bool {
    peak_pre >= CLIP_THRESHOLD
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftAction {
    None,
    Drop,
    Duplicate,
}

/// Dipanggil sekali per sample output. Target fill = 1x buffer.
#[derive(Debug, Default)]
pub struct DriftController {
    cooldown: u32,
}

impl DriftController {
    #[inline]
    pub fn next(&mut self, fill: usize, buffer: usize) -> DriftAction {
        if buffer == 0 {
            return DriftAction::None;
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return DriftAction::None;
        }
        let action = if fill * 2 > buffer * 3 {
            DriftAction::Drop
        } else if fill * 4 < buffer {
            DriftAction::Duplicate
        } else {
            DriftAction::None
        };
        if action != DriftAction::None {
            self.cooldown = DRIFT_COOLDOWN;
        }
        action
    }
}

// ───────────────────────── Device selection ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    Explicit,
    OsDefault,
    UsbName,
    AnyCandidate,
}

fn is_webcam(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("webcam") || n.contains("camera") || n.contains("cam ")
}

fn is_usb_audio(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("usb") || n.contains("codec") || n.contains("soundcard") || n.contains("audio interface")
}

/// Urutan: config eksplisit → OS default → pola nama USB (hindari webcam) → kandidat pertama.
pub fn select_device_index(
    names: &[String],
    explicit: Option<&str>,
    os_default: Option<&str>,
) -> Option<(usize, SelectionReason)> {
    let find = |want: &str| names.iter().position(|n| n.eq_ignore_ascii_case(want));
    if let Some(i) = explicit.and_then(find) {
        return Some((i, SelectionReason::Explicit));
    }
    if let Some(i) = os_default.and_then(find) {
        return Some((i, SelectionReason::OsDefault));
    }
    if let Some(i) = names.iter().position(|n| is_usb_audio(n) && !is_webcam(n)) {
        return Some((i, SelectionReason::UsbName));
    }
    if let Some(i) = names.iter().position(|n| !is_webcam(n)) {
        return Some((i, SelectionReason::AnyCandidate));
    }
    (!names.is_empty()).then_some((0, SelectionReason::AnyCandidate))
}

// ───────────────────────── Shared atomics ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EngineStatus {
    Disconnected = 0,
    Running = 1,
    Reconnecting = 2,
    Error = 3,
}

impl EngineStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Running => "running",
            Self::Reconnecting => "reconnecting",
            Self::Error => "error",
        }
    }
}

#[derive(Debug)]
pub struct AudioControl {
    target_gain_bits: AtomicU32,
    vocal_mute: AtomicBool,
}

impl AudioControl {
    pub fn new(gain: f32, mute: bool) -> Self {
        let c = Self {
            target_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            vocal_mute: AtomicBool::new(mute),
        };
        c.set_gain(gain);
        c
    }
    /// Non-finite ditolak (return false); di luar range di-clamp.
    pub fn set_gain(&self, g: f32) -> bool {
        if !g.is_finite() {
            return false;
        }
        self.target_gain_bits
            .store(g.clamp(0.0, MAX_GAIN).to_bits(), Relaxed);
        true
    }
    pub fn gain(&self) -> f32 {
        f32::from_bits(self.target_gain_bits.load(Relaxed))
    }
    pub fn set_mute(&self, m: bool) {
        self.vocal_mute.store(m, Relaxed);
    }
    pub fn mute(&self) -> bool {
        self.vocal_mute.load(Relaxed)
    }
}

#[derive(Debug, Default)]
pub struct AudioTelemetry {
    status: AtomicU8,
    peak_pre_bits: AtomicU32,
    peak_post_bits: AtomicU32,
    pub actual_buffer_size: AtomicU32,
    pub requested_buffer_size: AtomicU32,
    /// (input, output) — hanya ditulis dari thread `sendana-audio`, bukan dari callback.
    pub device_names: std::sync::Mutex<(String, String)>,
    pub sample_rate: AtomicU32,
    pub ring_fill: AtomicU32,
    pub drift_drops: AtomicU64,
    pub drift_dups: AtomicU64,
    input_seen: AtomicBool,
    fill_sum: AtomicU64,
    fill_count: AtomicU64,
    fill_max: AtomicU32,
}

impl AudioTelemetry {
    pub fn status(&self) -> EngineStatus {
        match self.status.load(Relaxed) {
            1 => EngineStatus::Running,
            2 => EngineStatus::Reconnecting,
            3 => EngineStatus::Error,
            _ => EngineStatus::Disconnected,
        }
    }
    fn set_status(&self, s: EngineStatus) {
        self.status.store(s as u8, Relaxed);
    }
    /// Baca & reset peak (dipanggil broadcaster SSE). Mengembalikan (peak_pre, peak_post).
    pub fn take_peaks(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak_pre_bits.swap(0, Relaxed)),
            f32::from_bits(self.peak_post_bits.swap(0, Relaxed)),
        )
    }
}

/// Peak non-negatif finite → urutan bit f32 = urutan numerik, jadi `fetch_max` valid.
#[inline]
fn store_peak(slot: &AtomicU32, peak: f32) {
    slot.fetch_max(peak.to_bits(), Relaxed);
}

// ───────────────────────── MMCSS ─────────────────────────

#[cfg(windows)]
thread_local! {
    static MMCSS_DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Panggil di awal tiap callback; hanya bekerja pada panggilan pertama per thread.
/// Sengaja TIDAK me-revert (tanpa Drop guard lintas thread); OS membersihkan saat thread berakhir.
#[inline]
fn mmcss_register_once() {
    #[cfg(windows)]
    MMCSS_DONE.with(|done| {
        if !done.get() {
            done.set(true);
            let mut task_index = 0u32;
            // SAFETY: argumen valid; hasil diabaikan (gagal = tetap jalan tanpa MMCSS).
            let _ = unsafe {
                windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(
                    windows::core::w!("Pro Audio"),
                    &mut task_index,
                )
            };
        }
    });
}

// ───────────────────────── Callbacks (real-time safe) ─────────────────────────

type Prod = ringbuf::HeapProd<f32>;
type Cons = ringbuf::HeapCons<f32>;

fn make_input_callback<T>(
    mut prod: Prod,
    tel: Arc<AudioTelemetry>,
    input_channel: usize,
    channels: usize,
) -> impl FnMut(&[T], &cpal::InputCallbackInfo) + Send + 'static
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let mut dc = DcState::default();
    move |data: &[T], _| {
        mmcss_register_once();
        let ch = channels.max(1);
        let sel = if input_channel < ch { input_channel } else { 0 };
        let mut peak = 0.0f32;
        let mut i = sel;
        while i < data.len() {
            let s: f32 = cpal::Sample::to_sample(data[i]);
            let y = dc_block_sample(s, &mut dc);
            peak = peak.max(y.abs());
            let _ = prod.try_push(y);
            i += ch;
        }
        store_peak(&tel.peak_pre_bits, peak);
        tel.input_seen.store(true, Relaxed);
    }
}

fn make_output_callback<T>(
    mut cons: Cons,
    tel: Arc<AudioTelemetry>,
    ctl: Arc<AudioControl>,
    channels: usize,
    sample_rate: u32,
) -> impl FnMut(&mut [T], &cpal::OutputCallbackInfo) + Send + 'static
where
    T: SizedSample + cpal::FromSample<f32>,
{
    let ch = channels.max(1);
    let max_step = MAX_GAIN / (RAMP_SECONDS * sample_rate as f32).max(1.0);
    let mut gain = 0.0f32;
    let mut last = 0.0f32;
    let mut drift = DriftController::default();
    move |data: &mut [T], _| {
        mmcss_register_once();
        let buffer = data.len() / ch;
        tel.actual_buffer_size.store(buffer as u32, Relaxed);
        let target = if ctl.mute() { 0.0 } else { ctl.gain() };
        let input_seen = tel.input_seen.load(Relaxed);
        let mut peak = 0.0f32;
        let (mut drops, mut dups) = (0u64, 0u64);
        let fill0 = cons.occupied_len();
        tel.ring_fill.store(fill0 as u32, Relaxed);
        tel.fill_sum.fetch_add(fill0 as u64, Relaxed);
        tel.fill_count.fetch_add(1, Relaxed);
        tel.fill_max.fetch_max(fill0 as u32, Relaxed);

        for frame in data.chunks_mut(ch) {
            let mut dup = false;
            if input_seen {
                match drift.next(cons.occupied_len(), buffer) {
                    DriftAction::Drop => {
                        let _ = cons.try_pop();
                        drops += 1;
                    }
                    DriftAction::Duplicate => {
                        dup = true;
                        dups += 1;
                    }
                    DriftAction::None => {}
                }
            }
            let x = if dup {
                last
            } else {
                match cons.try_pop() {
                    Some(v) => {
                        last = v;
                        v
                    }
                    None => 0.0,
                }
            };
            gain = step_gain_ramp(gain, target, max_step);
            let y = soft_clip_vocal(x * gain);
            peak = peak.max(y.abs());
            let out: T = T::from_sample(y);
            let silent: T = T::from_sample(0.0f32);
            for (i, s) in frame.iter_mut().enumerate() {
                *s = if i < 2 { out } else { silent };
            }
        }
        store_peak(&tel.peak_post_bits, peak);
        if drops > 0 {
            tel.drift_drops.fetch_add(drops, Relaxed);
        }
        if dups > 0 {
            tel.drift_dups.fetch_add(dups, Relaxed);
        }
    }
}

// ───────────────────────── Device enumeration ─────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub direction: &'static str,
    pub is_os_default: bool,
    pub sample_rate_ranges: Vec<(u32, u32)>,
    pub channels: Vec<u16>,
    pub formats: Vec<String>,
}

fn dev_name(d: &cpal::Device) -> Option<String> {
    d.description().ok().map(|x| x.name().to_string())
}

fn collect_devices(host: &cpal::Host, input: bool) -> Vec<(String, cpal::Device)> {
    let iter = if input { host.input_devices() } else { host.output_devices() };
    match iter {
        Ok(it) => it.filter_map(|d| dev_name(&d).map(|n| (n, d))).collect(),
        Err(_) => Vec::new(),
    }
}

fn ranges_of(d: &cpal::Device, input: bool) -> Vec<cpal::SupportedStreamConfigRange> {
    if input {
        d.supported_input_configs().map(|i| i.collect()).unwrap_or_default()
    } else {
        d.supported_output_configs().map(|i| i.collect()).unwrap_or_default()
    }
}

pub fn enumerate_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for input in [true, false] {
        let default = if input { host.default_input_device() } else { host.default_output_device() }
            .and_then(|d| dev_name(&d));
        for (name, dev) in collect_devices(&host, input) {
            let ranges = ranges_of(&dev, input);
            let mut channels: Vec<u16> = ranges.iter().map(|r| r.channels()).collect();
            channels.sort_unstable();
            channels.dedup();
            let mut formats: Vec<String> =
                ranges.iter().map(|r| format!("{:?}", r.sample_format()).to_lowercase()).collect();
            formats.sort();
            formats.dedup();
            out.push(DeviceInfo {
                is_os_default: default.as_deref() == Some(name.as_str()),
                sample_rate_ranges: ranges
                    .iter()
                    .map(|r| (r.min_sample_rate(), r.max_sample_rate()))
                    .collect(),
                name,
                direction: if input { "input" } else { "output" },
                channels,
                formats,
            });
        }
    }
    out
}

// ───────────────────────── Stream setup ─────────────────────────

enum OpenError {
    NoDevice(String),
    Other(String),
}

fn format_rank(f: SampleFormat) -> Option<u8> {
    match f {
        SampleFormat::F32 => Some(0),
        SampleFormat::I16 => Some(1),
        SampleFormat::U16 => Some(2),
        _ => None,
    }
}

/// Pilih (channels, format) terbaik untuk `rate`; None jika rate tidak didukung.
fn pick_config(
    ranges: &[cpal::SupportedStreamConfigRange],
    rate: u32,
    input: bool,
    input_channel: u16,
) -> Option<(u16, SampleFormat)> {
    ranges
        .iter()
        .filter(|r| r.contains_rate(rate))
        .filter_map(|r| format_rank(r.sample_format()).map(|k| (r, k)))
        .min_by_key(|(r, k)| {
            let ch = r.channels();
            let ch_pen = if input {
                u16::from(ch <= input_channel)
            } else {
                u16::from(ch != 2)
            };
            (ch_pen, *k, ch)
        })
        .map(|(r, _)| (r.channels(), r.sample_format()))
}

fn err_callback(flag: Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        if !matches!(e.kind(), cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied) {
            flag.store(true, Relaxed);
        }
    }
}

fn build_input(
    dev: &cpal::Device,
    cfg: StreamConfig,
    fmt: SampleFormat,
    prod: Prod,
    tel: Arc<AudioTelemetry>,
    sel: usize,
    err: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let ch = cfg.channels as usize;
    match fmt {
        SampleFormat::F32 => dev.build_input_stream(cfg, make_input_callback::<f32>(prod, tel, sel, ch), err_callback(err), None),
        SampleFormat::I16 => dev.build_input_stream(cfg, make_input_callback::<i16>(prod, tel, sel, ch), err_callback(err), None),
        SampleFormat::U16 => dev.build_input_stream(cfg, make_input_callback::<u16>(prod, tel, sel, ch), err_callback(err), None),
        _ => Err(cpal::Error::new(cpal::ErrorKind::UnsupportedConfig)),
    }
}

fn build_output(
    dev: &cpal::Device,
    cfg: StreamConfig,
    fmt: SampleFormat,
    cons: Cons,
    tel: Arc<AudioTelemetry>,
    ctl: Arc<AudioControl>,
    err: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let (ch, sr) = (cfg.channels as usize, cfg.sample_rate);
    match fmt {
        SampleFormat::F32 => dev.build_output_stream(cfg, make_output_callback::<f32>(cons, tel, ctl, ch, sr), err_callback(err), None),
        SampleFormat::I16 => dev.build_output_stream(cfg, make_output_callback::<i16>(cons, tel, ctl, ch, sr), err_callback(err), None),
        SampleFormat::U16 => dev.build_output_stream(cfg, make_output_callback::<u16>(cons, tel, ctl, ch, sr), err_callback(err), None),
        _ => Err(cpal::Error::new(cpal::ErrorKind::UnsupportedConfig)),
    }
}

struct Session {
    _input: Stream,
    _output: Stream,
}

fn open_session(
    cfg: &AudioConfig,
    ctl: &Arc<AudioControl>,
    tel: &Arc<AudioTelemetry>,
    err: &Arc<AtomicBool>,
) -> Result<Session, OpenError> {
    let host = cpal::default_host();
    let ins = collect_devices(&host, true);
    let outs = collect_devices(&host, false);
    for (n, _) in &ins {
        eprintln!("[audio] input candidate: {n}");
    }
    for (n, _) in &outs {
        eprintln!("[audio] output candidate: {n}");
    }
    let in_names: Vec<String> = ins.iter().map(|(n, _)| n.clone()).collect();
    let out_names: Vec<String> = outs.iter().map(|(n, _)| n.clone()).collect();
    let def_in = host.default_input_device().and_then(|d| dev_name(&d));
    let def_out = host.default_output_device().and_then(|d| dev_name(&d));
    let (ii, ir) = select_device_index(&in_names, cfg.input_device.as_deref(), def_in.as_deref())
        .ok_or_else(|| OpenError::NoDevice("input".into()))?;
    let (oi, or) = select_device_index(&out_names, cfg.output_device.as_deref(), def_out.as_deref())
        .ok_or_else(|| OpenError::NoDevice("output".into()))?;
    let (in_name, in_dev) = &ins[ii];
    let (out_name, out_dev) = &outs[oi];
    eprintln!("[audio] selected input '{in_name}' ({ir:?}), output '{out_name}' ({or:?})");

    let in_ranges = ranges_of(in_dev, true);
    let out_ranges = ranges_of(out_dev, false);
    let sel_ch = cfg.input_channel;
    let rate = [cfg.sample_rate, 48000, 44100]
        .into_iter()
        .find(|r| {
            pick_config(&in_ranges, *r, true, sel_ch).is_some()
                && pick_config(&out_ranges, *r, false, sel_ch).is_some()
        })
        .or_else(|| out_dev.default_output_config().ok().map(|c| c.sample_rate()))
        .ok_or_else(|| OpenError::Other("no common sample rate".into()))?;
    let (in_ch, in_fmt) = pick_config(&in_ranges, rate, true, sel_ch)
        .ok_or_else(|| OpenError::Other(format!("input does not support {rate} Hz")))?;
    let (out_ch, out_fmt) = pick_config(&out_ranges, rate, false, sel_ch)
        .ok_or_else(|| OpenError::Other(format!("output does not support {rate} Hz")))?;

    tel.sample_rate.store(rate, Relaxed);
    tel.requested_buffer_size.store(cfg.buffer_size, Relaxed);
    let mut last_err = String::new();
    // WHY: callback memindahkan producer/consumer, jadi tiap percobaan butuh ring baru;
    // Fixed gagal (WASAPI Shared) → ulang dengan Default untuk input+output sekaligus.
    for buf in [BufferSize::Fixed(cfg.buffer_size), BufferSize::Default] {
        tel.input_seen.store(false, Relaxed);
        let (prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let mk = |channels| StreamConfig { channels, sample_rate: rate, buffer_size: buf };
        let input = match build_input(in_dev, mk(in_ch), in_fmt, prod, tel.clone(), sel_ch as usize, err.clone()) {
            Ok(s) => s,
            Err(e) => {
                last_err = format!("input {buf:?}: {e}");
                eprintln!("[audio] {last_err}");
                continue;
            }
        };
        let output = match build_output(out_dev, mk(out_ch), out_fmt, cons, tel.clone(), ctl.clone(), err.clone()) {
            Ok(s) => s,
            Err(e) => {
                last_err = format!("output {buf:?}: {e}");
                eprintln!("[audio] {last_err}");
                continue;
            }
        };
        // WHY: input dijalankan dulu agar ring buffer tidak kosong saat output callback pertama masuk.
        if let Err(e) = input.play() {
            last_err = format!("input play {buf:?}: {e}");
            eprintln!("[audio] {last_err}");
            continue;
        }
        if let Err(e) = output.play() {
            last_err = format!("output play {buf:?}: {e}");
            eprintln!("[audio] {last_err}");
            continue;
        }
        if let Ok(mut n) = tel.device_names.lock() {
            *n = (in_name.clone(), out_name.clone());
        }
        eprintln!("[audio] running at {rate} Hz, requested buffer {} ({buf:?})", cfg.buffer_size);
        return Ok(Session { _input: input, _output: output });
    }
    Err(OpenError::Other(last_err))
}

// ───────────────────────── Engine thread ─────────────────────────

pub struct AudioEngine {
    pub control: Arc<AudioControl>,
    pub telemetry: Arc<AudioTelemetry>,
    stop: Arc<AtomicBool>,
    reload: Arc<AtomicBool>,
    pending_config: Arc<std::sync::Mutex<Option<AudioConfig>>>,
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Sinkronkan `vocal_gain`/`vocal_mute` live jika tidak diubah eksplisit dibanding `prev`,
/// sehingga `save_audio_config` tidak menimpa state fader terbaru yang digeser lewat HTTP/SSE.
pub fn merge_audio_config_preserving_live(
    prev: &AudioConfig,
    mut incoming: AudioConfig,
    live_gain: f32,
    live_mute: bool,
) -> AudioConfig {
    incoming.sanitize();
    if (incoming.vocal_gain - prev.vocal_gain).abs() < 1e-6 && live_gain.is_finite() {
        incoming.vocal_gain = live_gain.clamp(0.0, MAX_GAIN);
    }
    if incoming.vocal_mute == prev.vocal_mute {
        incoming.vocal_mute = live_mute;
    }
    incoming
}

/// Apakah perubahan config memerlukan rebind stream audio (`cpal`).
pub fn stream_params_changed(a: &AudioConfig, b: &AudioConfig) -> bool {
    a.input_device != b.input_device
        || a.output_device != b.output_device
        || a.sample_rate != b.sample_rate
        || a.buffer_size != b.buffer_size
        || a.input_channel != b.input_channel
        || a.secondary_input_enabled != b.secondary_input_enabled
}

fn sleep_unless_stopped(stop: &AtomicBool, reload: &AtomicBool, total: Duration) {
    let end = Instant::now() + total;
    while !stop.load(Relaxed) && !reload.load(Relaxed) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log_watchdog(tel: &AudioTelemetry) {
    let n = tel.fill_count.swap(0, Relaxed).max(1);
    let avg = tel.fill_sum.swap(0, Relaxed) / n;
    let max = tel.fill_max.swap(0, Relaxed);
    eprintln!(
        "[audio] watchdog fill_avg={avg} fill_max={max} drift_drops={} drift_dups={} actual_buffer={}",
        tel.drift_drops.load(Relaxed),
        tel.drift_dups.load(Relaxed),
        tel.actual_buffer_size.load(Relaxed),
    );
}

/// Payload persis sesuai §5 PRD (`GET /api/audio/meter` SSE & `get_audio_status`).
#[derive(Debug, Clone, Serialize)]
pub struct AudioMeterSnapshot {
    pub status: &'static str,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub sample_rate: u32,
    pub requested_buffer_size: u32,
    pub actual_buffer_size: u32,
    pub peak_pre: f32,
    pub peak_post: f32,
    pub clip_pre: bool,
    pub vocal_gain: f32,
    pub vocal_mute: bool,
}

impl AudioEngine {
    /// Jalankan thread OS `sendana-audio` (di luar Tokio). Tidak pernah panic ke pemanggil.
    pub fn start(mut cfg: AudioConfig) -> Self {
        cfg.sanitize();
        let control = Arc::new(AudioControl::new(cfg.vocal_gain, cfg.vocal_mute));
        let telemetry = Arc::new(AudioTelemetry::default());
        telemetry.sample_rate.store(cfg.sample_rate, Relaxed);
        telemetry
            .requested_buffer_size
            .store(cfg.buffer_size, Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let reload = Arc::new(AtomicBool::new(false));
        let pending_config = Arc::new(std::sync::Mutex::new(None));
        let (c, t, s, r, p) = (
            control.clone(),
            telemetry.clone(),
            stop.clone(),
            reload.clone(),
            pending_config.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("sendana-audio".into())
            .spawn(move || engine_loop(cfg, c, t, s, r, p));
        if spawned.is_err() {
            telemetry.set_status(EngineStatus::Error);
        }
        Self {
            control,
            telemetry,
            stop,
            reload,
            pending_config,
        }
    }

    /// Minta thread `sendana-audio` me-reload/rebind stream secara non-blocking.
    pub fn reload_config(&self, mut cfg: AudioConfig) {
        cfg.sanitize();
        self.telemetry.sample_rate.store(cfg.sample_rate, Relaxed);
        self.telemetry
            .requested_buffer_size
            .store(cfg.buffer_size, Relaxed);
        if let Ok(mut pending) = self.pending_config.lock() {
            *pending = Some(cfg);
        }
        self.reload.store(true, Relaxed);
    }

    #[cfg(test)]
    pub fn new_for_test(mut cfg: AudioConfig) -> Self {
        cfg.sanitize();
        let control = Arc::new(AudioControl::new(cfg.vocal_gain, cfg.vocal_mute));
        let telemetry = Arc::new(AudioTelemetry::default());
        telemetry.sample_rate.store(cfg.sample_rate, Relaxed);
        telemetry
            .requested_buffer_size
            .store(cfg.buffer_size, Relaxed);
        Self {
            control,
            telemetry,
            stop: Arc::new(AtomicBool::new(true)),
            reload: Arc::new(AtomicBool::new(false)),
            pending_config: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    #[cfg(test)]
    pub fn set_peaks_for_test(&self, pre: f32, post: f32) {
        store_peak(&self.telemetry.peak_pre_bits, pre);
        store_peak(&self.telemetry.peak_post_bits, post);
    }

    pub fn snapshot_meter(&self) -> AudioMeterSnapshot {
        let (peak_pre, peak_post) = self.telemetry.take_peaks();
        let (input_device, output_device) = self
            .telemetry
            .device_names
            .lock()
            .map(|g| {
                let i = (!g.0.is_empty()).then(|| g.0.clone());
                let o = (!g.1.is_empty()).then(|| g.1.clone());
                (i, o)
            })
            .unwrap_or((None, None));
        AudioMeterSnapshot {
            status: self.telemetry.status().as_str(),
            input_device,
            output_device,
            sample_rate: self.telemetry.sample_rate.load(Relaxed),
            requested_buffer_size: self.telemetry.requested_buffer_size.load(Relaxed),
            actual_buffer_size: self.telemetry.actual_buffer_size.load(Relaxed),
            peak_pre,
            peak_post,
            clip_pre: is_clip_pre(peak_pre),
            vocal_gain: self.control.gain(),
            vocal_mute: self.control.mute(),
        }
    }
}

fn take_pending_config(
    reload: &AtomicBool,
    pending_config: &std::sync::Mutex<Option<AudioConfig>>,
) -> Option<AudioConfig> {
    if !reload.swap(false, Relaxed) {
        return None;
    }
    pending_config.lock().ok().and_then(|mut g| g.take())
}

fn engine_loop(
    mut cfg: AudioConfig,
    ctl: Arc<AudioControl>,
    tel: Arc<AudioTelemetry>,
    stop: Arc<AtomicBool>,
    reload: Arc<AtomicBool>,
    pending_config: Arc<std::sync::Mutex<Option<AudioConfig>>>,
) {
    let mut ever_connected = false;
    while !stop.load(Relaxed) {
        if let Some(next_cfg) = take_pending_config(&reload, &pending_config) {
            cfg = next_cfg;
        }
        let err = Arc::new(AtomicBool::new(false));
        match open_session(&cfg, &ctl, &tel, &err) {
            Ok(session) => {
                ever_connected = true;
                tel.set_status(EngineStatus::Running);
                let mut last_log = Instant::now();
                let mut reloading = false;
                while !stop.load(Relaxed) && !err.load(Relaxed) {
                    if let Some(next_cfg) = take_pending_config(&reload, &pending_config) {
                        cfg = next_cfg;
                        reloading = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    if last_log.elapsed() >= WATCHDOG_LOG_EVERY {
                        log_watchdog(&tel);
                        last_log = Instant::now();
                    }
                }
                drop(session);
                if reloading {
                    eprintln!("[audio] config changed, rebinding stream");
                    tel.set_status(EngineStatus::Reconnecting);
                    continue;
                }
                if !stop.load(Relaxed) {
                    eprintln!("[audio] stream error / device lost, reconnecting");
                }
                tel.set_status(EngineStatus::Reconnecting);
            }
            Err(e) => {
                let (status, msg) = match e {
                    OpenError::NoDevice(m) => (
                        if ever_connected { EngineStatus::Reconnecting } else { EngineStatus::Disconnected },
                        format!("no {m} device"),
                    ),
                    OpenError::Other(m) => (EngineStatus::Error, m),
                };
                eprintln!("[audio] open failed: {msg}");
                tel.set_status(status);
            }
        }
        sleep_unless_stopped(&stop, &reload, RECONNECT_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sanitize_buffer_size() {
        for (input, want) in [(999, 256), (0, 256), (128, 128), (256, 256), (512, 512)] {
            let mut c = AudioConfig { buffer_size: input, ..Default::default() };
            c.sanitize();
            assert_eq!(c.buffer_size, want, "buffer {input}");
        }
    }

    #[test]
    fn sanitize_vocal_gain() {
        for (input, want) in [(-0.5, 0.0), (5.0, 1.5), (f32::NAN, 1.0), (f32::INFINITY, 1.0), (f32::NEG_INFINITY, 1.0), (0.8, 0.8)] {
            let mut c = AudioConfig { vocal_gain: input, ..Default::default() };
            c.sanitize();
            assert_eq!(c.vocal_gain, want, "gain {input}");
        }
    }

    #[test]
    fn config_roundtrip_and_malformed() {
        let dir = std::env::temp_dir().join(format!("sendana-audio-test-{}", std::process::id()));
        let cfg = AudioConfig { buffer_size: 128, vocal_gain: 1.2, vocal_mute: true, ..Default::default() };
        cfg.save(&dir).unwrap();
        assert_eq!(AudioConfig::load(&dir), cfg);
        std::fs::write(dir.join(AUDIO_FILENAME), "{not json").unwrap();
        assert_eq!(AudioConfig::load(&dir), AudioConfig::default());
        std::fs::write(dir.join(AUDIO_FILENAME), r#"{"buffer_size":999,"vocal_gain":9}"#).unwrap();
        let l = AudioConfig::load(&dir);
        assert_eq!((l.buffer_size, l.vocal_gain), (256, 1.5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn soft_clip_transparent_below_knee() {
        assert_eq!(soft_clip_vocal(0.5), 0.5);
        assert_eq!(soft_clip_vocal(-0.75), -0.75);
        assert_eq!(soft_clip_vocal(0.75), 0.75);
        assert_eq!(soft_clip_vocal(0.0), 0.0);
    }

    #[test]
    fn soft_clip_monotonic_and_capped() {
        let mut prev = 0.75f32;
        let mut x = 0.76f32;
        while x < 20.0 {
            let y = soft_clip_vocal(x);
            assert!(y >= prev && y <= CLIP_THRESHOLD, "x={x} y={y}");
            assert_eq!(soft_clip_vocal(-x), -y);
            prev = y;
            x += 0.05;
        }
        for big in [10.0f32, 1000.0, 1e30, f32::MAX] {
            assert!(soft_clip_vocal(big) <= CLIP_THRESHOLD);
            assert!(soft_clip_vocal(-big) >= -CLIP_THRESHOLD);
        }
        assert!(soft_clip_vocal(1.0) > 0.75);
    }

    #[test]
    fn soft_clip_non_finite_is_zero() {
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(soft_clip_vocal(v), 0.0);
        }
    }

    #[test]
    fn gain_ramp_is_smooth_both_directions() {
        let step = 0.01;
        for (from, to) in [(0.0f32, 1.5f32), (1.5, 0.0)] {
            let mut g = from;
            let mut n = 0;
            while g != to {
                let next = step_gain_ramp(g, to, step);
                assert!((next - g).abs() <= step + 1e-6, "jump {g}->{next}");
                g = next;
                n += 1;
                assert!(n < 1000);
            }
            // WHY: 0.01f32 tidak eksak di biner sehingga akumulasi 150x dapat menyisakan delta kecil (<1 step).
            assert!((150..=151).contains(&n), "n={n}");
        }
        assert_eq!(step_gain_ramp(1.0, 1.0, step), 1.0);
    }

    #[test]
    fn dc_blocker_decays_dc() {
        let mut st = DcState::default();
        let mut y = 0.0;
        for _ in 0..3000 {
            y = dc_block_sample(0.5, &mut st);
        }
        assert!(y.abs() < 1e-3, "y={y}");
    }

    #[test]
    fn dc_blocker_flushes_denormal_and_non_finite() {
        let mut st = DcState::default();
        assert_eq!(dc_block_sample(1e-30, &mut st), 0.0);
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut s = DcState::default();
            assert_eq!(dc_block_sample(v, &mut s), 0.0);
            assert!(dc_block_sample(0.1, &mut s).is_finite());
        }
    }

    #[test]
    fn drift_deadband_is_none() {
        let mut d = DriftController::default();
        for fill in [64, 100, 256, 384] {
            assert_eq!(d.next(fill, 256), DriftAction::None, "fill {fill}");
        }
    }

    #[test]
    fn drift_drop_then_cooldown() {
        let mut d = DriftController::default();
        assert_eq!(d.next(385, 256), DriftAction::Drop);
        for _ in 0..DRIFT_COOLDOWN {
            assert_eq!(d.next(1000, 256), DriftAction::None);
        }
        assert_eq!(d.next(1000, 256), DriftAction::Drop);
    }

    #[test]
    fn drift_dup_then_cooldown() {
        let mut d = DriftController::default();
        assert_eq!(d.next(63, 256), DriftAction::Duplicate);
        for _ in 0..DRIFT_COOLDOWN {
            assert_eq!(d.next(0, 256), DriftAction::None);
        }
        assert_eq!(d.next(0, 256), DriftAction::Duplicate);
    }

    #[test]
    fn clip_pre_threshold() {
        assert!(!is_clip_pre(0.89124));
        assert!(is_clip_pre(0.89125));
        assert!(is_clip_pre(1.0));
    }

    #[test]
    fn device_order_explicit_wins() {
        let n = names(&["Webcam Mic", "USB Audio CODEC", "Realtek"]);
        assert_eq!(select_device_index(&n, Some("realtek"), Some("USB Audio CODEC")), Some((2, SelectionReason::Explicit)));
    }

    #[test]
    fn device_order_missing_explicit_falls_to_os_default() {
        let n = names(&["USB Audio CODEC", "Realtek"]);
        assert_eq!(select_device_index(&n, Some("Ghost"), Some("Realtek")), Some((1, SelectionReason::OsDefault)));
        assert_eq!(select_device_index(&n, None, Some("Realtek")), Some((1, SelectionReason::OsDefault)));
    }

    #[test]
    fn device_order_usb_fallback_avoids_webcam() {
        let n = names(&["USB Webcam Mic", "Realtek", "USB Audio CODEC"]);
        assert_eq!(select_device_index(&n, None, None), Some((2, SelectionReason::UsbName)));
        let n = names(&["USB Camera Mic", "Realtek"]);
        assert_eq!(select_device_index(&n, None, None), Some((1, SelectionReason::AnyCandidate)));
        let n = names(&["Webcam Mic"]);
        assert_eq!(select_device_index(&n, None, None), Some((0, SelectionReason::AnyCandidate)));
        assert_eq!(select_device_index(&[], None, None), None);
    }

    #[test]
    fn control_rejects_non_finite_and_clamps() {
        let c = AudioControl::new(9.0, false);
        assert_eq!(c.gain(), 1.5);
        assert!(!c.set_gain(f32::NAN));
        assert_eq!(c.gain(), 1.5);
        assert!(c.set_gain(-1.0));
        assert_eq!(c.gain(), 0.0);
        c.set_mute(true);
        assert!(c.mute());
    }

    #[test]
    fn peaks_keep_max_and_reset_on_take() {
        let t = AudioTelemetry::default();
        store_peak(&t.peak_pre_bits, 0.3);
        store_peak(&t.peak_pre_bits, 0.7);
        store_peak(&t.peak_pre_bits, 0.5);
        store_peak(&t.peak_post_bits, 0.2);
        assert_eq!(t.take_peaks(), (0.7, 0.2));
        assert_eq!(t.take_peaks(), (0.0, 0.0));
    }

    #[test]
    fn drift_zero_buffer_is_none() {
        let mut d = DriftController::default();
        assert_eq!(d.next(0, 0), DriftAction::None);
        assert_eq!(d.next(512, 0), DriftAction::None);
    }

    #[test]
    fn callbacks_i16_input_to_stereo_output_end_to_end() {
        let (prod, cons) = HeapRb::<f32>::new(RING_CAPACITY).split();
        let tel = Arc::new(AudioTelemetry::default());
        let ctl = Arc::new(AudioControl::new(1.0, false));
        let in_info = cpal::InputCallbackInfo::new(cpal::InputStreamTimestamp {
            callback: cpal::StreamInstant::ZERO,
            capture: cpal::StreamInstant::ZERO,
        });
        let out_info = cpal::OutputCallbackInfo::new(cpal::OutputStreamTimestamp {
            callback: cpal::StreamInstant::ZERO,
            playback: cpal::StreamInstant::ZERO,
        });

        let mut in_cb = make_input_callback::<i16>(prod, tel.clone(), 0, 1);
        let mut out_cb = make_output_callback::<f32>(cons, tel.clone(), ctl, 2, 48000);

        // Sebelum callback input pertama: output harus tetap diam & tidak memicu false drift_dups.
        let mut pre_buf = vec![1.0f32; 8];
        out_cb(&mut pre_buf, &out_info);
        assert_eq!(tel.drift_dups.load(Relaxed), 0);
        assert!(pre_buf.iter().all(|&s| s == 0.0));

        // Masukkan gelombang i16 lewat input callback (256 frame mono).
        let input: Vec<i16> = (0..256)
            .map(|i| if i % 2 == 0 { 16384 } else { -16384 })
            .collect();
        in_cb(&input, &in_info);
        assert!(tel.input_seen.load(Relaxed));

        // Tarik keluar stereo (256 frame x 2 kanal) lewat output callback.
        let mut output = vec![0.0f32; 256 * 2];
        out_cb(&mut output, &out_info);

        assert_eq!(tel.actual_buffer_size.load(Relaxed), 256);
        for frame in output.chunks_exact(2) {
            assert_eq!(frame[0], frame[1], "stereo L must equal R");
        }
        let (peak_pre, peak_post) = tel.take_peaks();
        assert!(peak_pre > 0.4 && peak_pre < 1.0, "peak_pre={peak_pre}");
        assert!(peak_post > 0.0 && peak_post <= CLIP_THRESHOLD, "peak_post={peak_post}");
    }

    #[test]
    fn merge_and_reload_config_behavior() {
        let prev = AudioConfig {
            buffer_size: 256,
            vocal_gain: 1.0,
            vocal_mute: false,
            ..Default::default()
        };
        // Stale form only changes buffer_size -> live gain/mute must be preserved.
        let stale_form = AudioConfig {
            buffer_size: 512,
            vocal_gain: 1.0,
            vocal_mute: false,
            ..Default::default()
        };
        let merged = merge_audio_config_preserving_live(&prev, stale_form, 0.42, true);
        assert_eq!(merged.buffer_size, 512);
        assert!((merged.vocal_gain - 0.42).abs() < 1e-6);
        assert!(merged.vocal_mute);
        assert!(stream_params_changed(&prev, &merged));

        // Explicit gain/mute change overrides live values.
        let explicit = AudioConfig {
            buffer_size: 256,
            vocal_gain: 1.25,
            vocal_mute: true,
            ..Default::default()
        };
        let merged_explicit = merge_audio_config_preserving_live(&prev, explicit, 0.42, false);
        assert!((merged_explicit.vocal_gain - 1.25).abs() < 1e-6);
        assert!(merged_explicit.vocal_mute);
        assert!(!stream_params_changed(&prev, &merged_explicit));

        // Non-blocking reload_config queues pending config and updates requested buffer/rate telemetry.
        let engine = AudioEngine::new_for_test(prev);
        engine.reload_config(AudioConfig {
            buffer_size: 128,
            sample_rate: 44100,
            ..Default::default()
        });
        assert_eq!(engine.telemetry.requested_buffer_size.load(Relaxed), 128);
        assert_eq!(engine.telemetry.sample_rate.load(Relaxed), 44100);
        let taken = take_pending_config(&engine.reload, &engine.pending_config).unwrap();
        assert_eq!(taken.buffer_size, 128);
        assert!(take_pending_config(&engine.reload, &engine.pending_config).is_none());
    }
}
