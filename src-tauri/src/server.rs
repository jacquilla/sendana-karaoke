use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Redirect, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::audio::{
    enumerate_devices, AudioConfig, AudioEngine, VocalFxConfig, DELAY_WET_MAX, ECHO_FEEDBACK_MAX,
    ECHO_WET_MAX, EQ_MAX_DB, EQ_MIN_DB, MAX_GAIN, REVERB_WET_MAX,
};
use crate::config::{detect_image_format, normalize_video_ext, AppConfig, StageVisualState, ThemeConfig};
use crate::yt_search::search_youtube;

const MAX_IDLE_VIDEO_BYTES: usize = 200 * 1024 * 1024; // 200 MB
const MAX_VENUE_LOGO_BYTES: usize = 10 * 1024 * 1024; // 10 MB
const MAX_THEME_ASSET_BYTES: usize = 10 * 1024 * 1024; // 10 MB

pub const ALLOWED_YT_ORIGINS: &[&str] = &[
    "https://www.youtube.com",
    "https://m.youtube.com",
    "https://youtube.com",
];

pub const ALLOWED_APP_ORIGINS: &[&str] = &[
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

pub fn is_valid_video_id(id: &str) -> bool {
    let len = id.len();
    (6..=20).contains(&len)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_valid_control_cmd(cmd: &str) -> bool {
    match cmd {
        "next" | "toggle-pause" | "restart" | "vol-up" | "vol-down" | "idle"
        | "pitch-up" | "pitch-down" | "pitch-reset" => true,
        _ => {
            if let Some(v) = cmd.strip_prefix("set-vol:").and_then(|v| v.parse::<u8>().ok()) {
                return v <= 100;
            }
            if let Some(p) = cmd.strip_prefix("set-pitch:").and_then(|v| v.parse::<i8>().ok()) {
                return (-6..=6).contains(&p);
            }
            false
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Default)]
pub struct SharedState {
    pub queue: Vec<QueueItem>,
    pub volume: u8,
    pub pitch: i8,
    pub visual: StageVisualState,
}

#[derive(Clone)]
pub struct ServerState {
    pub app: AppHandle,
    pub shared: Arc<Mutex<SharedState>>,
    pub config: Arc<Mutex<AppConfig>>,
    pub theme: Arc<Mutex<ThemeConfig>>,
    pub sse_tx: broadcast::Sender<String>,
    pub assets_dir: PathBuf,
    pub data_dir: PathBuf,
}

#[derive(Clone)]
pub struct AudioHttpState {
    pub audio: Arc<AudioEngine>,
    pub audio_config: Arc<Mutex<AudioConfig>>,
    pub meter_tx: broadcast::Sender<String>,
    pub meter_notify: Arc<tokio::sync::Notify>,
    pub sse_tx: broadcast::Sender<String>,
    pub assets_dir: PathBuf,
    pub data_dir: PathBuf,
    pub app: Option<AppHandle>,
}

impl AudioHttpState {
    pub fn new(
        audio: Arc<AudioEngine>,
        audio_config: Arc<Mutex<AudioConfig>>,
        sse_tx: broadcast::Sender<String>,
        assets_dir: PathBuf,
        data_dir: PathBuf,
        app: Option<AppHandle>,
    ) -> Self {
        let (meter_tx, _) = broadcast::channel::<String>(16);
        Self {
            audio,
            audio_config,
            meter_tx,
            meter_notify: Arc::new(tokio::sync::Notify::new()),
            sse_tx,
            assets_dir,
            data_dir,
            app,
        }
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

#[derive(Deserialize)]
struct ActionPayload {
    action: String,
    payload: Value,
}

#[derive(Serialize)]
struct StatusResponse {
    queue: Vec<QueueItem>,
    volume: u8,
    pitch: i8,
    remote_title: String,
    append_karaoke_suffix: bool,
    language: String,
    visual: StageVisualState,
    dj_videos: Vec<String>,
}

fn build_status_snapshot(
    shared: &Arc<Mutex<SharedState>>,
    config: &Arc<Mutex<AppConfig>>,
) -> StatusResponse {
    let (queue, volume, pitch, visual) = {
        let guard = shared.lock().unwrap();
        (guard.queue.clone(), guard.volume, guard.pitch, guard.visual.clone())
    };
    let (remote_title, append_karaoke_suffix, language, dj_videos) = {
        let cfg = config.lock().unwrap();
        (
            cfg.remote_title.clone(),
            cfg.append_karaoke_suffix,
            cfg.language.clone(),
            cfg.list_dj_videos(),
        )
    };
    StatusResponse {
        queue,
        volume,
        pitch,
        remote_title,
        append_karaoke_suffix,
        language,
        visual,
        dj_videos,
    }
}

pub fn broadcast_status(
    shared: &Arc<Mutex<SharedState>>,
    config: &Arc<Mutex<AppConfig>>,
    sse_tx: &broadcast::Sender<String>,
) {
    if sse_tx.receiver_count() == 0 {
        return;
    }
    let snapshot = build_status_snapshot(shared, config);
    if let Ok(payload) = serde_json::to_string(&snapshot) {
        let _ = sse_tx.send(payload);
    }
}

pub fn broadcast_fx(fx: &VocalFxConfig, sse_tx: &broadcast::Sender<String>) {
    if sse_tx.receiver_count() == 0 {
        return;
    }
    if let Ok(payload) = serde_json::to_string(fx) {
        let _ = sse_tx.send(format!("fx:{payload}"));
    }
}

#[derive(Serialize)]
struct PlayerStateResponse {
    volume: u8,
    pitch: i8,
    next_song: String,
    venue_name: String,
    has_venue_logo: bool,
    venue_logo_size: u16,
    next_banner_secs: u32,
    end_trigger_secs: u32,
    media_version: u64,
    visual: StageVisualState,
}

async fn add_cache_control(req: axum::extract::Request, next: Next) -> Response {
    let is_font = req.uri().path().starts_with("/fonts/");
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| HeaderValue::from_static("public, max-age=3600"));
    if is_font {
        // WHY: yt-player runs on https://www.youtube.com and loads @font-face from 127.0.0.1;
        // without CORS ACAO on /fonts/*, WebView2 blocks .woff2 and silently falls back to sans-serif.
        resp.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    }
    resp
}

fn attach_cors_pna(req_headers: &HeaderMap, resp_headers: &mut HeaderMap, allowed: &[&str], headers: &'static str) {
    if let Some(origin) = req_headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if allowed.contains(&origin) {
            if let Ok(hv) = HeaderValue::from_str(origin) {
                resp_headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
                resp_headers.insert(
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    HeaderValue::from_static("POST, GET, OPTIONS"),
                );
                resp_headers.insert(
                    header::ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static(headers),
                );
                resp_headers.insert(
                    header::HeaderName::from_static("access-control-allow-private-network"),
                    HeaderValue::from_static("true"),
                );
            }
        }
    }
}

async fn handle_yt_preflight(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_YT_ORIGINS, "Content-Type");
    resp
}

async fn handle_app_preflight(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    attach_cors_pna(
        &req_headers,
        resp.headers_mut(),
        ALLOWED_APP_ORIGINS,
        "Content-Type, X-File-Ext",
    );
    resp
}

pub async fn start_http_server(
    app: AppHandle,
    shared: Arc<Mutex<SharedState>>,
    config: Arc<Mutex<AppConfig>>,
    theme: Arc<Mutex<ThemeConfig>>,
    audio: Arc<AudioEngine>,
    audio_config: Arc<Mutex<AudioConfig>>,
    sse_tx: broadcast::Sender<String>,
    assets_dir: PathBuf,
    data_dir: PathBuf,
    std_listener: std::net::TcpListener,
) {
    let media_dir = AppConfig::media_dir(&data_dir);
    let _ = std::fs::create_dir_all(&media_dir);

    let state = ServerState {
        app: app.clone(),
        shared,
        config,
        theme,
        sse_tx: sse_tx.clone(),
        assets_dir: assets_dir.clone(),
        data_dir: data_dir.clone(),
    };

    let audio_state = AudioHttpState::new(
        audio,
        audio_config,
        sse_tx,
        assets_dir.clone(),
        data_dir,
        Some(app),
    );
    spawn_meter_broadcaster(
        audio_state.audio.clone(),
        audio_state.meter_tx.clone(),
        audio_state.meter_notify.clone(),
    );

    let static_assets = Router::new()
        .route_service("/logo.png", ServeFile::new(assets_dir.join("logo.png")))
        .route_service(
            "/sendana-logo.png",
            ServeFile::new(assets_dir.join("sendana-logo.png")),
        )
        .route_service(
            "/sendana-logo.ico",
            ServeFile::new(assets_dir.join("sendana-logo.ico")),
        )
        .nest_service("/fonts", ServeDir::new(assets_dir.join("fonts")))
        .layer(middleware::from_fn(add_cache_control));

    let router = Router::new()
        .route("/", get(serve_remote_html))
        .route("/api/search", get(handle_search))
        .route("/api/status", get(handle_status))
        .route("/api/events", get(handle_events))
        .route(
            "/api/player-state",
            get(handle_player_state).options(handle_yt_preflight),
        )
        .route("/api/action", post(handle_action))
        .route("/media/idle-video", get(handle_media_idle_video))
        .route("/media/venue-logo", get(handle_media_venue_logo))
        .route("/media/dj-video/{filename}", get(handle_media_dj_video))
        .nest_service("/custom-media", ServeDir::new(media_dir))
        .route(
            "/internal/add-song",
            post(handle_internal_add_song).options(handle_yt_preflight),
        )
        .route(
            "/internal/song-ended",
            post(handle_internal_song_ended).options(handle_yt_preflight),
        )
        .route(
            "/internal/upload-idle-video",
            post(handle_upload_idle_video)
                .options(handle_app_preflight)
                .layer(DefaultBodyLimit::max(MAX_IDLE_VIDEO_BYTES)),
        )
        .route(
            "/internal/upload-venue-logo",
            post(handle_upload_venue_logo)
                .options(handle_app_preflight)
                .layer(DefaultBodyLimit::max(MAX_VENUE_LOGO_BYTES)),
        )
        .route(
            "/internal/upload-theme-asset/{slot}",
            post(handle_upload_theme_asset)
                .options(handle_app_preflight)
                .layer(DefaultBodyLimit::max(MAX_THEME_ASSET_BYTES)),
        )
        .merge(static_assets)
        .with_state(state)
        .merge(audio_router(audio_state));

    let _ = std_listener.set_nonblocking(true);
    match tokio::net::TcpListener::from_std(std_listener) {
        Ok(listener) => {
            if let Ok(addr) = listener.local_addr() {
                println!("Server Remote Rust (Axum): http://{addr}");
            }
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        }
        Err(e) => {
            eprintln!("Gagal menjalankan server HTTP: {e}");
        }
    }
}

async fn read_remote_html(assets_dir: &std::path::Path) -> Html<String> {
    let path = assets_dir.join("remote.html");
    let content = tokio::fs::read_to_string(path)
        .await
        .unwrap_or_else(|_| "<h1>remote.html not found</h1>".to_string());
    Html(content)
}

async fn serve_remote_html(State(state): State<ServerState>) -> Html<String> {
    read_remote_html(&state.assets_dir).await
}

pub fn audio_router(state: AudioHttpState) -> Router {
    Router::new()
        .route("/mixer", get(serve_mixer_html))
        .route("/fx", get(serve_fx_html))
        .route("/api/audio/devices", get(handle_audio_devices))
        .route("/api/audio/mixer", post(handle_audio_mixer))
        .route(
            "/api/audio/fx",
            get(handle_get_audio_fx)
                .post(handle_post_audio_fx)
                .options(handle_audio_fx_preflight),
        )
        .route("/api/audio/meter", get(handle_audio_meter))
        .with_state(state)
}

async fn serve_mixer_html(State(state): State<AudioHttpState>) -> Html<String> {
    read_remote_html(&state.assets_dir).await
}

async fn serve_fx_html(State(state): State<AudioHttpState>) -> Html<String> {
    read_remote_html(&state.assets_dir).await
}

async fn handle_audio_devices(State(state): State<AudioHttpState>) -> Response {
    let devices = tokio::task::spawn_blocking(enumerate_devices)
        .await
        .unwrap_or_default();
    let mut cfg = state.audio_config.lock().unwrap().clone();
    // Reflect live lock-free atomic gain/mute so GET stays consistent without disk writes per drag.
    cfg.vocal_gain = state.audio.control.gain();
    cfg.vocal_mute = state.audio.control.mute();
    Json(json!({
        "devices": devices,
        "config": cfg,
    }))
    .into_response()
}

pub fn parse_vocal_mixer_payload(raw: &[u8]) -> Result<(Option<f32>, Option<bool>), String> {
    let val: Value = serde_json::from_slice(raw)
        .map_err(|_| "JSON tidak valid".to_string())?;
    let Some(obj) = val.as_object() else {
        return Err("Payload mixer harus berupa objek JSON".to_string());
    };
    let vocal_gain = match obj.get("vocal_gain") {
        None => None,
        Some(v) => {
            let Some(num) = v.as_f64() else {
                return Err("vocal_gain harus berupa angka finite (0.0..=1.5)".to_string());
            };
            let g = num as f32;
            if !g.is_finite() || !(0.0..=MAX_GAIN).contains(&g) {
                return Err("vocal_gain di luar rentang 0.0..=1.5".to_string());
            }
            Some(g)
        }
    };
    let vocal_mute = match obj.get("vocal_mute") {
        None => None,
        Some(v) => {
            let Some(m) = v.as_bool() else {
                return Err("vocal_mute harus berupa boolean".to_string());
            };
            Some(m)
        }
    };
    if vocal_gain.is_none() && vocal_mute.is_none() {
        return Err("Payload mixer harus berisi vocal_gain atau vocal_mute".to_string());
    }
    Ok((vocal_gain, vocal_mute))
}

async fn handle_audio_mixer(
    State(state): State<AudioHttpState>,
    body: Bytes,
) -> Response {
    let (gain, mute) = match parse_vocal_mixer_payload(&body) {
        Ok(parsed) => parsed,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
    };
    if let Some(g) = gain {
        state.audio.control.set_gain(g);
    }
    if let Some(m) = mute {
        state.audio.control.set_mute(m);
    }
    Json(json!({
        "success": true,
        "vocal_gain": state.audio.control.gain(),
        "vocal_mute": state.audio.control.mute(),
    }))
    .into_response()
}

fn parse_fx_f32_range(v: &Value, field: &str, min: f32, max: f32) -> Result<f32, String> {
    let Some(num) = v.as_f64() else {
        return Err(format!("{field} harus berupa angka finite ({min}..={max})"));
    };
    let f = num as f32;
    if !f.is_finite() || !(min..=max).contains(&f) {
        return Err(format!("{field} di luar rentang {min}..={max}"));
    }
    Ok(f)
}

fn parse_fx_u32_range(v: &Value, field: &str, min: u32, max: u32) -> Result<u32, String> {
    let Some(num) = v.as_u64() else {
        return Err(format!("{field} harus berupa bilangan bulat ({min}..={max})"));
    };
    if num < min as u64 || num > max as u64 {
        return Err(format!("{field} di luar rentang {min}..={max}"));
    }
    Ok(num as u32)
}

fn parse_fx_bool(v: &Value, field: &str) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("{field} harus berupa boolean"))
}

