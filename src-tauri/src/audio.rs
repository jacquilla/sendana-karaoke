//! Vocal Audio I/O Engine (Fase 1 + Fase 2A-1/2A-2 Vocal Tone & Parallel FX Bus) — see `docs/prd/vocal-audio-mixer-v1.md` & `docs/prd/vocal-fx-eq-v2.md`.

use std::f32::consts::{FRAC_1_SQRT_2, PI};
use std::path::Path;
use std::sync::atomic::{
    fence, AtomicBool, AtomicU32, AtomicU64, AtomicU8,
    Ordering::{Acquire, Relaxed, Release},
};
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
pub const EQ_MIN_DB: f32 = -9.0;
pub const EQ_MAX_DB: f32 = 6.0;
pub const REVERB_WET_MAX: f32 = 0.55;
pub const DELAY_WET_MAX: f32 = 0.45;
pub const ECHO_WET_MAX: f32 = 0.45;
pub const ECHO_FEEDBACK_MAX: f32 = 0.45;
pub const WET_RETURN_KNEE: f32 = 0.45;
pub const WET_RETURN_CEILING: f32 = 0.65; // ~-3.7 dBFS plafon total wet sebelum campur ke dry
const GATE_OPEN_THRESH: f32 = 0.007943282; // -42 dBFS
const GATE_CLOSE_THRESH: f32 = 0.003162278; // -50 dBFS
const GATE_SOFT_FLOOR: f32 = 0.25; // -12 dB
const GATE_ATTACK_SEC: f32 = 0.005;
const GATE_HOLD_SEC: f32 = 0.180;
const GATE_RELEASE_SEC: f32 = 0.120;
const GATE_ENV_RELEASE_SEC: f32 = 0.010;
const EQ_LOW_HZ: f32 = 180.0;
const EQ_MID_HZ: f32 = 3000.0;
const EQ_MID_Q: f32 = 1.0;
const EQ_HIGH_HZ: f32 = 9000.0;
const ABBEY_HPF_HZ: f32 = 350.0;
const ABBEY_LPF_HZ: f32 = 8500.0;
const REVERB_PREDELAY_SEC: f32 = 0.020;
const ECHO_FEEDBACK_LPF_HZ: f32 = 3500.0;
const DUCK_ATTACK_SEC: f32 = 0.020;
const DUCK_RELEASE_SEC: f32 = 0.090;
const DUCK_ENV_ATTACK_SEC: f32 = 0.005;
const DUCK_ENV_RELEASE_SEC: f32 = 0.025;
const DUCK_THRESH: f32 = 0.015848932; // -36 dBFS
const DUCK_FLOOR: f32 = 0.63095734; // -4 dB
const BYPASS_RAMP_SEC: f32 = 0.050;
const DELAY_TIME_SMOOTH_SEC: f32 = 0.020;
const RING_CAPACITY: usize = 16384; // mono samples, pre-allocated
const DRIFT_COOLDOWN: u32 = 64;
const RAMP_SECONDS: f32 = 0.012;
const RECONNECT_DELAY: Duration = Duration::from_millis(2500);
const WATCHDOG_LOG_EVERY: Duration = Duration::from_secs(10);

// ───────────────────────── Config ─────────────────────────