/// Validasi ketat dan terapkan partial patch JSON ke `VocalFxConfig` secara atomik
/// (all-or-nothing: mengembalikan `Err` tanpa mengubah `current` jika ada field invalid).
///
/// Aturan presedensi & label `preset`:
/// 1. Jika `preset` = `"mc" | "studio" | "hall" | "warm"`, seluruh nilai preset tersebut diterapkan
///    terlebih dahulu sebagai baseline (sambil mempertahankan `noise_gate_enabled`).
/// 2. Jika `preset` = `"custom"`, diterima sebagai no-op label (tidak mereset parameter DSP dan
///    tidak memicu simpan disk sendiri) agar round-trip payload dari `GET /api/audio/fx` tidak pernah 400.
/// 3. Parameter manual dalam payload yang sama diterapkan SETELAH baseline preset (manual menimpa
///    baseline preset), lalu label `preset` otomatis diset ke `"custom"`.
///
/// Mengembalikan `(next_fx, should_persist_to_disk)`.
pub fn apply_vocal_fx_patch_to_config(
    current: &VocalFxConfig,
    payload: &Value,
) -> Result<(VocalFxConfig, bool), String> {
    let Some(obj) = payload.as_object() else {
        return Err("Payload FX harus berupa objek JSON".to_string());
    };
    if obj.is_empty() {
        return Err("Payload FX tidak boleh kosong".to_string());
    }

    let mut next = current.clone();
    let mut preset_applied = false;
    let mut custom_label_seen = false;
    let mut manual_changed = false;
    let mut explicit_save = false;

    if let Some(preset_val) = obj.get("preset") {
        let Some(preset_str) = preset_val.as_str() else {
            return Err("preset harus berupa string (mc, studio, hall, warm, custom)".to_string());
        };
        let key = preset_str.trim().to_ascii_lowercase();
        if key == "custom" {
            // No-op label: pertahankan seluruh nilai DSP saat ini.
            next.preset = "custom".to_string();
            custom_label_seen = true;
        } else if next.apply_preset(&key) {
            preset_applied = true;
        } else {
            return Err(format!(
                "preset tidak dikenal: '{preset_str}' (gunakan mc, studio, hall, warm, atau custom)"
            ));
        }
    }

    for (key, val) in obj {
        match key.as_str() {
            "preset" => {}
            "save" => {
                explicit_save = parse_fx_bool(val, "save")?;
            }
            "fx_bypass" => {
                next.fx_bypass = parse_fx_bool(val, "fx_bypass")?;
                manual_changed = true;
            }
            "auto_duck_enabled" => {
                next.auto_duck_enabled = parse_fx_bool(val, "auto_duck_enabled")?;
                manual_changed = true;
            }
            "noise_gate_enabled" => {
                next.noise_gate_enabled = parse_fx_bool(val, "noise_gate_enabled")?;
                manual_changed = true;
            }
            "hpf_enabled" => {
                next.hpf_enabled = parse_fx_bool(val, "hpf_enabled")?;
                manual_changed = true;
            }
            "hpf_hz" => {
                next.hpf_hz = parse_fx_u32_range(val, "hpf_hz", 60, 140)?;
                manual_changed = true;
            }
            "eq_low_db" => {
                next.eq_low_db = parse_fx_f32_range(val, "eq_low_db", EQ_MIN_DB, EQ_MAX_DB)?;
                manual_changed = true;
            }
            "eq_mid_db" => {
                next.eq_mid_db = parse_fx_f32_range(val, "eq_mid_db", EQ_MIN_DB, EQ_MAX_DB)?;
                manual_changed = true;
            }
            "eq_high_db" => {
                next.eq_high_db = parse_fx_f32_range(val, "eq_high_db", EQ_MIN_DB, EQ_MAX_DB)?;
                manual_changed = true;
            }
            "reverb_wet" => {
                next.reverb_wet = parse_fx_f32_range(val, "reverb_wet", 0.0, REVERB_WET_MAX)?;
                manual_changed = true;
            }
            "reverb_room" => {
                next.reverb_room = parse_fx_f32_range(val, "reverb_room", 0.2, 0.9)?;
                manual_changed = true;
            }
            "reverb_damping" => {
                next.reverb_damping = parse_fx_f32_range(val, "reverb_damping", 0.1, 0.8)?;
                manual_changed = true;
            }
            "delay_wet" => {
                next.delay_wet = parse_fx_f32_range(val, "delay_wet", 0.0, DELAY_WET_MAX)?;
                manual_changed = true;
            }
            "delay_time_ms" => {
                next.delay_time_ms = parse_fx_u32_range(val, "delay_time_ms", 80, 160)?;
                manual_changed = true;
            }
            "delay_feedback" => {
                next.delay_feedback = parse_fx_f32_range(val, "delay_feedback", 0.0, 0.15)?;
                manual_changed = true;
            }
            "echo_wet" => {
                next.echo_wet = parse_fx_f32_range(val, "echo_wet", 0.0, ECHO_WET_MAX)?;
                manual_changed = true;
            }
            "echo_time_ms" => {
                next.echo_time_ms = parse_fx_u32_range(val, "echo_time_ms", 180, 350)?;
                manual_changed = true;
            }
            "echo_feedback" => {
                next.echo_feedback =
                    parse_fx_f32_range(val, "echo_feedback", 0.0, ECHO_FEEDBACK_MAX)?;
                manual_changed = true;
            }
            unknown => {
                return Err(format!("Field FX tidak dikenal: '{unknown}'"));
            }
        }
    }

    if !preset_applied && !custom_label_seen && !manual_changed && !explicit_save {
        return Err("Payload FX harus berisi minimal satu parameter FX atau preset".to_string());
    }
    if manual_changed {
        next.preset = "custom".to_string();
    }
    next.sanitize();
    let should_persist = preset_applied || explicit_save;
    Ok((next, should_persist))
}

/// Terapkan patch FX bersama untuk HTTP `POST /api/audio/fx` dan Tauri `set_vocal_fx`.
pub fn apply_vocal_fx_patch_value(
    audio: &Arc<AudioEngine>,
    audio_config: &Arc<Mutex<AudioConfig>>,
    sse_tx: &broadcast::Sender<String>,
    data_dir: &std::path::Path,
    app: Option<&AppHandle>,
    payload: &Value,
) -> Result<VocalFxConfig, String> {
    let updated = {
        let mut cfg = audio_config.lock().unwrap();
        let (next_fx, should_persist) = apply_vocal_fx_patch_to_config(&cfg.fx, payload)?;
        audio.control.apply_fx(&next_fx);
        cfg.fx = next_fx.clone();
        if should_persist {
            cfg.vocal_gain = audio.control.gain();
            cfg.vocal_mute = audio.control.mute();
            let _ = cfg.save(data_dir);
        }
        next_fx
    };
    broadcast_fx(&updated, sse_tx);
    if let Some(app_handle) = app {
        let _ = app_handle.emit_to("controller-ui", "fx-updated", &updated);
    }
    Ok(updated)
}

async fn handle_audio_fx_preflight(req_headers: HeaderMap) -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
    resp
}

async fn handle_get_audio_fx(
    req_headers: HeaderMap,
    State(state): State<AudioHttpState>,
) -> Response {
    let fx = state.audio_config.lock().unwrap().fx.clone();
    let mut resp = Json(fx).into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn handle_post_audio_fx(
    req_headers: HeaderMap,
    State(state): State<AudioHttpState>,
    body: Bytes,
) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            let mut resp = (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "JSON tidak valid" })),
            )
                .into_response();
            attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
            return resp;
        }
    };
    match apply_vocal_fx_patch_value(
        &state.audio,
        &state.audio_config,
        &state.sse_tx,
        &state.data_dir,
        state.app.as_ref(),
        &payload,
    ) {
        Ok(fx) => {
            let mut resp = Json(json!({ "success": true, "fx": fx })).into_response();
            attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
            resp
        }
        Err(msg) => {
            let mut resp = (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
            attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
            resp
        }
    }
}