#[inline]
fn sanitize_f32(v: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VocalFxConfig {
    pub preset: String,
    pub fx_bypass: bool,
    pub auto_duck_enabled: bool,
    pub noise_gate_enabled: bool,
    pub hpf_enabled: bool,
    pub hpf_hz: u32,
    pub eq_low_db: f32,
    pub eq_mid_db: f32,
    pub eq_high_db: f32,
    pub reverb_wet: f32,
    pub reverb_room: f32,
    pub reverb_damping: f32,
    pub delay_wet: f32,
    pub delay_time_ms: u32,
    pub delay_feedback: f32,
    pub echo_wet: f32,
    pub echo_time_ms: u32,
    pub echo_feedback: f32,
}

impl Default for VocalFxConfig {
    fn default() -> Self {
        Self {
            preset: "studio".to_string(),
            fx_bypass: false,
            auto_duck_enabled: true,
            noise_gate_enabled: false,
            hpf_enabled: true,
            hpf_hz: 85,
            eq_low_db: 1.0,
            eq_mid_db: 1.5,
            eq_high_db: 2.0,
            reverb_wet: 0.22,
            reverb_room: 0.55,
            reverb_damping: 0.45,
            delay_wet: 0.0,
            delay_time_ms: 115,
            delay_feedback: 0.10,
            echo_wet: 0.08,
            echo_time_ms: 210,
            echo_feedback: 0.22,
        }
    }
}

impl VocalFxConfig {
    pub fn from_preset(name: &str) -> Option<Self> {
        let mut cfg = Self::default();
        if cfg.apply_preset(name) {
            Some(cfg)
        } else {
            None
        }
    }

    /// Terapkan preset bawaan (`mc`, `studio`, `hall`, `warm`) sambil mempertahankan
    /// pilihan user untuk `noise_gate_enabled`.
    pub fn apply_preset(&mut self, name: &str) -> bool {
        let key = name.trim().to_ascii_lowercase();
        let keep_gate = self.noise_gate_enabled;
        match key.as_str() {
            "mc" => {
                *self = Self {
                    preset: "mc".to_string(),
                    fx_bypass: true,
                    auto_duck_enabled: false,
                    noise_gate_enabled: keep_gate,
                    hpf_enabled: true,
                    hpf_hz: 100,
                    eq_low_db: -1.0,
                    eq_mid_db: 1.5,
                    eq_high_db: 0.0,
                    reverb_wet: 0.0,
                    reverb_room: 0.45,
                    reverb_damping: 0.50,
                    delay_wet: 0.0,
                    delay_time_ms: 115,
                    delay_feedback: 0.10,
                    echo_wet: 0.0,
                    echo_time_ms: 210,
                    echo_feedback: 0.20,
                };
                true
            }
            "studio" => {
                *self = Self {
                    noise_gate_enabled: keep_gate,
                    ..Self::default()
                };
                true
            }
            "hall" => {
                *self = Self {
                    preset: "hall".to_string(),
                    fx_bypass: false,
                    auto_duck_enabled: true,
                    noise_gate_enabled: keep_gate,
                    hpf_enabled: true,
                    hpf_hz: 85,
                    eq_low_db: 1.5,
                    eq_mid_db: 2.0,
                    eq_high_db: 1.5,
                    reverb_wet: 0.34,
                    reverb_room: 0.72,
                    reverb_damping: 0.40,
                    delay_wet: 0.0,
                    delay_time_ms: 115,
                    delay_feedback: 0.10,
                    echo_wet: 0.18,
                    echo_time_ms: 250,
                    echo_feedback: 0.30,
                };
                true
            }
            "warm" => {
                *self = Self {
                    preset: "warm".to_string(),
                    fx_bypass: false,
                    auto_duck_enabled: true,
                    noise_gate_enabled: keep_gate,
                    hpf_enabled: true,
                    hpf_hz: 80,
                    eq_low_db: 2.5,
                    eq_mid_db: -1.5,
                    eq_high_db: -1.0,
                    reverb_wet: 0.25,
                    reverb_room: 0.55,
                    reverb_damping: 0.55,
                    delay_wet: 0.10,
                    delay_time_ms: 115,
                    delay_feedback: 0.10,
                    echo_wet: 0.06,
                    echo_time_ms: 210,
                    echo_feedback: 0.20,
                };
                true
            }
            _ => false,
        }
    }

    pub fn sanitize(&mut self) {
        let p = self.preset.trim().to_ascii_lowercase();
        self.preset = match p.as_str() {
            "mc" | "studio" | "hall" | "warm" | "custom" => p,
            _ => "custom".to_string(),
        };
        self.hpf_hz = self.hpf_hz.clamp(60, 140);
        self.eq_low_db = sanitize_f32(self.eq_low_db, EQ_MIN_DB, EQ_MAX_DB, 0.0);
        self.eq_mid_db = sanitize_f32(self.eq_mid_db, EQ_MIN_DB, EQ_MAX_DB, 0.0);
        self.eq_high_db = sanitize_f32(self.eq_high_db, EQ_MIN_DB, EQ_MAX_DB, 0.0);
        self.reverb_wet = sanitize_f32(self.reverb_wet, 0.0, REVERB_WET_MAX, 0.22);
        self.reverb_room = sanitize_f32(self.reverb_room, 0.2, 0.9, 0.55);
        self.reverb_damping = sanitize_f32(self.reverb_damping, 0.1, 0.8, 0.45);
        self.delay_wet = sanitize_f32(self.delay_wet, 0.0, DELAY_WET_MAX, 0.0);
        self.delay_time_ms = self.delay_time_ms.clamp(80, 160);
        self.delay_feedback = sanitize_f32(self.delay_feedback, 0.0, 0.15, 0.10);
        self.echo_wet = sanitize_f32(self.echo_wet, 0.0, ECHO_WET_MAX, 0.08);
        self.echo_time_ms = self.echo_time_ms.clamp(180, 350);
        self.echo_feedback = sanitize_f32(self.echo_feedback, 0.0, ECHO_FEEDBACK_MAX, 0.22);
    }

    pub fn to_params(&self) -> FxParams {
        let mut c = self.clone();
        c.sanitize();
        FxParams {
            fx_bypass: c.fx_bypass,
            auto_duck_enabled: c.auto_duck_enabled,
            noise_gate_enabled: c.noise_gate_enabled,
            hpf_enabled: c.hpf_enabled,
            hpf_hz: c.hpf_hz,
            eq_low_db: c.eq_low_db,
            eq_mid_db: c.eq_mid_db,
            eq_high_db: c.eq_high_db,
            reverb_wet: c.reverb_wet,
            reverb_room: c.reverb_room,
            reverb_damping: c.reverb_damping,
            delay_wet: c.delay_wet,
            delay_time_ms: c.delay_time_ms,
            delay_feedback: c.delay_feedback,
            echo_wet: c.echo_wet,
            echo_time_ms: c.echo_time_ms,
            echo_feedback: c.echo_feedback,
        }
    }
}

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
    pub fx: VocalFxConfig,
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
            fx: VocalFxConfig::default(),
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
        self.fx.sanitize();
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

#[inline]
pub fn flush_denormal(v: f32) -> f32 {
    if !v.is_finite() || v.abs() < 1e-15 {
        0.0
    } else {
        v
    }
}

/// Rational soft limiter khusus total wet return sebelum dicampur ke dry:
/// transparan ≤ 0.45, plafon asimtotik 0.65 (~-3.7 dBFS) agar kombinasi 3 slot FX
/// tidak pernah membanjiri atau mendorong vokal kering masuk ke clipping.
#[inline]
pub fn soft_limit_wet(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= WET_RETURN_KNEE {
        return x;
    }
    let h = WET_RETURN_CEILING - WET_RETURN_KNEE;
    let d = a - WET_RETURN_KNEE;
    let y = (WET_RETURN_KNEE + h * d / (d + h)).min(WET_RETURN_CEILING);
    y.copysign(x)
}

/// OBS-style dual-threshold hysteresis soft noise gate (-42/-50 dBFS, Hold 180 ms, floor -12 dB).
#[derive(Debug, Clone, Copy)]
pub struct SoftNoiseGate {
    is_open: bool,
    hold_remaining: u32,
    hold_samples: u32,
    attack_step: f32,
    release_step: f32,
    env_decay: f32,
    env: f32,
    gain: f32,
}

impl SoftNoiseGate {
    pub fn new(sample_rate: u32, initial_enabled: bool) -> Self {
        let sr = (sample_rate.clamp(8000, 192_000)) as f32;
        let span = 1.0 - GATE_SOFT_FLOOR;
        Self {
            is_open: false,
            hold_remaining: 0,
            hold_samples: (GATE_HOLD_SEC * sr).round() as u32,
            attack_step: span / (GATE_ATTACK_SEC * sr).max(1.0),
            release_step: span / (GATE_RELEASE_SEC * sr).max(1.0),
            env_decay: (-1.0 / (GATE_ENV_RELEASE_SEC * sr).max(1.0)).exp(),
            env: 0.0,
            gain: if initial_enabled { GATE_SOFT_FLOOR } else { 1.0 },
        }
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    #[inline]
    pub fn gain(&self) -> f32 {
        self.gain
    }

    #[inline]
    pub fn process(&mut self, x: f32, enabled: bool) -> f32 {
        let x = if x.is_finite() { x } else { 0.0 };
        self.env = flush_denormal(x.abs().max(self.env * self.env_decay));
        if !enabled {
            self.is_open = false;
            self.hold_remaining = 0;
            self.gain = step_gain_ramp(self.gain, 1.0, self.attack_step);
            return flush_denormal(x * self.gain);
        }
        if self.is_open {
            if self.env >= GATE_CLOSE_THRESH {
                self.hold_remaining = self.hold_samples;
            } else if self.hold_remaining > 0 {
                self.hold_remaining -= 1;
            } else {
                self.is_open = false;
            }
        } else if self.env >= GATE_OPEN_THRESH {
            self.is_open = true;
            self.hold_remaining = self.hold_samples;
        }
        let (target, step) = if self.is_open {
            (1.0, self.attack_step)
        } else {
            (GATE_SOFT_FLOOR, self.release_step)
        };
        self.gain = step_gain_ramp(self.gain, target, step);
        flush_denormal(x * self.gain)
    }
}

/// 2-Pole Cytomic Trapezoidal State Variable Filter (TPT SVF) — bebas overshoot saat modulasi live.
#[derive(Debug, Clone, Copy)]
pub struct Svf2Pole {
    a1: f32,
    a2: f32,
    a3: f32,
    m0: f32,
    m1: f32,
    m2: f32,
    ic1eq: f32,
    ic2eq: f32,
}

impl Default for Svf2Pole {
    fn default() -> Self {
        Self {
            a1: 0.0,
            a2: 0.0,
            a3: 0.0,
            m0: 1.0,
            m1: 0.0,
            m2: 0.0,
            ic1eq: 0.0,
            ic2eq: 0.0,
        }
    }
}

impl Svf2Pole {
    pub fn set_bypass(&mut self) {
        self.a1 = 0.0;
        self.a2 = 0.0;
        self.a3 = 0.0;
        self.m0 = 1.0;
        self.m1 = 0.0;
        self.m2 = 0.0;
        self.ic1eq = 0.0;
        self.ic2eq = 0.0;
    }

    pub fn set_highpass(&mut self, sample_rate: f32, freq_hz: f32, q: f32) {
        let sr = sample_rate.clamp(8000.0, 192_000.0);
        let fc = freq_hz.clamp(20.0, 0.45 * sr);
        let g = (PI * fc / sr).tan();
        let k = 1.0 / q.max(0.1);
        self.a1 = 1.0 / (1.0 + g * (g + k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
        self.m0 = 1.0;
        self.m1 = -k;
        self.m2 = -1.0;
    }

    pub fn set_lowpass(&mut self, sample_rate: f32, freq_hz: f32, q: f32) {
        let sr = sample_rate.clamp(8000.0, 192_000.0);
        let fc = freq_hz.clamp(20.0, 0.45 * sr);
        let g = (PI * fc / sr).tan();
        let k = 1.0 / q.max(0.1);
        self.a1 = 1.0 / (1.0 + g * (g + k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
        self.m0 = 0.0;
        self.m1 = 0.0;
        self.m2 = 1.0;
    }

    pub fn set_low_shelf(&mut self, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        let sr = sample_rate.clamp(8000.0, 192_000.0);
        let fc = freq_hz.clamp(20.0, 0.45 * sr);
        let a = 10.0f32.powf(gain_db.clamp(EQ_MIN_DB, EQ_MAX_DB) / 40.0);
        let g = (PI * fc / sr).tan() / a.sqrt();
        let k = 1.0 / q.max(0.1);
        self.a1 = 1.0 / (1.0 + g * (g + k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
        self.m0 = 1.0;
        self.m1 = k * (a - 1.0);
        self.m2 = a * a - 1.0;
    }

    pub fn set_bell(&mut self, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        let sr = sample_rate.clamp(8000.0, 192_000.0);
        let fc = freq_hz.clamp(20.0, 0.45 * sr);
        let a = 10.0f32.powf(gain_db.clamp(EQ_MIN_DB, EQ_MAX_DB) / 40.0);
        let g = (PI * fc / sr).tan();
        let k = 1.0 / (q.max(0.1) * a);
        self.a1 = 1.0 / (1.0 + g * (g + k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
        self.m0 = 1.0;
        self.m1 = k * (a * a - 1.0);
        self.m2 = 0.0;
    }

    pub fn set_high_shelf(&mut self, sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) {
        let sr = sample_rate.clamp(8000.0, 192_000.0);
        let fc = freq_hz.clamp(20.0, 0.45 * sr);
        let a = 10.0f32.powf(gain_db.clamp(EQ_MIN_DB, EQ_MAX_DB) / 40.0);
        let g = (PI * fc / sr).tan() * a.sqrt();
        let k = 1.0 / q.max(0.1);
        self.a1 = 1.0 / (1.0 + g * (g + k));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
        self.m0 = a * a;
        self.m1 = k * (1.0 - a) * a;
        self.m2 = 1.0 - a * a;
    }

    #[inline]
    pub fn process(&mut self, v0: f32) -> f32 {
        let v0 = if v0.is_finite() { v0 } else { 0.0 };
        let v3 = v0 - self.ic2eq;
        let v1 = self.a1 * self.ic1eq + self.a2 * v3;
        let v2 = self.ic2eq + self.a2 * self.ic1eq + self.a3 * v3;
        self.ic1eq = flush_denormal(2.0 * v1 - self.ic1eq);
        self.ic2eq = flush_denormal(2.0 * v2 - self.ic2eq);
        flush_denormal(self.m0 * v0 + self.m1 * v1 + self.m2 * v2)
    }
}

/// Rantai Pre-FX Vokal (Fase 2A-1): HPF → Soft Noise Gate → 3-Band Cytomic TPT SVF EQ.
/// WHY: HPF dipasang SEBELUM Noise Gate agar sub-bass subwoofer & hentakan handling mic (< 85 Hz)
/// tidak memicu false-trigger pada detector gate, sementara 3-band EQ tetap setelah gate agar
/// boost EQ tidak menggeser ambang batas gate.
#[derive(Debug, Clone, Copy)]
pub struct VocalToneChain {
    sample_rate: f32,
    gate_enabled: bool,
    gate: SoftNoiseGate,
    hpf: Svf2Pole,
    low: Svf2Pole,
    mid: Svf2Pole,
    high: Svf2Pole,
}

impl VocalToneChain {
    pub fn new(sample_rate: u32, params: FxParams) -> Self {
        let sr = sample_rate.clamp(8000, 192_000);
        let mut chain = Self {
            sample_rate: sr as f32,
            gate_enabled: params.noise_gate_enabled,
            gate: SoftNoiseGate::new(sr, params.noise_gate_enabled),
            hpf: Svf2Pole::default(),
            low: Svf2Pole::default(),
            mid: Svf2Pole::default(),
            high: Svf2Pole::default(),
        };
        chain.update(params);
        chain
    }

    #[inline]
    pub fn gate_is_open(&self) -> bool {
        self.gate.is_open()
    }

    pub fn update(&mut self, params: FxParams) {
        self.gate_enabled = params.noise_gate_enabled;
        if params.hpf_enabled {
            self.hpf.set_highpass(self.sample_rate, params.hpf_hz as f32, FRAC_1_SQRT_2);
        } else {
            self.hpf.set_bypass();
        }
        self.low.set_low_shelf(self.sample_rate, EQ_LOW_HZ, FRAC_1_SQRT_2, params.eq_low_db);
        self.mid.set_bell(self.sample_rate, EQ_MID_HZ, EQ_MID_Q, params.eq_mid_db);
        self.high.set_high_shelf(self.sample_rate, EQ_HIGH_HZ, FRAC_1_SQRT_2, params.eq_high_db);
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let hpf_out = self.hpf.process(x);
        let gated = self.gate.process(hpf_out, self.gate_enabled);
        let s2 = self.low.process(gated);
        let s3 = self.mid.process(s2);
        self.high.process(s3)
    }
}

// ───────────────────────── Parallel FX Bus (Fase 2A-2) ─────────────────────────

/// Ring buffer delay line pre-allocated dengan panjang eksak (hemat RAM < 250 KB @ 48 kHz)
/// dan indexing modular tanpa panic/OOB.
#[derive(Debug, Clone)]
pub struct DelayLine {
    buf: Vec<f32>,
    write_idx: usize,
}

impl DelayLine {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0.0; capacity.max(2)],
            write_idx: 0,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.buf.len() * std::mem::size_of::<f32>()
    }

    #[inline]
    pub fn write(&mut self, x: f32) {
        self.buf[self.write_idx] = flush_denormal(x);
        self.write_idx += 1;
        if self.write_idx >= self.buf.len() {
            self.write_idx = 0;
        }
    }

    #[inline]
    pub fn read_tap(&self, delay: usize) -> f32 {
        let len = self.buf.len();
        let d = delay.min(len - 1);
        let idx = if self.write_idx >= d {
            self.write_idx - d
        } else {
            self.write_idx + len - d
        };
        self.buf[idx]
    }

    /// Linear fractional delay interpolation (anti-zipper saat delay time digeser live).
    #[inline]
    pub fn read_linear(&self, delay: f32) -> f32 {
        let max_d = (self.buf.len() - 2) as f32;
        let d = if delay.is_finite() {
            delay.clamp(0.0, max_d)
        } else {
            0.0
        };
        let i0 = d as usize;
        let frac = d - i0 as f32;
        let s0 = self.read_tap(i0);
        let s1 = self.read_tap(i0 + 1);
        s0 + frac * (s1 - s0)
    }
}

#[inline]
fn scale_dattorro(base: usize, sample_rate: u32) -> usize {
    ((base as u64 * sample_rate as u64) / 29_761).max(1) as usize
}

#[inline]
fn process_allpass(dl: &mut DelayLine, delay: usize, g: f32, x: f32) -> f32 {
    let delayed = dl.read_tap(delay);
    let v = flush_denormal(x - g * delayed);
    dl.write(v);
    flush_denormal(delayed + g * v)
}

/// Slot 1 — Dattorro Plate Reverb (unmodulated, Pre-Delay 20 ms, stereo taps L != R).
#[derive(Debug, Clone)]
pub struct DattorroPlate {
    predelay: DelayLine,
    predelay_tap: usize,
    in_ap1: DelayLine,
    in_ap2: DelayLine,
    in_ap3: DelayLine,
    in_ap4: DelayLine,
    in_taps: [usize; 4],
    ap_a1: DelayLine,
    dl_a1: DelayLine,
    ap_a2: DelayLine,
    dl_a2: DelayLine,
    ap_b1: DelayLine,
    dl_b1: DelayLine,
    ap_b2: DelayLine,
    dl_b2: DelayLine,
    tank_taps: [usize; 8],
    out_taps_l: [usize; 7],
    out_taps_r: [usize; 7],
    lp_a: f32,
    lp_b: f32,
    tank_a: f32,
    tank_b: f32,
}

impl DattorroPlate {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8000, 192_000);
        let s = |base: usize| scale_dattorro(base, sr);
        let pd = ((REVERB_PREDELAY_SEC * sr as f32).round() as usize).max(1);
        let in_taps = [s(142), s(107), s(379), s(277)];
        let tank_taps = [
            s(672), s(4453), s(1800), s(3720),
            s(908), s(4217), s(2656), s(3163),
        ];
        Self {
            predelay: DelayLine::new(pd + 1),
            predelay_tap: pd,
            in_ap1: DelayLine::new(in_taps[0] + 1),
            in_ap2: DelayLine::new(in_taps[1] + 1),
            in_ap3: DelayLine::new(in_taps[2] + 1),
            in_ap4: DelayLine::new(in_taps[3] + 1),
            in_taps,
            ap_a1: DelayLine::new(tank_taps[0] + 1),
            dl_a1: DelayLine::new(tank_taps[1] + 1),
            ap_a2: DelayLine::new(tank_taps[2] + 1),
            dl_a2: DelayLine::new(tank_taps[3] + 1),
            ap_b1: DelayLine::new(tank_taps[4] + 1),
            dl_b1: DelayLine::new(tank_taps[5] + 1),
            ap_b2: DelayLine::new(tank_taps[6] + 1),
            dl_b2: DelayLine::new(tank_taps[7] + 1),
            tank_taps,
            out_taps_l: [s(266), s(2974), s(1913), s(1996), s(1990), s(187), s(1066)],
            out_taps_r: [s(353), s(3627), s(1228), s(2673), s(2111), s(335), s(121)],
            lp_a: 0.0,
            lp_b: 0.0,
            tank_a: 0.0,
            tank_b: 0.0,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.predelay.memory_bytes()
            + self.in_ap1.memory_bytes()
            + self.in_ap2.memory_bytes()
            + self.in_ap3.memory_bytes()
            + self.in_ap4.memory_bytes()
            + self.ap_a1.memory_bytes()
            + self.dl_a1.memory_bytes()
            + self.ap_a2.memory_bytes()
            + self.dl_a2.memory_bytes()
            + self.ap_b1.memory_bytes()
            + self.dl_b1.memory_bytes()
            + self.ap_b2.memory_bytes()
            + self.dl_b2.memory_bytes()
    }

    #[inline]
    pub fn process(&mut self, x: f32, room: f32, damping: f32) -> (f32, f32) {
        let decay = room.clamp(0.2, 0.9) * 0.82;
        let damp = damping.clamp(0.1, 0.8);

        let d0 = self.predelay.read_tap(self.predelay_tap);
        self.predelay.write(x);
        let d1 = process_allpass(&mut self.in_ap1, self.in_taps[0], 0.75, d0);
        let d2 = process_allpass(&mut self.in_ap2, self.in_taps[1], 0.75, d1);
        let d3 = process_allpass(&mut self.in_ap3, self.in_taps[2], 0.625, d2);
        let diffused = process_allpass(&mut self.in_ap4, self.in_taps[3], 0.625, d3);

        // Tank branch A
        let ta1 = process_allpass(
            &mut self.ap_a1,
            self.tank_taps[0],
            -0.70,
            flush_denormal(diffused + decay * self.tank_b),
        );
        let da1 = self.dl_a1.read_tap(self.tank_taps[1]);
        self.dl_a1.write(ta1);
        self.lp_a = flush_denormal(self.lp_a * damp + da1 * (1.0 - damp));
        let ta2 = process_allpass(&mut self.ap_a2, self.tank_taps[2], 0.50, self.lp_a);
        self.tank_a = self.dl_a2.read_tap(self.tank_taps[3]);
        self.dl_a2.write(ta2);

        // Tank branch B
        let tb1 = process_allpass(
            &mut self.ap_b1,
            self.tank_taps[4],
            -0.70,
            flush_denormal(diffused + decay * self.tank_a),
        );
        let db1 = self.dl_b1.read_tap(self.tank_taps[5]);
        self.dl_b1.write(tb1);
        self.lp_b = flush_denormal(self.lp_b * damp + db1 * (1.0 - damp));
        let tb2 = process_allpass(&mut self.ap_b2, self.tank_taps[6], 0.50, self.lp_b);
        self.tank_b = self.dl_b2.read_tap(self.tank_taps[7]);
        self.dl_b2.write(tb2);

        let tl = &self.out_taps_l;
        let tr = &self.out_taps_r;
        let out_l = 0.21
            * (self.dl_b1.read_tap(tl[0])
                + self.dl_b1.read_tap(tl[1])
                - self.ap_b2.read_tap(tl[2])
                + self.dl_b2.read_tap(tl[3])
                - self.dl_a1.read_tap(tl[4])
                - self.ap_a2.read_tap(tl[5])
                - self.dl_a2.read_tap(tl[6]));
        let out_r = 0.21
            * (self.dl_a1.read_tap(tr[0])
                + self.dl_a1.read_tap(tr[1])
                - self.ap_a2.read_tap(tr[2])
                + self.dl_a2.read_tap(tr[3])
                - self.dl_b1.read_tap(tr[4])
                - self.ap_b2.read_tap(tr[5])
                - self.dl_b2.read_tap(tr[6]));
        (flush_denormal(out_l), flush_denormal(out_r))
    }
}

/// Slot 2 (Slapback Delay) & Slot 3 (Karaoke Echo) dengan linear fractional interpolation,
/// smoothing waktu delay (anti-zipper), dan opsional 1-pole LPF di jalur feedback.
#[derive(Debug, Clone)]
pub struct FractionalDelaySlot {
    line: DelayLine,
    sample_rate: f32,
    smoothed_samples: f32,
    time_smooth_alpha: f32,
    fb_lpf_coeff: Option<f32>,
    fb_lp_state: f32,
    max_feedback: f32,
}

impl FractionalDelaySlot {
    pub fn new(
        sample_rate: u32,
        max_ms: u32,
        initial_ms: u32,
        max_feedback: f32,
        fb_lpf_hz: Option<f32>,
    ) -> Self {
        let sr = sample_rate.clamp(8000, 192_000) as f32;
        let cap = ((max_ms as f32 * 0.001 * sr).ceil() as usize) + 4;
        let time_smooth_alpha = 1.0 - (-1.0 / (DELAY_TIME_SMOOTH_SEC * sr).max(1.0)).exp();
        let fb_lpf_coeff = fb_lpf_hz.map(|hz| {
            let fc = hz.clamp(200.0, 0.45 * sr);
            1.0 - (-2.0 * PI * fc / sr).exp()
        });
        Self {
            line: DelayLine::new(cap),
            sample_rate: sr,
            smoothed_samples: (initial_ms as f32 * 0.001 * sr).clamp(1.0, (cap - 2) as f32),
            time_smooth_alpha,
            fb_lpf_coeff,
            fb_lp_state: 0.0,
            max_feedback: max_feedback.clamp(0.0, ECHO_FEEDBACK_MAX),
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.line.memory_bytes()
    }

    #[inline]
    pub fn process(&mut self, x: f32, target_ms: u32, feedback: f32) -> f32 {
        let target_samples = target_ms as f32 * 0.001 * self.sample_rate;
        self.smoothed_samples += self.time_smooth_alpha * (target_samples - self.smoothed_samples);
        let delayed = self.line.read_linear(self.smoothed_samples);
        let fb_signal = if let Some(coeff) = self.fb_lpf_coeff {
            self.fb_lp_state = flush_denormal(self.fb_lp_state + coeff * (delayed - self.fb_lp_state));
            self.fb_lp_state
        } else {
            delayed
        };
        let fb = if feedback.is_finite() {
            feedback.clamp(0.0, self.max_feedback)
        } else {
            0.0
        };
        self.line.write(flush_denormal(x + fb_signal * fb));
        flush_denormal(delayed)
    }
}

/// Sidechain Auto-Ducking (-4 dB saat lirik aktif, mekar kembali saat jeda).
#[derive(Debug, Clone, Copy)]
pub struct SidechainDucker {
    env: f32,
    gain: f32,
    env_attack: f32,
    env_release: f32,
    gain_attack_step: f32,
    gain_release_step: f32,
}

impl SidechainDucker {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.clamp(8000, 192_000) as f32;
        let span = 1.0 - DUCK_FLOOR;
        Self {
            env: 0.0,
            gain: 1.0,
            env_attack: (-1.0 / (DUCK_ENV_ATTACK_SEC * sr).max(1.0)).exp(),
            env_release: (-1.0 / (DUCK_ENV_RELEASE_SEC * sr).max(1.0)).exp(),
            gain_attack_step: span / (DUCK_ATTACK_SEC * sr).max(1.0),
            gain_release_step: span / (DUCK_RELEASE_SEC * sr).max(1.0),
        }
    }

    #[inline]
    pub fn gain(&self) -> f32 {
        self.gain
    }

    #[inline]
    pub fn process(&mut self, dry: f32, enabled: bool) -> f32 {
        let a = if dry.is_finite() { dry.abs() } else { 0.0 };
        let coeff = if a > self.env {
            self.env_attack
        } else {
            self.env_release
        };
        self.env = flush_denormal(a + coeff * (self.env - a));
        let (target, step) = if enabled && self.env >= DUCK_THRESH {
            (DUCK_FLOOR, self.gain_attack_step)
        } else {
            (1.0, self.gain_release_step)
        };
        self.gain = step_gain_ramp(self.gain, target, step);
        self.gain
    }
}

/// Parallel FX Bus lengkap (Fase 2A-2):
/// Anti-Ghost Mute Gate → Abbey Road Filter → Parallel Slots (Reverb/Delay/Echo)
/// → Sidechain Auto-Ducking → Graceful MC Bypass (50 ms) → Mixxx Dry+Wet Additive Send.
#[derive(Debug, Clone)]
pub struct VocalFxBus {
    params: FxParams,
    abbey_hpf: Svf2Pole,
    abbey_lpf: Svf2Pole,
    reverb: DattorroPlate,
    slapback: FractionalDelaySlot,
    echo: FractionalDelaySlot,
    ducker: SidechainDucker,
    mute_send_gain: f32,
    mute_send_step: f32,
    bypass_gain: f32,
    bypass_step: f32,
    reverb_wet_cur: f32,
    delay_wet_cur: f32,
    echo_wet_cur: f32,
}

impl VocalFxBus {
    pub fn new(sample_rate: u32, params: FxParams, initial_mute: bool) -> Self {
        let sr = sample_rate.clamp(8000, 192_000);
        let sr_f = sr as f32;
        let mut abbey_hpf = Svf2Pole::default();
        let mut abbey_lpf = Svf2Pole::default();
        abbey_hpf.set_highpass(sr_f, ABBEY_HPF_HZ, FRAC_1_SQRT_2);
        abbey_lpf.set_lowpass(sr_f, ABBEY_LPF_HZ, FRAC_1_SQRT_2);
        Self {
            params,
            abbey_hpf,
            abbey_lpf,
            reverb: DattorroPlate::new(sr),
            slapback: FractionalDelaySlot::new(sr, 165, params.delay_time_ms, 0.15, None),
            echo: FractionalDelaySlot::new(
                sr,
                355,
                params.echo_time_ms,
                ECHO_FEEDBACK_MAX,
                Some(ECHO_FEEDBACK_LPF_HZ),
            ),
            ducker: SidechainDucker::new(sr),
            mute_send_gain: if initial_mute { 0.0 } else { 1.0 },
            mute_send_step: 1.0 / (RAMP_SECONDS * sr_f).max(1.0),
            bypass_gain: if params.fx_bypass { 0.0 } else { 1.0 },
            bypass_step: 1.0 / (BYPASS_RAMP_SEC * sr_f).max(1.0),
            reverb_wet_cur: params.reverb_wet,
            delay_wet_cur: params.delay_wet,
            echo_wet_cur: params.echo_wet,
        }
    }

    pub fn update(&mut self, params: FxParams) {
        self.params = params;
    }

    pub fn memory_bytes(&self) -> usize {
        self.reverb.memory_bytes() + self.slapback.memory_bytes() + self.echo.memory_bytes()
    }

    #[inline]
    pub fn ducker_gain(&self) -> f32 {
        self.ducker.gain()
    }

    #[inline]
    pub fn bypass_gain(&self) -> f32 {
        self.bypass_gain
    }

    #[inline]
    pub fn reverb_wet_cur(&self) -> f32 {
        self.reverb_wet_cur
    }

    /// Memproses 1 sample mono `eq_out` menjadi pasangan stereo `(Dry + Wet_L, Dry + Wet_R)`.
    #[inline]
    pub fn process(&mut self, eq_out: f32, vocal_mute: bool) -> (f32, f32) {
        let dry = if eq_out.is_finite() { eq_out } else { 0.0 };
        let mute_target = if vocal_mute { 0.0 } else { 1.0 };
        self.mute_send_gain = step_gain_ramp(self.mute_send_gain, mute_target, self.mute_send_step);
        let bypass_target = if self.params.fx_bypass { 0.0 } else { 1.0 };
        self.bypass_gain = step_gain_ramp(self.bypass_gain, bypass_target, self.bypass_step);
        self.reverb_wet_cur =
            step_gain_ramp(self.reverb_wet_cur, self.params.reverb_wet, self.mute_send_step);
        self.delay_wet_cur =
            step_gain_ramp(self.delay_wet_cur, self.params.delay_wet, self.mute_send_step);
        self.echo_wet_cur =
            step_gain_ramp(self.echo_wet_cur, self.params.echo_wet, self.mute_send_step);

        // Anti-Ghost Mute Gate + Graceful MC Bypass cut on FX send.
        let fx_in = flush_denormal(dry * self.mute_send_gain * self.bypass_gain);
        let wet_band = self.abbey_lpf.process(self.abbey_hpf.process(fx_in));

        let (rev_l, rev_r) = self
            .reverb
            .process(wet_band, self.params.reverb_room, self.params.reverb_damping);
        let slap = self
            .slapback
            .process(wet_band, self.params.delay_time_ms, self.params.delay_feedback);
        let echo = self
            .echo
            .process(wet_band, self.params.echo_time_ms, self.params.echo_feedback);

        let wet_l_raw = rev_l * self.reverb_wet_cur
            + slap * self.delay_wet_cur
            + echo * self.echo_wet_cur;
        let wet_r_raw = rev_r * self.reverb_wet_cur
            + slap * self.delay_wet_cur
            + echo * self.echo_wet_cur;

        let duck = self.ducker.process(dry, self.params.auto_duck_enabled);
        let wet_scale = duck * self.bypass_gain;
        let wet_l = soft_limit_wet(wet_l_raw * wet_scale);
        let wet_r = soft_limit_wet(wet_r_raw * wet_scale);
        let out_l = flush_denormal(dry + wet_l);
        let out_r = flush_denormal(dry + wet_r);
        (out_l, out_r)
    }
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FxParams {
    pub fx_bypass: bool,
    pub auto_duck_enabled: bool,
    pub noise_gate_enabled: bool,
    pub hpf_enabled: bool,
    pub hpf_hz: u32,
    pub eq_low_db: f32,
    pub eq_mid_db: f32,
    pub eq_high_db: f32,
    pub reverb_wet: f32,
    pub reverb_room: f32,
    pub reverb_damping: f32,
    pub delay_wet: f32,
    pub delay_time_ms: u32,
    pub delay_feedback: f32,
    pub echo_wet: f32,
    pub echo_time_ms: u32,
    pub echo_feedback: f32,
}

impl Default for FxParams {
    fn default() -> Self {
        VocalFxConfig::default().to_params()
    }
}

#[derive(Debug)]
pub struct AudioControl {
    target_gain_bits: AtomicU32,
    vocal_mute: AtomicBool,
    /// Serializes control-plane writers (HTTP, Tauri `set_vocal_fx`, `save_audio_config`)
    /// so `fx_version` seqlock odd/even invariant can never be broken by concurrent writers.
    /// NEVER touched by the real-time audio callback (lock-free `try_load_fx_params`).
    fx_write_lock: std::sync::Mutex<()>,
    fx_version: AtomicU64,
    fx_bypass: AtomicBool,
    auto_duck_enabled: AtomicBool,
    noise_gate_enabled: AtomicBool,
    hpf_enabled: AtomicBool,
    hpf_hz: AtomicU32,
    eq_low_db_bits: AtomicU32,
    eq_mid_db_bits: AtomicU32,
    eq_high_db_bits: AtomicU32,
    reverb_wet_bits: AtomicU32,
    reverb_room_bits: AtomicU32,
    reverb_damping_bits: AtomicU32,
    delay_wet_bits: AtomicU32,
    delay_time_ms: AtomicU32,
    delay_feedback_bits: AtomicU32,
    echo_wet_bits: AtomicU32,
    echo_time_ms: AtomicU32,
    echo_feedback_bits: AtomicU32,
}

impl AudioControl {
    pub fn new(gain: f32, mute: bool) -> Self {
        Self::new_with_fx(gain, mute, &VocalFxConfig::default())
    }

    pub fn new_with_fx(gain: f32, mute: bool, fx: &VocalFxConfig) -> Self {
        let p = fx.to_params();
        let c = Self {
            target_gain_bits: AtomicU32::new(1.0f32.to_bits()),
            vocal_mute: AtomicBool::new(mute),
            fx_write_lock: std::sync::Mutex::new(()),
            fx_version: AtomicU64::new(2),
            fx_bypass: AtomicBool::new(p.fx_bypass),
            auto_duck_enabled: AtomicBool::new(p.auto_duck_enabled),
            noise_gate_enabled: AtomicBool::new(p.noise_gate_enabled),
            hpf_enabled: AtomicBool::new(p.hpf_enabled),
            hpf_hz: AtomicU32::new(p.hpf_hz),
            eq_low_db_bits: AtomicU32::new(p.eq_low_db.to_bits()),
            eq_mid_db_bits: AtomicU32::new(p.eq_mid_db.to_bits()),
            eq_high_db_bits: AtomicU32::new(p.eq_high_db.to_bits()),
            reverb_wet_bits: AtomicU32::new(p.reverb_wet.to_bits()),
            reverb_room_bits: AtomicU32::new(p.reverb_room.to_bits()),
            reverb_damping_bits: AtomicU32::new(p.reverb_damping.to_bits()),
            delay_wet_bits: AtomicU32::new(p.delay_wet.to_bits()),
            delay_time_ms: AtomicU32::new(p.delay_time_ms),
            delay_feedback_bits: AtomicU32::new(p.delay_feedback.to_bits()),
            echo_wet_bits: AtomicU32::new(p.echo_wet.to_bits()),
            echo_time_ms: AtomicU32::new(p.echo_time_ms),
            echo_feedback_bits: AtomicU32::new(p.echo_feedback.to_bits()),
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

    /// Perbarui seluruh field FX memakai seqlock dengan internal `fx_write_lock`
    /// (versi ganjil = tulis berlangsung, genap = snapshot konsisten).
    /// WHY: penulis bisa datang dari HTTP maupun Tauri secara bersamaan; `fx_write_lock`
    /// menjamin single-writer invariant di control-plane, sementara audio callback tetap
    /// 100% lock-free & non-blocking via `try_load_fx_params` (tidak pernah sentuh mutex).
    pub fn apply_fx(&self, fx: &VocalFxConfig) {
        let p = fx.to_params();
        let _write_guard = self
            .fx_write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.fx_version.fetch_add(1, Release);
        self.fx_bypass.store(p.fx_bypass, Relaxed);
        self.auto_duck_enabled.store(p.auto_duck_enabled, Relaxed);
        self.noise_gate_enabled.store(p.noise_gate_enabled, Relaxed);
        self.hpf_enabled.store(p.hpf_enabled, Relaxed);
        self.hpf_hz.store(p.hpf_hz, Relaxed);
        self.eq_low_db_bits.store(p.eq_low_db.to_bits(), Relaxed);
        self.eq_mid_db_bits.store(p.eq_mid_db.to_bits(), Relaxed);
        self.eq_high_db_bits.store(p.eq_high_db.to_bits(), Relaxed);
        self.reverb_wet_bits.store(p.reverb_wet.to_bits(), Relaxed);
        self.reverb_room_bits.store(p.reverb_room.to_bits(), Relaxed);
        self.reverb_damping_bits.store(p.reverb_damping.to_bits(), Relaxed);
        self.delay_wet_bits.store(p.delay_wet.to_bits(), Relaxed);
        self.delay_time_ms.store(p.delay_time_ms, Relaxed);
        self.delay_feedback_bits.store(p.delay_feedback.to_bits(), Relaxed);
        self.echo_wet_bits.store(p.echo_wet.to_bits(), Relaxed);
        self.echo_time_ms.store(p.echo_time_ms, Relaxed);
        self.echo_feedback_bits.store(p.echo_feedback.to_bits(), Relaxed);
        self.fx_version.fetch_add(1, Release);
    }

    #[inline]
    pub fn fx_version(&self) -> u64 {
        self.fx_version.load(Acquire)
    }

    #[inline]
    fn load_fx_fields_relaxed(&self) -> FxParams {
        FxParams {
            fx_bypass: self.fx_bypass.load(Relaxed),
            auto_duck_enabled: self.auto_duck_enabled.load(Relaxed),
            noise_gate_enabled: self.noise_gate_enabled.load(Relaxed),
            hpf_enabled: self.hpf_enabled.load(Relaxed),
            hpf_hz: self.hpf_hz.load(Relaxed),
            eq_low_db: f32::from_bits(self.eq_low_db_bits.load(Relaxed)),
            eq_mid_db: f32::from_bits(self.eq_mid_db_bits.load(Relaxed)),
            eq_high_db: f32::from_bits(self.eq_high_db_bits.load(Relaxed)),
            reverb_wet: f32::from_bits(self.reverb_wet_bits.load(Relaxed)),
            reverb_room: f32::from_bits(self.reverb_room_bits.load(Relaxed)),
            reverb_damping: f32::from_bits(self.reverb_damping_bits.load(Relaxed)),
            delay_wet: f32::from_bits(self.delay_wet_bits.load(Relaxed)),
            delay_time_ms: self.delay_time_ms.load(Relaxed),
            delay_feedback: f32::from_bits(self.delay_feedback_bits.load(Relaxed)),
            echo_wet: f32::from_bits(self.echo_wet_bits.load(Relaxed)),
            echo_time_ms: self.echo_time_ms.load(Relaxed),
            echo_feedback: f32::from_bits(self.echo_feedback_bits.load(Relaxed)),
        }
    }

    /// Pembacaan seqlock non-blocking untuk audio callback: return `None` jika writer
    /// sedang menulis agar callback melewati 1 blok tanpa torn snapshot maupun spin-wait.
    #[inline]
    pub fn try_load_fx_params(&self) -> Option<(u64, FxParams)> {
        let v1 = self.fx_version.load(Acquire);
        if (v1 & 1) != 0 {
            return None;
        }
        let params = self.load_fx_fields_relaxed();
        fence(Acquire);
        let v2 = self.fx_version.load(Relaxed);
        if v1 == v2 {
            Some((v1, params))
        } else {
            None
        }
    }

    #[inline]
    pub fn load_fx_params(&self) -> FxParams {
        for _ in 0..8 {
            if let Some((_, p)) = self.try_load_fx_params() {
                return p;
            }
        }
        self.load_fx_fields_relaxed()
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
    let initial_mute = ctl.mute();
    let mut gain = if initial_mute { 0.0 } else { ctl.gain() };
    let mut last = 0.0f32;
    let mut drift = DriftController::default();
    let (mut fx_ver, initial_fx) = ctl
        .try_load_fx_params()
        .unwrap_or_else(|| (ctl.fx_version(), ctl.load_fx_params()));
    let mut tone = VocalToneChain::new(sample_rate, initial_fx);
    let mut fx_bus = VocalFxBus::new(sample_rate, initial_fx, initial_mute);
    move |data: &mut [T], _| {
        mmcss_register_once();
        let cur_fx_ver = ctl.fx_version();
        if cur_fx_ver != fx_ver {
            if let Some((v, next_fx)) = ctl.try_load_fx_params() {
                fx_ver = v;
                tone.update(next_fx);
                fx_bus.update(next_fx);
            }
        }
        let buffer = data.len() / ch;
        tel.actual_buffer_size.store(buffer as u32, Relaxed);
        let vocal_mute = ctl.mute();
        let target = if vocal_mute { 0.0 } else { ctl.gain() };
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
            let shaped = tone.process(x);
            let (out_l, out_r) = fx_bus.process(shaped, vocal_mute);
            gain = step_gain_ramp(gain, target, max_step);
            let y_l = soft_clip_vocal(out_l * gain);
            let y_r = soft_clip_vocal(out_r * gain);
            let silent: T = T::from_sample(0.0f32);
            if ch == 1 {
                let y_m = soft_clip_vocal(0.5 * (out_l + out_r) * gain);
                peak = peak.max(y_m.abs());
                frame[0] = T::from_sample(y_m);
            } else {
                peak = peak.max(y_l.abs().max(y_r.abs()));
                let out_l_t: T = T::from_sample(y_l);
                let out_r_t: T = T::from_sample(y_r);
                for (i, s) in frame.iter_mut().enumerate() {
                    *s = match i {
                        0 => out_l_t,
                        1 => out_r_t,
                        _ => silent,
                    };
                }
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
        // WHY: hanya RealtimeDenied yang non-fatal; DeviceChanged (termasuk USB hot-unplug /
        // perubahan konfigurasi WASAPI) memicu reconnect agar status tidak macet "running".
        if !matches!(e.kind(), cpal::ErrorKind::RealtimeDenied) {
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
    // WHY: form Audio I/O (Settings Center) tidak membawa field FX; jangan menimpa preset/EQ live.
    if incoming.fx == VocalFxConfig::default() && prev.fx != VocalFxConfig::default() {
        incoming.fx = prev.fx.clone();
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
        let control = Arc::new(AudioControl::new_with_fx(cfg.vocal_gain, cfg.vocal_mute, &cfg.fx));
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
        let control = Arc::new(AudioControl::new_with_fx(cfg.vocal_gain, cfg.vocal_mute, &cfg.fx));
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

    #[test]
    fn fx_config_backward_compat_and_sanitize() {
        // Legacy v2.8.0 audio.json tanpa field "fx" harus memakai default Studio + Noise Gate OFF.
        let legacy = r#"{"sample_rate":48000,"buffer_size":256,"vocal_gain":1.1,"vocal_mute":false}"#;
        let mut cfg: AudioConfig = serde_json::from_str(legacy).unwrap();
        cfg.sanitize();
        assert_eq!(cfg.fx.preset, "studio");
        assert!(!cfg.fx.noise_gate_enabled);
        assert!(cfg.fx.auto_duck_enabled);
        assert!(cfg.fx.hpf_enabled);
        assert_eq!(cfg.fx.hpf_hz, 85);

        // Nilai non-finite, out-of-range, dan preset asing harus dibersihkan.
        let mut bad = VocalFxConfig {
            preset: "INVALID".into(),
            hpf_hz: 500,
            eq_low_db: -50.0,
            eq_mid_db: 20.0,
            eq_high_db: f32::NAN,
            reverb_wet: 2.0,
            reverb_room: f32::INFINITY,
            reverb_damping: -1.0,
            delay_wet: 1.0,
            delay_time_ms: 10,
            delay_feedback: 0.9,
            echo_wet: -0.5,
            echo_time_ms: 999,
            echo_feedback: 0.95,
            ..Default::default()
        };
        bad.sanitize();
        assert_eq!(bad.preset, "custom");
        assert_eq!(bad.hpf_hz, 140);
        assert_eq!(bad.eq_low_db, EQ_MIN_DB);
        assert_eq!(bad.eq_mid_db, EQ_MAX_DB);
        assert_eq!(bad.eq_high_db, 0.0);
        assert_eq!(bad.reverb_wet, REVERB_WET_MAX);
        assert_eq!(bad.reverb_room, 0.55);
        assert_eq!(bad.reverb_damping, 0.1);
        assert_eq!(bad.delay_wet, DELAY_WET_MAX);
        assert_eq!(bad.delay_time_ms, 80);
        assert_eq!(bad.delay_feedback, 0.15);
        assert_eq!(bad.echo_wet, 0.0);
        assert_eq!(bad.echo_time_ms, 350);
        assert_eq!(bad.echo_feedback, ECHO_FEEDBACK_MAX);
    }

    #[test]
    fn fx_presets_match_prd_and_preserve_gate() {
        let mut fx = VocalFxConfig {
            noise_gate_enabled: true,
            ..Default::default()
        };
        assert!(fx.apply_preset("mc"));
        assert_eq!(fx.preset, "mc");
        assert!(fx.fx_bypass);
        assert!(!fx.auto_duck_enabled);
        assert_eq!(fx.hpf_hz, 100);
        assert_eq!((fx.eq_low_db, fx.eq_mid_db, fx.eq_high_db), (-1.0, 1.5, 0.0));
        assert_eq!((fx.reverb_wet, fx.delay_wet, fx.echo_wet), (0.0, 0.0, 0.0));
        // Pilihan user untuk noise gate tetap dipertahankan.
        assert!(fx.noise_gate_enabled);

        assert!(fx.apply_preset("hall"));
        assert_eq!((fx.reverb_wet, fx.echo_wet, fx.echo_time_ms), (0.34, 0.18, 250));
        assert_eq!(fx.echo_feedback, 0.30);

        assert!(fx.apply_preset("warm"));
        assert_eq!(fx.hpf_hz, 80);
        assert_eq!((fx.eq_low_db, fx.eq_mid_db, fx.eq_high_db), (2.5, -1.5, -1.0));
        assert_eq!((fx.reverb_wet, fx.delay_wet, fx.echo_wet), (0.25, 0.10, 0.06));

        assert!(!fx.apply_preset("concert"));
        assert!(VocalFxConfig::from_preset("unknown").is_none());
        assert!(VocalFxConfig::from_preset("studio").is_some());
    }

    #[test]
    fn audio_control_seqlock_fx_sync_increments_even_version() {
        let ctl = AudioControl::new(1.0, false);
        let v0 = ctl.fx_version();
        assert_eq!(v0 & 1, 0, "seqlock version must start even");
        let mut fx = VocalFxConfig::from_preset("hall").unwrap();
        fx.noise_gate_enabled = true;
        fx.echo_feedback = 0.99; // harus di-clamp ke 0.45 saat apply_fx
        ctl.apply_fx(&fx);
        assert_eq!(ctl.fx_version(), v0 + 2);
        let (ver, p) = ctl.try_load_fx_params().expect("seqlock snapshot must be readable");
        assert_eq!(ver, v0 + 2);
        assert!(p.noise_gate_enabled);
        assert_eq!(p.reverb_wet, 0.34);
        assert_eq!(p.echo_feedback, ECHO_FEEDBACK_MAX);
    }

    #[test]
    fn audio_control_seqlock_concurrent_writers_preserve_even_version_and_consistency() {
        let ctl = Arc::new(AudioControl::new(1.0, false));
        let v0 = ctl.fx_version();
        let fx_hall = VocalFxConfig::from_preset("hall").unwrap();
        let fx_warm = VocalFxConfig::from_preset("warm").unwrap();

        let c1 = ctl.clone();
        let c2 = ctl.clone();
        let t1 = std::thread::spawn(move || {
            for _ in 0..200 {
                c1.apply_fx(&fx_hall);
            }
        });
        let t2 = std::thread::spawn(move || {
            for _ in 0..200 {
                c2.apply_fx(&fx_warm);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();

        assert_eq!(ctl.fx_version(), v0 + 800, "each writer call must advance seqlock by +2");
        assert_eq!(ctl.fx_version() & 1, 0, "seqlock version must end even");
        let (_, p) = ctl.try_load_fx_params().expect("final snapshot must be consistent");
        // Final snapshot must match either hall or warm cleanly (never a torn mix).
        let is_hall = (p.reverb_wet - 0.34).abs() < 1e-5 && p.echo_time_ms == 250;
        let is_warm = (p.reverb_wet - 0.25).abs() < 1e-5 && p.echo_time_ms == 210;
        assert!(is_hall || is_warm, "torn snapshot detected: {p:?}");
    }

    #[test]
    fn soft_noise_gate_default_off_bypass_and_hysteresis_no_chatter() {
        let sr = 48_000u32;
        let mut gate = SoftNoiseGate::new(sr, false);

        // Default OFF: harus passthrough 1:1 (gain 1.0) tanpa meredam sinyal pelan.
        for _ in 0..256 {
            let y = gate.process(0.001, false);
            assert!((y - 0.001).abs() < 1e-6);
            assert_eq!(gate.gain(), 1.0);
        }

        // ON dengan bocoran ruangan -46 dBFS (0.005, di antara close -50 dBFS & open -42 dBFS):
        // Gate mulai tertutup dan tidak boleh chattering terbuka.
        for _ in 0..10_000 {
            let _ = gate.process(0.005, true);
            assert!(!gate.is_open(), "gate must not chatter open in hysteresis band");
        }
        assert!((gate.gain() - GATE_SOFT_FLOOR).abs() < 1e-3, "gain={}", gate.gain());

        // Sinyal vokal keras (-20 dBFS = 0.1) membuka gate ke unity (1.0).
        for _ in 0..500 {
            let _ = gate.process(0.1, true);
        }
        assert!(gate.is_open());
        assert!((gate.gain() - 1.0).abs() < 1e-3, "gain={}", gate.gain());

        // Saat senyap tiba-tiba, hold 180 ms (8640 sample @ 48 kHz) menjaga gate tetap terbuka.
        for _ in 0..4000 {
            let _ = gate.process(0.0, true);
        }
        assert!(gate.is_open(), "gate should stay open during 180 ms hold");

        // Setelah melewati hold + release (>300 ms), gate turun lembut ke soft floor -12 dB (0.25), bukan 0.0.
        for _ in 0..16_000 {
            let _ = gate.process(0.0, true);
        }
        assert!(!gate.is_open());
        assert!((gate.gain() - GATE_SOFT_FLOOR).abs() < 1e-3, "floor={}", gate.gain());

        // Saat diinisialisasi dalam kondisi ON, gain langsung mulai di GATE_SOFT_FLOOR (bukan 1.0).
        let gate_on = SoftNoiseGate::new(sr, true);
        assert_eq!(gate_on.gain(), GATE_SOFT_FLOOR);
    }

    #[test]
    fn hpf_before_noise_gate_rejects_sub_bass_false_trigger() {
        let mut fx = VocalFxConfig::from_preset("studio").unwrap();
        fx.hpf_enabled = true;
        fx.hpf_hz = 85;
        fx.noise_gate_enabled = true;
        let mut chain = VocalToneChain::new(48_000, fx.to_params());

        // Sub-bass 35 Hz @ 0.018 (~-35 dBFS, di atas ambang open gate -42 dBFS = 0.00794):
        // Karena HPF 85 Hz dipasang sebelum Noise Gate, rumble diredam >15 dB sehingga gate tetap tertutup.
        for i in 0..6000 {
            let x = 0.018 * (2.0 * PI * 35.0 * i as f32 / 48_000.0).sin();
            let _ = chain.process(x);
            if i > 1000 {
                assert!(!chain.gate_is_open(), "sub-bass 35 Hz falsely opened gate at i={i}");
            }
        }
    }

    #[test]
    fn cytomic_svf_frequency_response_and_step_modulation_stable() {
        let sr = 48_000.0f32;
        let measure_db = |filt: &mut Svf2Pole, freq: f32| -> f32 {
            filt.ic1eq = 0.0;
            filt.ic2eq = 0.0;
            let mut peak = 0.0f32;
            for i in 0..4800 {
                let x = (2.0 * PI * freq * i as f32 / sr).sin();
                let y = filt.process(x);
                if i >= 2400 {
                    peak = peak.max(y.abs());
                }
            }
            20.0 * peak.max(1e-12).log10()
        };

        let mut f = Svf2Pole::default();
        f.set_highpass(sr, 85.0, FRAC_1_SQRT_2);
        assert!(measure_db(&mut f, 30.0) < -15.0);
        assert!(measure_db(&mut f, 1000.0).abs() < 0.2);

        f.set_bell(sr, EQ_MID_HZ, EQ_MID_Q, 6.0);
        assert!((measure_db(&mut f, EQ_MID_HZ) - 6.0).abs() < 0.3);
        assert!(measure_db(&mut f, 200.0).abs() < 0.3);

        // Step modulation ekstrem (-9 dB <-> +6 dB tiap 64 sample selama 10.000 sample):
        // Cytomic TPT SVF wajib stabil, finite, tanpa overshoot/blow-up.
        f.ic1eq = 0.0;
        f.ic2eq = 0.0;
        let mut max_y = 0.0f32;
        for i in 0..10_000 {
            if i % 64 == 0 {
                let db = if (i / 64) % 2 == 0 { EQ_MAX_DB } else { EQ_MIN_DB };
                f.set_bell(sr, EQ_MID_HZ, EQ_MID_Q, db);
            }
            let x = 0.5 * (2.0 * PI * EQ_MID_HZ * i as f32 / sr).sin();
            let y = f.process(x);
            assert!(y.is_finite(), "non-finite at i={i}");
            max_y = max_y.max(y.abs());
        }
        assert!(max_y <= 1.2, "unexpected SVF overshoot max_y={max_y}");
    }

    #[test]
    fn vocal_tone_chain_10k_samples_stable_and_clipped() {
        let mut fx = VocalFxConfig::from_preset("hall").unwrap();
        fx.eq_low_db = EQ_MAX_DB;
        fx.eq_mid_db = EQ_MAX_DB;
        fx.eq_high_db = EQ_MAX_DB;
        fx.noise_gate_enabled = true;
        let mut chain = VocalToneChain::new(48_000, fx.to_params());

        for i in 0..10_000 {
            let x = if i == 500 {
                f32::NAN
            } else if i == 501 {
                f32::INFINITY
            } else {
                0.8 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin()
            };
            let shaped = chain.process(x);
            assert!(shaped.is_finite(), "shaped non-finite at i={i}");
            let out = soft_clip_vocal(shaped * MAX_GAIN);
            assert!(out.is_finite());
            assert!(out.abs() <= CLIP_THRESHOLD, "clip exceeded at i={i}: {out}");
        }
    }

    #[test]
    fn err_callback_triggers_on_device_changed_but_ignores_realtime_denied() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut cb = err_callback(flag.clone());
        cb(cpal::Error::new(cpal::ErrorKind::RealtimeDenied));
        assert!(!flag.load(Relaxed));
        cb(cpal::Error::new(cpal::ErrorKind::DeviceChanged));
        assert!(flag.load(Relaxed));
    }

    #[test]
    fn fx_bus_sample_rate_scaling_and_ram_budget() {
        let params = VocalFxConfig::from_preset("hall").unwrap().to_params();
        for sr in [44_100u32, 48_000, 96_000] {
            let mut bus = VocalFxBus::new(sr, params, false);
            if sr <= 48_000 {
                assert!(
                    bus.memory_bytes() < 250 * 1024,
                    "SR={sr} exceeded 250 KB budget: {} bytes",
                    bus.memory_bytes()
                );
            } else {
                assert!(
                    bus.memory_bytes() < 512 * 1024,
                    "SR={sr} exceeded 512 KB 2x-scaled ceiling: {} bytes",
                    bus.memory_bytes()
                );
            }
            for i in 0..2048 {
                let x = if i == 0 { 0.8 } else { 0.0 };
                let (l, r) = bus.process(x, false);
                assert!(l.is_finite() && r.is_finite(), "non-finite at sr={sr} i={i}");
            }
        }
    }

    #[test]
    fn fx_bus_10k_samples_full_chain_stable_and_clipped() {
        let mut fx = VocalFxConfig::from_preset("hall").unwrap();
        fx.noise_gate_enabled = true;
        fx.eq_low_db = EQ_MAX_DB;
        fx.eq_mid_db = EQ_MAX_DB;
        fx.eq_high_db = EQ_MAX_DB;
        fx.reverb_wet = REVERB_WET_MAX;
        fx.delay_wet = DELAY_WET_MAX;
        fx.echo_wet = ECHO_WET_MAX;
        fx.echo_feedback = ECHO_FEEDBACK_MAX;
        let params = fx.to_params();
        let mut tone = VocalToneChain::new(48_000, params);
        let mut bus = VocalFxBus::new(48_000, params, false);

        for i in 0..10_000 {
            let x = if i == 1000 {
                f32::NAN
            } else if i == 1001 {
                f32::NEG_INFINITY
            } else {
                0.7 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin()
            };
            let shaped = tone.process(x);
            let (out_l, out_r) = bus.process(shaped, false);
            assert!(out_l.is_finite() && out_r.is_finite(), "non-finite at i={i}");
            // Wet return sebelum campur ke dry harus tetap dibatasi <= WET_RETURN_CEILING.
            assert!((out_l - shaped).abs() <= WET_RETURN_CEILING + 1e-5);
            assert!((out_r - shaped).abs() <= WET_RETURN_CEILING + 1e-5);
            let yl = soft_clip_vocal(out_l * MAX_GAIN);
            let yr = soft_clip_vocal(out_r * MAX_GAIN);
            assert!(yl.abs() <= CLIP_THRESHOLD && yr.abs() <= CLIP_THRESHOLD);
        }
    }

    #[test]
    fn dattorro_plate_reverb_stereo_decorrelation_l_neq_r() {
        let mut rev = DattorroPlate::new(48_000);
        let mut max_diff = 0.0f32;
        for i in 0..4000 {
            let x = if i < 1200 {
                0.5 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin()
            } else {
                0.0
            };
            let (l, r) = rev.process(x, 0.72, 0.40);
            assert!(l.is_finite() && r.is_finite());
            max_diff = max_diff.max((l - r).abs());
        }
        assert!(max_diff > 1e-3, "expected stereo decorrelation L != R, max_diff={max_diff}");
    }

    #[test]
    fn fx_bus_anti_ghost_mute_prevents_tail_on_unmute() {
        let mut fx = VocalFxConfig::from_preset("hall").unwrap();
        fx.reverb_wet = REVERB_WET_MAX;
        fx.echo_wet = ECHO_WET_MAX;
        // Stream dimulai dalam kondisi MUTE: mute_send_gain langsung 0.0 sejak sample pertama.
        let mut bus = VocalFxBus::new(48_000, fx.to_params(), true);

        // Nyanyi keras saat vocal_mute == true selama 10.000 sample: send harus terputus total.
        for i in 0..10_000 {
            let x = 0.8 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin();
            let _ = bus.process(x, true);
        }
        // Saat unmute dengan input senyap (0.0), tidak boleh ada ghost echo/reverb yang keluar.
        let mut ghost_peak = 0.0f32;
        for _ in 0..4000 {
            let (l, r) = bus.process(0.0, false);
            ghost_peak = ghost_peak.max(l.abs().max(r.abs()));
        }
        assert!(ghost_peak < 1e-6, "ghost tail leaked after mute: {ghost_peak}");
    }

    #[test]
    fn fx_bus_wet_fader_ramp_smooth_and_wet_ceiling_capped() {
        let mut fx = VocalFxConfig::from_preset("studio").unwrap();
        fx.reverb_wet = 0.0;
        let mut bus = VocalFxBus::new(48_000, fx.to_params(), false);
        assert_eq!(bus.reverb_wet_cur(), 0.0);

        // Tarik cepat Reverb Wet 0.0 -> 0.55: wajib ramp halus per sample (anti-zipper).
        fx.reverb_wet = REVERB_WET_MAX;
        bus.update(fx.to_params());
        let max_step = 1.0 / (RAMP_SECONDS * 48_000.0);
        let mut prev = bus.reverb_wet_cur();
        for _ in 0..400 {
            let _ = bus.process(0.1, false);
            let cur = bus.reverb_wet_cur();
            let delta = (cur - prev).abs();
            assert!(delta <= max_step + 1e-6, "wet fader jumped: {prev} -> {cur}");
            prev = cur;
        }
        assert!((bus.reverb_wet_cur() - REVERB_WET_MAX).abs() < 1e-5);

        // Plafon wet return soft limiter: transparan <= 0.45, tidak pernah melewati 0.65.
        assert_eq!(soft_limit_wet(0.45), 0.45);
        assert!(soft_limit_wet(10.0) <= WET_RETURN_CEILING);
        assert!(soft_limit_wet(-10.0) >= -WET_RETURN_CEILING);
        assert_eq!(soft_limit_wet(f32::NAN), 0.0);
    }

    #[test]
    fn fx_bus_auto_ducking_and_graceful_bypass_ramp() {
        let mut fx = VocalFxConfig::from_preset("hall").unwrap();
        fx.auto_duck_enabled = true;
        fx.fx_bypass = false;
        let mut bus = VocalFxBus::new(48_000, fx.to_params(), false);

        // Lirik aktif (0.5) harus menekan duck gain menuju -4 dB (~0.631).
        for i in 0..4000 {
            let x = 0.5 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin();
            let _ = bus.process(x, false);
        }
        assert!(
            (bus.ducker_gain() - DUCK_FLOOR).abs() < 0.05,
            "expected duck gain near {DUCK_FLOOR}, got {}",
            bus.ducker_gain()
        );

        // Jeda senyap mengembalikan duck gain menuju 1.0.
        for _ in 0..12_000 {
            let _ = bus.process(0.0, false);
        }
        assert!(bus.ducker_gain() > 0.95, "expected ducker release, got {}", bus.ducker_gain());

        // Graceful MC Bypass (50 ms ramp = 2400 sample @ 48 kHz): tidak meloncat tiba-tiba,
        // lalu mencapai 0.0 dengan Dry path tetap 100% konstan.
        fx.fx_bypass = true;
        bus.update(fx.to_params());
        let prev = bus.bypass_gain();
        let _ = bus.process(0.2, false);
        let step = (prev - bus.bypass_gain()).abs();
        assert!(step > 0.0 && step <= 0.002, "bypass ramp jumped too fast: {step}");
        for _ in 0..3000 {
            let _ = bus.process(0.0, false);
        }
        assert_eq!(bus.bypass_gain(), 0.0);
        let (dry_l, dry_r) = bus.process(0.25, false);
        assert!((dry_l - 0.25).abs() < 1e-6 && (dry_r - 0.25).abs() < 1e-6);
    }

    #[test]
    fn fractional_delay_slots_smooth_time_change_and_clamp_feedback() {
        let mut slap = FractionalDelaySlot::new(48_000, 165, 115, 0.15, None);
        let mut echo = FractionalDelaySlot::new(48_000, 355, 210, ECHO_FEEDBACK_MAX, Some(ECHO_FEEDBACK_LPF_HZ));
        for i in 0..8000 {
            let x = 0.5 * (2.0 * PI * 330.0 * i as f32 / 48_000.0).sin();
            let t_slap = if (i / 64) % 2 == 0 { 80 } else { 160 };
            let t_echo = if (i / 64) % 2 == 0 { 180 } else { 350 };
            let ys = slap.process(x, t_slap, 0.99);
            let ye = echo.process(x, t_echo, 0.99);
            assert!(ys.is_finite() && ye.is_finite(), "non-finite at i={i}");
            assert!(ys.abs() < 2.0 && ye.abs() < 2.0, "runaway at i={i}: ys={ys} ye={ye}");
        }
    }
}