/// Satu task broadcaster tunggal untuk seluruh klien SSE `/api/audio/meter`.
/// Saat `receiver_count() == 0`, task tidur di `notify.notified().await` (0 CPU saat idle).
pub fn spawn_meter_broadcaster(
    audio: Arc<AudioEngine>,
    tx: broadcast::Sender<String>,
    notify: Arc<tokio::sync::Notify>,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(66));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if tx.receiver_count() == 0 {
                notify.notified().await;
                if tx.receiver_count() == 0 {
                    continue;
                }
                ticker.reset();
            }
            ticker.tick().await;
            if tx.receiver_count() == 0 {
                continue;
            }
            if let Ok(payload) = serde_json::to_string(&audio.snapshot_meter()) {
                let _ = tx.send(payload);
            }
        }
    });
}

async fn handle_audio_meter(
    req_headers: HeaderMap,
    State(state): State<AudioHttpState>,
) -> Response {
    let rx = state.meter_tx.subscribe();
    state.meter_notify.notify_one();

    let stream = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(payload) => return Some((Ok::<Event, Infallible>(Event::default().data(payload)), rx)),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    let mut resp = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_APP_ORIGINS, "Content-Type");
    resp
}

async fn handle_search(
    Query(params): Query<SearchQuery>,
    State(state): State<ServerState>,
) -> Response {
    let q = params.q.unwrap_or_default();
    let append_karaoke = {
        state.config.lock().unwrap().append_karaoke_suffix
    };
    let formatted = crate::yt_search::format_search_query(&q, append_karaoke);
    if formatted.is_empty() {
        return Json(Vec::<Value>::new()).into_response();
    }
    match search_youtube(&formatted).await {
        Ok(results) => Json(results).into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn handle_status(State(state): State<ServerState>) -> Json<StatusResponse> {
    Json(build_status_snapshot(&state.shared, &state.config))
}

async fn handle_events(
    State(state): State<ServerState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let initial = serde_json::to_string(&build_status_snapshot(&state.shared, &state.config))
        .unwrap_or_else(|_| "{}".to_string());
    let rx = state.sse_tx.subscribe();

    let stream = stream::unfold((Some(initial), rx), |(first, mut rx)| async move {
        if let Some(payload) = first {
            return Some((Ok(Event::default().event("status").data(payload)), (None, rx)));
        }
        loop {
            match rx.recv().await {
                Ok(payload) => {
                    if let Some(fx_json) = payload.strip_prefix("fx:") {
                        return Some((
                            Ok(Event::default().event("fx").data(fx_json.to_string())),
                            (None, rx),
                        ));
                    }
                    return Some((Ok(Event::default().event("status").data(payload)), (None, rx)));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

async fn handle_player_state(
    req_headers: HeaderMap,
    State(state): State<ServerState>,
) -> Response {
    let (volume, pitch, next_song, visual) = {
        let guard = state.shared.lock().unwrap();
        let next = guard.queue.get(1).map(|q| q.title.clone()).unwrap_or_default();
        (guard.volume, guard.pitch, next, guard.visual.clone())
    };
    let (venue_name, has_venue_logo, venue_logo_size, next_banner_secs, end_trigger_secs, media_version) = {
        let cfg = state.config.lock().unwrap();
        (
            cfg.venue_name.clone(),
            cfg.has_venue_logo(),
            cfg.venue_logo_size,
            cfg.next_banner_secs,
            cfg.end_trigger_secs,
            cfg.media_version,
        )
    };
    let mut resp = Json(PlayerStateResponse {
        volume,
        pitch,
        next_song,
        venue_name,
        has_venue_logo,
        venue_logo_size,
        next_banner_secs,
        end_trigger_secs,
        media_version,
        visual,
    })
    .into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_YT_ORIGINS, "Content-Type");
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn handle_media_idle_video(State(state): State<ServerState>) -> Response {
    let (custom_file, version) = {
        let cfg = state.config.lock().unwrap();
        (cfg.idle_video.clone(), cfg.media_version)
    };
    let target = match custom_file {
        Some(name) if AppConfig::custom_media_exists(&state.data_dir, &name) => {
            format!("/custom-media/{name}?v={version}")
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let mut resp = Redirect::temporary(&target).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub fn resolve_safe_dj_video_path(dj_dir: &str, filename: &str) -> Result<PathBuf, StatusCode> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let trimmed_dir = dj_dir.trim();
    if trimmed_dir.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let canon_dir = std::fs::canonicalize(trimmed_dir).map_err(|_| StatusCode::NOT_FOUND)?;
    let candidate = canon_dir.join(filename);
    let valid_ext = candidate
        .extension()
        .and_then(|s| s.to_str())
        .and_then(normalize_video_ext)
        .is_some();
    if !valid_ext {
        return Err(StatusCode::NOT_FOUND);
    }
    // WHY: canonicalize resolves symlinks so a symlink inside dj_dir cannot serve files outside it.
    let canon_file = std::fs::canonicalize(&candidate).map_err(|_| StatusCode::NOT_FOUND)?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(canon_file)
}

async fn handle_media_dj_video(
    AxumPath(filename): AxumPath<String>,
    State(state): State<ServerState>,
    req: axum::extract::Request,
) -> Response {
    let dj_dir = {
        state.config.lock().unwrap().dj_video_dir.trim().to_string()
    };
    let path = match resolve_safe_dj_video_path(&dj_dir, &filename) {
        Ok(p) => p,
        Err(status) => return status.into_response(),
    };
    match ServeFile::new(path).oneshot(req).await {
        Ok(resp) => resp.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn handle_media_venue_logo(State(state): State<ServerState>) -> Response {
    let (custom_logo, version) = {
        let cfg = state.config.lock().unwrap();
        (cfg.venue_logo.clone(), cfg.media_version)
    };
    let target = match custom_logo {
        Some(s) if s.is_empty() => return StatusCode::NOT_FOUND.into_response(),
        Some(name) if AppConfig::custom_media_exists(&state.data_dir, &name) => {
            format!("/custom-media/{name}?v={version}")
        }
        _ => format!("/sendana-logo.png?v={version}"),
    };
    let mut resp = Redirect::temporary(&target).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn app_json_response(req_headers: &HeaderMap, status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    attach_cors_pna(
        req_headers,
        resp.headers_mut(),
        ALLOWED_APP_ORIGINS,
        "Content-Type, X-File-Ext",
    );
    resp
}

fn remove_other_prefixed_media(media_dir: &PathBuf, prefix: &str, keep_name: &str) {
    if let Ok(entries) = std::fs::read_dir(media_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with(prefix) && name != keep_name {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

enum UploadKind {
    IdleVideo,
    VenueLogo,
}

async fn save_uploaded_media(
    addr: SocketAddr,
    req_headers: &HeaderMap,
    state: &ServerState,
    body: Bytes,
    kind: UploadKind,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (default_ext, prefix, ext_err, empty_err) = match kind {
        UploadKind::IdleVideo => (
            "mp4",
            "idle-video.",
            "Format video tidak didukung. Gunakan MP4, WebM, MOV, atau M4V.",
            "File video kosong.",
        ),
        UploadKind::VenueLogo => (
            "png",
            "venue-logo.",
            "Format gambar tidak didukung. Gunakan PNG, JPG, WEBP, atau GIF.",
            "File logo kosong.",
        ),
    };
    if body.is_empty() {
        return app_json_response(req_headers, StatusCode::BAD_REQUEST, json!({ "error": empty_err }));
    }
    let ext_raw = req_headers
        .get("x-file-ext")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default_ext);
    let ext = match kind {
        UploadKind::IdleVideo => normalize_video_ext(ext_raw),
        UploadKind::VenueLogo => detect_image_format(&body),
    };
    let Some(ext) = ext else {
        return app_json_response(req_headers, StatusCode::BAD_REQUEST, json!({ "error": ext_err }));
    };

    let media_dir = AppConfig::media_dir(&state.data_dir);
    let _ = tokio::fs::create_dir_all(&media_dir).await;
    let filename = format!("{prefix}{ext}");
    let dest = media_dir.join(&filename);
    // Write new file first so a failed write never destroys the previously working media.
    if let Err(e) = tokio::fs::write(&dest, &body).await {
        return app_json_response(
            req_headers,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": format!("Gagal menyimpan file: {e}") }),
        );
    }
    remove_other_prefixed_media(&media_dir, prefix, &filename);

    let updated = {
        let mut cfg = state.config.lock().unwrap();
        match kind {
            UploadKind::IdleVideo => cfg.idle_video = Some(filename),
            UploadKind::VenueLogo => cfg.venue_logo = Some(filename),
        }
        cfg.media_version = cfg.media_version.wrapping_add(1);
        let _ = cfg.save(&state.data_dir);
        cfg.clone()
    };
    crate::emit_config_updated(&state.app, &updated);

    app_json_response(
        req_headers,
        StatusCode::OK,
        json!({ "success": true, "config": updated }),
    )
}

async fn handle_upload_idle_video(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    body: Bytes,
) -> Response {
    save_uploaded_media(addr, &req_headers, &state, body, UploadKind::IdleVideo).await
}

async fn handle_upload_venue_logo(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    body: Bytes,
) -> Response {
    save_uploaded_media(addr, &req_headers, &state, body, UploadKind::VenueLogo).await
}

async fn handle_upload_theme_asset(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    AxumPath(slot): AxumPath<String>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    body: Bytes,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let prefix = match slot.as_str() {
        "bg" => "theme-bg.",
        "deck" => "theme-deck.",
        "logo" => "theme-logo.",
        _ => {
            return app_json_response(
                &req_headers,
                StatusCode::BAD_REQUEST,
                json!({ "error": "Slot aset tema tidak valid (gunakan bg, deck, atau logo)." }),
            );
        }
    };
    if body.is_empty() {
        return app_json_response(
            &req_headers,
            StatusCode::BAD_REQUEST,
            json!({ "error": "File gambar kosong." }),
        );
    }
    // Strictly inspect file magic bytes so disguised executables/scripts/SVG are rejected.
    let Some(ext) = detect_image_format(&body) else {
        return app_json_response(
            &req_headers,
            StatusCode::BAD_REQUEST,
            json!({ "error": "File ditolak: bukan gambar asli. Hanya menerima PNG, JPG, WebP, atau GIF yang valid." }),
        );
    };

    let media_dir = AppConfig::media_dir(&state.data_dir);
    let _ = tokio::fs::create_dir_all(&media_dir).await;
    let filename = format!("{prefix}{ext}");
    let dest = media_dir.join(&filename);
    if let Err(e) = tokio::fs::write(&dest, &body).await {
        return app_json_response(
            &req_headers,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": format!("Gagal menyimpan aset tema: {e}") }),
        );
    }
    remove_other_prefixed_media(&media_dir, prefix, &filename);

    let updated = {
        let mut theme = state.theme.lock().unwrap();
        match slot.as_str() {
            "bg" => theme.bg_asset = Some(filename),
            "deck" => theme.deck_asset = Some(filename),
            "logo" => theme.logo_asset = Some(filename),
            _ => {}
        }
        theme.asset_version = theme.asset_version.wrapping_add(1);
        let _ = theme.save(&state.data_dir);
        theme.clone()
    };

    app_json_response(
        &req_headers,
        StatusCode::OK,
        json!({ "success": true, "theme": updated }),
    )
}

async fn handle_action(
    State(state): State<ServerState>,
    Json(body): Json<ActionPayload>,
) -> Response {
    match body.action.as_str() {
        "add-song" => {
            let Some(id) = body.payload.get("id").and_then(|v| v.as_str()) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "ID lagu tidak valid" })),
                )
                    .into_response();
            };
            if !is_valid_video_id(id) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Format ID video YouTube tidak valid" })),
                )
                    .into_response();
            }
            let raw_title = body
                .payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Mengambil info...");
            let title: String = raw_title.chars().take(200).collect();
            let is_placeholder = title == "Mengambil info...";
            let vid = id.to_string();

            let _ = state.app.emit_to(
                "controller-ui",
                "remote-add-song",
                QueueItem {
                    id: vid.clone(),
                    title,
                },
            );

            if is_placeholder {
                spawn_title_resolver(state.app.clone(), state.shared.clone(), vid);
            }
        }
        "control" => {
            let Some(cmd) = body.payload.as_str() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Perintah kontrol tidak valid" })),
                )
                    .into_response();
            };
            if !is_valid_control_cmd(cmd) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Perintah kontrol tidak dikenal" })),
                )
                    .into_response();
            }
            if cmd == "next" {
                let _ = state.app.emit_to("controller-ui", "remote-next-song", ());
            } else {
                crate::apply_player_control(&state.app, &state.shared, cmd);
                broadcast_status(&state.shared, &state.config, &state.sse_tx);
            }
        }
        "move-song" => {
            let index = body.payload.get("index").and_then(|v| v.as_u64());
            let dir = body.payload.get("dir").and_then(|v| v.as_i64());
            match (index, dir) {
                (Some(idx), Some(d)) if idx > 0 && (d == -1 || d == 1) => {
                    let _ = state.app.emit_to(
                        "controller-ui",
                        "remote-move-song",
                        json!({ "index": idx, "dir": d }),
                    );
                }
                _ => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "Parameter move-song tidak valid" })),
                    )
                        .into_response();
                }
            }
        }
        "delete-song" => {
            let Some(idx) = body.payload.as_u64() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Index hapus tidak valid" })),
                )
                    .into_response();
            };
            let _ = state
                .app
                .emit_to("controller-ui", "remote-delete-song", idx);
        }
        "set-visual" => {
            let Ok(next_visual) = serde_json::from_value::<StageVisualState>(body.payload) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Payload visual DJ tidak valid" })),
                )
                    .into_response();
            };
            crate::apply_stage_visual(
                &state.app,
                &state.shared,
                &state.config,
                &state.sse_tx,
                next_visual,
            );
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Aksi tidak dikenal" })),
            )
                .into_response();
        }
    }
    Json(json!({ "success": true })).into_response()
}

async fn handle_internal_add_song(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    Json(song): Json<QueueItem>,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !is_valid_video_id(&song.id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid video id" })),
        )
            .into_response();
    }
    let title: String = song.title.chars().take(200).collect();
    let is_placeholder = title == "Mengambil info...";
    let vid = song.id.clone();

    let _ = state.app.emit_to(
        "controller-ui",
        "remote-add-song",
        QueueItem {
            id: vid.clone(),
            title,
        },
    );

    if is_placeholder {
        spawn_title_resolver(state.app.clone(), state.shared.clone(), vid);
    }

    let mut resp = Json(json!({ "ok": true })).into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_YT_ORIGINS, "Content-Type");
    resp
}

pub fn spawn_title_resolver(app: AppHandle, shared: Arc<Mutex<SharedState>>, song_id: String) {
    // WHY: Use tauri::async_runtime::spawn so this works from both Axum handlers and Tauri WebView callbacks.
    tauri::async_runtime::spawn(async move {
        if let Ok(resolved) = crate::yt_search::fetch_video_title(&song_id).await {
            {
                let mut guard = shared.lock().unwrap();
                for item in &mut guard.queue {
                    if item.id == song_id && item.title == "Mengambil info..." {
                        item.title = resolved.clone();
                    }
                }
            }
            let _ = app.emit_to(
                "controller-ui",
                "video-title-resolved",
                json!({ "id": song_id, "title": resolved }),
            );
        }
    });
}

async fn handle_internal_song_ended(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let _ = state.app.emit_to("controller-ui", "song-ended", ());
    let mut resp = Json(json!({ "ok": true })).into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_YT_ORIGINS, "Content-Type");
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_video_ids() {
        assert!(is_valid_video_id("dQw4w9WgXcQ"));
        assert!(is_valid_video_id("abc_12-3"));
        assert!(!is_valid_video_id("short"));
        assert!(!is_valid_video_id("abc&autoplay=1"));
        assert!(!is_valid_video_id("../secret"));
    }

    #[test]
    fn validates_control_commands() {
        assert!(is_valid_control_cmd("next"));
        assert!(is_valid_control_cmd("toggle-pause"));
        assert!(is_valid_control_cmd("set-vol:0"));
        assert!(is_valid_control_cmd("set-vol:100"));
        assert!(!is_valid_control_cmd("set-vol:101"));
        assert!(!is_valid_control_cmd("set-vol:-5"));
        assert!(!is_valid_control_cmd("eval:alert(1)"));
    }

    #[test]
    fn resolve_safe_dj_video_path_blocks_traversal_and_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "sendana_dj_path_test_{}",
            std::process::id()
        ));
        let dj_dir = base.join("dj");
        let outside_dir = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dj_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let valid_video = dj_dir.join("loop.mp4");
        let bad_ext = dj_dir.join("notes.txt");
        let secret_video = outside_dir.join("secret.mp4");
        std::fs::write(&valid_video, b"ok").unwrap();
        std::fs::write(&bad_ext, b"no").unwrap();
        std::fs::write(&secret_video, b"secret").unwrap();

        let dj_dir_str = dj_dir.to_str().unwrap();

        // Positive: valid file inside dj_dir
        let resolved = resolve_safe_dj_video_path(dj_dir_str, "loop.mp4");
        assert!(resolved.is_ok());

        // Negative: invalid extension, empty dir, missing file
        assert_eq!(
            resolve_safe_dj_video_path(dj_dir_str, "notes.txt").unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            resolve_safe_dj_video_path("", "loop.mp4").unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            resolve_safe_dj_video_path(dj_dir_str, "missing.mp4").unwrap_err(),
            StatusCode::NOT_FOUND
        );

        // Adversarial: path traversal strings
        assert_eq!(
            resolve_safe_dj_video_path(dj_dir_str, "../outside/secret.mp4").unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            resolve_safe_dj_video_path(dj_dir_str, "sub/loop.mp4").unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            resolve_safe_dj_video_path(dj_dir_str, "sub\\loop.mp4").unwrap_err(),
            StatusCode::BAD_REQUEST
        );

        // Adversarial: symlink pointing outside dj_dir (Unix)
        #[cfg(unix)]
        {
            let link = dj_dir.join("escape.mp4");
            std::os::unix::fs::symlink(&secret_video, &link).unwrap();
            assert_eq!(
                resolve_safe_dj_video_path(dj_dir_str, "escape.mp4").unwrap_err(),
                StatusCode::FORBIDDEN
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    fn test_audio_state(tag: &str) -> (AudioHttpState, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "sendana_audio_http_test_{}_{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("remote.html"), "<html>sendana-remote</html>").unwrap();
        let cfg = AudioConfig::default();
        let audio = Arc::new(AudioEngine::new_for_test(cfg.clone()));
        let (sse_tx, _) = broadcast::channel::<String>(16);
        let state = AudioHttpState::new(
            audio,
            Arc::new(Mutex::new(cfg)),
            sse_tx,
            dir.clone(),
            dir.clone(),
            None,
        );
        (state, dir)
    }

    #[test]
    fn get_mixer_and_audio_devices_return_200_ok() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("mixer_devices");
        let app = audio_router(state);

        rt.block_on(async {
            // GET /mixer -> exact 200 OK serving remote.html
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/mixer")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&body).contains("sendana-remote"));

            // GET /api/audio/devices -> exact 200 OK with devices[] and config{}
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/audio/devices")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let json: Value = serde_json::from_slice(&body).unwrap();
            assert!(json.get("devices").and_then(|v| v.as_array()).is_some());
            assert!(json.get("config").and_then(|v| v.as_object()).is_some());
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_audio_mixer_strict_contract() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("post_mixer");
        let audio = state.audio.clone();
        let app = audio_router(state);

        rt.block_on(async {
            // Positive cases: valid gain (0.0, 1.0, 1.5) and mute toggle
            for (payload, expected_gain, expected_mute) in [
                (r#"{"vocal_gain":0.0}"#, 0.0f32, false),
                (r#"{"vocal_gain":1.0}"#, 1.0f32, false),
                (r#"{"vocal_gain":1.5}"#, 1.5f32, false),
                (r#"{"vocal_mute":true}"#, 1.5f32, true),
                (r#"{"vocal_mute":false}"#, 1.5f32, false),
                (r#"{"vocal_gain":0.75,"vocal_mute":true}"#, 0.75f32, true),
            ] {
                let req = axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/audio/mixer")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(payload))
                    .unwrap();
                let resp = app.clone().oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::OK, "payload={payload}");
                assert_eq!(audio.control.gain(), expected_gain, "payload={payload}");
                assert_eq!(audio.control.mute(), expected_mute, "payload={payload}");
            }

            // Negative / adversarial cases: exact 400 BAD_REQUEST and atomic state unchanged
            let prev_gain = audio.control.gain();
            let prev_mute = audio.control.mute();
            for bad in [
                r#"{}"#,
                r#"{"vocal_gain":-0.1}"#,
                r#"{"vocal_gain":1.51}"#,
                r#"{"vocal_gain":null}"#,
                r#"{"vocal_gain":"NaN"}"#,
                r#"{"vocal_gain":NaN}"#,
                r#"{"vocal_gain":Infinity}"#,
                r#"{"vocal_mute":"true"}"#,
                r#"{not-valid-json"#,
                r#"[]"#,
            ] {
                let req = axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/audio/mixer")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(bad))
                    .unwrap();
                let resp = app.clone().oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "bad={bad}");
                assert_eq!(audio.control.gain(), prev_gain, "gain mutated by {bad}");
                assert_eq!(audio.control.mute(), prev_mute, "mute mutated by {bad}");
            }
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_meter_broadcast_fans_out_same_peak_to_multiple_subscribers() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("broadcast");
        let audio = state.audio.clone();
        let tx = state.meter_tx.clone();
        let notify = state.meter_notify.clone();

        rt.block_on(async {
            spawn_meter_broadcaster(audio.clone(), tx.clone(), notify.clone());
            let mut rx1 = tx.subscribe();
            let mut rx2 = tx.subscribe();
            audio.set_peaks_for_test(0.72, 0.65);
            notify.notify_one();

            let msg1 = tokio::time::timeout(Duration::from_secs(1), rx1.recv())
                .await
                .unwrap()
                .unwrap();
            let msg2 = tokio::time::timeout(Duration::from_secs(1), rx2.recv())
                .await
                .unwrap()
                .unwrap();

            assert_eq!(msg1, msg2, "two subscribers must receive identical snapshot (no peak steal)");
            let v: Value = serde_json::from_str(&msg1).unwrap();
            assert!((v["peak_pre"].as_f64().unwrap() - 0.72).abs() < 1e-4);
            assert!((v["peak_post"].as_f64().unwrap() - 0.65).abs() < 1e-4);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_audio_meter_includes_cors_pna_for_app_origin() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("cors");
        let app = audio_router(state);

        rt.block_on(async {
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/audio/meter")
                .header(header::ORIGIN, "http://tauri.localhost")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|v| v.to_str().ok()),
                Some("http://tauri.localhost")
            );
            assert_eq!(
                resp.headers()
                    .get("access-control-allow-private-network")
                    .and_then(|v| v.to_str().ok()),
                Some("true")
            );

            // Untrusted origin must not receive ACAO header.
            let bad_req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/audio/meter")
                .header(header::ORIGIN, "https://evil.example")
                .body(axum::body::Body::empty())
                .unwrap();
            let bad_resp = app.oneshot(bad_req).await.unwrap();
            assert_eq!(bad_resp.status(), StatusCode::OK);
            assert!(bad_resp
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none());
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_meter_snapshot_matches_prd_schema() {
        let cfg = AudioConfig {
            sample_rate: 48000,
            buffer_size: 256,
            vocal_gain: 1.25,
            vocal_mute: true,
            ..Default::default()
        };
        let audio = AudioEngine::new_for_test(cfg);
        let snap = audio.snapshot_meter();
        let json = serde_json::to_value(&snap).unwrap();
        let obj = json.as_object().unwrap();
        for key in [
            "status",
            "input_device",
            "output_device",
            "sample_rate",
            "requested_buffer_size",
            "actual_buffer_size",
            "peak_pre",
            "peak_post",
            "clip_pre",
            "vocal_gain",
            "vocal_mute",
        ] {
            assert!(obj.contains_key(key), "missing key {key}");
        }
        assert_eq!(obj["sample_rate"], 48000);
        assert_eq!(obj["requested_buffer_size"], 256);
        assert_eq!(obj["vocal_gain"], 1.25);
        assert_eq!(obj["vocal_mute"], true);
        assert_eq!(obj["clip_pre"], false);
    }

    #[test]
    fn get_fx_and_api_audio_fx_return_200_ok_with_cors_pna() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("get_fx");
        let app = audio_router(state);

        rt.block_on(async {
            // GET /fx -> exact 200 OK serving remote.html
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/fx")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&body).contains("sendana-remote"));

            // GET /api/audio/fx -> exact 200 OK with VocalFxConfig + CORS/PNA
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/audio/fx")
                .header(header::ORIGIN, "http://tauri.localhost")
                .body(axum::body::Body::empty())
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|v| v.to_str().ok()),
                Some("http://tauri.localhost")
            );
            assert_eq!(
                resp.headers()
                    .get("access-control-allow-private-network")
                    .and_then(|v| v.to_str().ok()),
                Some("true")
            );
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            let fx: VocalFxConfig = serde_json::from_slice(&body).unwrap();
            assert_eq!(fx.preset, "studio");
            assert!(!fx.noise_gate_enabled);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_audio_fx_presets_manual_custom_and_sse_broadcast() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("post_fx_ok");
        let audio = state.audio.clone();
        let mut sse_rx = state.sse_tx.subscribe();
        let app = audio_router(state);

        rt.block_on(async {
            // 1) Switch preset to "hall" -> applies hall values, broadcasts "fx:{...}", persists audio.json
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"preset":"hall"}"#))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["success"], true);
            assert_eq!(v["fx"]["preset"], "hall");
            assert!((audio.control.load_fx_params().reverb_wet - 0.34).abs() < 1e-5);
            assert!(
                dir.join(crate::audio::AUDIO_FILENAME).exists(),
                "preset switch must persist audio.json"
            );

            let sse_msg = tokio::time::timeout(Duration::from_secs(1), sse_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(sse_msg.starts_with("fx:"));
            let sse_fx: VocalFxConfig = serde_json::from_str(&sse_msg[3..]).unwrap();
            assert_eq!(sse_fx.preset, "hall");

            // Remove audio.json to verify drag update without save:true does NOT write disk
            let _ = std::fs::remove_file(dir.join(crate::audio::AUDIO_FILENAME));

            // 2) Manual tweak -> auto-switches preset to "custom", updates atomic, no disk write
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    r#"{"reverb_wet":0.40,"eq_low_db":-3.5,"noise_gate_enabled":true}"#,
                ))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["fx"]["preset"], "custom");
            assert!((audio.control.load_fx_params().reverb_wet - 0.40).abs() < 1e-5);
            assert!((audio.control.load_fx_params().eq_low_db - (-3.5)).abs() < 1e-5);
            assert!(audio.control.load_fx_params().noise_gate_enabled);
            assert!(
                !dir.join(crate::audio::AUDIO_FILENAME).exists(),
                "fader drag without save:true must not write audio.json"
            );

            // 3) Explicit save:true -> persists audio.json
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"save":true}"#))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert!(
                dir.join(crate::audio::AUDIO_FILENAME).exists(),
                "save:true must persist audio.json"
            );
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_audio_fx_strict_contract_rejects_invalid_payloads_with_400() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("post_fx_bad");
        let audio = state.audio.clone();
        let cfg_ref = state.audio_config.clone();
        let app = audio_router(state);

        rt.block_on(async {
            let prev_version = audio.control.fx_version();
            let prev_fx = cfg_ref.lock().unwrap().fx.clone();

            for bad in [
                r#"{}"#,
                r#"[]"#,
                r#"{not-json"#,
                r#"{"save":false}"#,
                r#"{"preset":""}"#,
                r#"{"preset":"unknown"}"#,
                r#"{"preset":123}"#,
                r#"{"reverb_wet":NaN}"#,
                r#"{"reverb_wet":Infinity}"#,
                r#"{"reverb_wet":0.56}"#,
                r#"{"reverb_wet":-0.01}"#,
                r#"{"delay_wet":0.46}"#,
                r#"{"echo_wet":0.46}"#,
                r#"{"echo_feedback":0.46}"#,
                r#"{"delay_feedback":0.16}"#,
                r#"{"reverb_room":0.19}"#,
                r#"{"reverb_room":0.91}"#,
                r#"{"reverb_damping":0.09}"#,
                r#"{"reverb_damping":0.81}"#,
                r#"{"eq_low_db":-9.1}"#,
                r#"{"eq_mid_db":6.1}"#,
                r#"{"eq_high_db":"2.0"}"#,
                r#"{"hpf_hz":59}"#,
                r#"{"hpf_hz":141}"#,
                r#"{"delay_time_ms":79}"#,
                r#"{"delay_time_ms":161}"#,
                r#"{"echo_time_ms":179}"#,
                r#"{"echo_time_ms":351}"#,
                r#"{"fx_bypass":"true"}"#,
                r#"{"selected_slot":"reverb"}"#,
                r#"{"reverb_wet":0.30,"echo_feedback":0.99}"#, // partial invalid must be all-or-nothing
            ] {
                let req = axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/audio/fx")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(bad))
                    .unwrap();
                let resp = app.clone().oneshot(req).await.unwrap();
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "bad={bad}");
                assert_eq!(
                    audio.control.fx_version(),
                    prev_version,
                    "fx_version mutated by {bad}"
                );
                assert_eq!(
                    cfg_ref.lock().unwrap().fx,
                    prev_fx,
                    "fx config mutated by {bad}"
                );
            }
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_audio_fx_custom_label_noop_roundtrip_and_preset_override_precedence() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (state, dir) = test_audio_state("post_fx_precedence");
        let audio = state.audio.clone();
        let app = audio_router(state);

        rt.block_on(async {
            // 0) OPTIONS /api/audio/fx CORS preflight -> 204 No Content with ACAO + PNA
            let preflight = axum::http::Request::builder()
                .method("OPTIONS")
                .uri("/api/audio/fx")
                .header(header::ORIGIN, "http://tauri.localhost")
                .body(axum::body::Body::empty())
                .unwrap();
            let pre_resp = app.clone().oneshot(preflight).await.unwrap();
            assert_eq!(pre_resp.status(), StatusCode::NO_CONTENT);
            assert_eq!(
                pre_resp
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .and_then(|v| v.to_str().ok()),
                Some("http://tauri.localhost")
            );

            // 1) Precedence: preset "hall" + manual override "reverb_wet": 0.50 in same payload.
            // Rule: hall baseline applied first (reverb_room=0.72, echo_time_ms=250, eq_mid_db=2.0),
            // then manual reverb_wet=0.50 overrides hall's 0.34, final label becomes "custom", and persists.
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    r#"{"preset":"hall","reverb_wet":0.50}"#,
                ))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["fx"]["preset"], "custom");
            let p = audio.control.load_fx_params();
            assert!((p.reverb_wet - 0.50).abs() < 1e-5, "manual override must win over hall 0.34");
            assert!((p.reverb_room - 0.72).abs() < 1e-5, "hall baseline room must be applied");
            assert_eq!(p.echo_time_ms, 250, "hall baseline echo_time_ms must be applied");
            assert!((p.eq_mid_db - 2.0).abs() < 1e-5, "hall baseline eq_mid_db must be applied");
            assert!(dir.join(crate::audio::AUDIO_FILENAME).exists());

            // 2) GET /api/audio/fx returns preset "custom"; round-tripping full GET body back to POST must be 200 OK.
            let _ = std::fs::remove_file(dir.join(crate::audio::AUDIO_FILENAME));
            let get_req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/audio/fx")
                .body(axum::body::Body::empty())
                .unwrap();
            let get_resp = app.clone().oneshot(get_req).await.unwrap();
            assert_eq!(get_resp.status(), StatusCode::OK);
            let get_body = axum::body::to_bytes(get_resp.into_body(), 1024 * 64)
                .await
                .unwrap();
            let rt_req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(get_body))
                .unwrap();
            let rt_resp = app.clone().oneshot(rt_req).await.unwrap();
            assert_eq!(rt_resp.status(), StatusCode::OK, "round-trip GET -> POST with preset=custom must not 400");

            // 3) Standalone {"preset":"custom"} is a no-op label (200 OK, preserves DSP params, no disk write).
            let noop_req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"preset":"custom"}"#))
                .unwrap();
            let noop_resp = app.clone().oneshot(noop_req).await.unwrap();
            assert_eq!(noop_resp.status(), StatusCode::OK);
            assert_eq!(audio.control.load_fx_params().echo_time_ms, 250);
            assert!((audio.control.load_fx_params().reverb_wet - 0.50).abs() < 1e-5);
            assert!(!dir.join(crate::audio::AUDIO_FILENAME).exists());

            // 4) {"preset":"custom","reverb_wet":0.30} keeps hall's other values and only updates reverb_wet.
            let combo_req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/audio/fx")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    r#"{"preset":"custom","reverb_wet":0.30}"#,
                ))
                .unwrap();
            let combo_resp = app.oneshot(combo_req).await.unwrap();
            assert_eq!(combo_resp.status(), StatusCode::OK);
            let p2 = audio.control.load_fx_params();
            assert!((p2.reverb_wet - 0.30).abs() < 1e-5);
            assert_eq!(p2.echo_time_ms, 250);
            assert!((p2.reverb_room - 0.72).abs() < 1e-5);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
