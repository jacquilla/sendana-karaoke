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

impl SharedState {
    pub fn add_song(&mut self, item: QueueItem) -> bool {
        if !is_valid_video_id(&item.id) {
            return false;
        }
        if let Some(last) = self.queue.last() {
            if last.id == item.id {
                return false;
            }
        }
        self.queue.push(item);
        true
    }

    pub fn delete_song(&mut self, index: usize) -> Option<QueueItem> {
        if index < self.queue.len() {
            Some(self.queue.remove(index))
        } else {
            None
        }
    }

    pub fn move_song(&mut self, index: usize, dir: i64) -> bool {
        if index == 0 || index >= self.queue.len() {
            return false;
        }
        let target = if dir < 0 {
            index.saturating_sub(1)
        } else {
            index + 1
        };
        if target == 0 || target >= self.queue.len() {
            return false;
        }
        self.queue.swap(index, target);
        true
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
    }

    pub fn pop_current(&mut self) -> Option<QueueItem> {
        if !self.queue.is_empty() {
            Some(self.queue.remove(0))
        } else {
            None
        }
    }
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
    let (remote_title, append_karaoke_suffix, dj_videos) = {
        let cfg = config.lock().unwrap();
        (
            cfg.remote_title.clone(),
            cfg.append_karaoke_suffix,
            cfg.list_dj_videos(),
        )
    };
    StatusResponse {
        queue,
        volume,
        pitch,
        remote_title,
        append_karaoke_suffix,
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
    sse_tx: broadcast::Sender<String>,
    assets_dir: PathBuf,
    data_dir: PathBuf,
    std_listener: std::net::TcpListener,
) {
    let media_dir = AppConfig::media_dir(&data_dir);
    let _ = std::fs::create_dir_all(&media_dir);

    let state = ServerState {
        app,
        shared,
        config,
        theme,
        sse_tx,
        assets_dir: assets_dir.clone(),
        data_dir,
    };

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
        .with_state(state);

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

async fn serve_remote_html(State(state): State<ServerState>) -> Html<String> {
    let path = state.assets_dir.join("remote.html");
    let content = tokio::fs::read_to_string(path)
        .await
        .unwrap_or_else(|_| "<h1>remote.html not found</h1>".to_string());
    Html(content)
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

async fn handle_media_dj_video(
    AxumPath(filename): AxumPath<String>,
    State(state): State<ServerState>,
    req: axum::extract::Request,
) -> Response {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let dj_dir = {
        state.config.lock().unwrap().dj_video_dir.trim().to_string()
    };
    if dj_dir.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = PathBuf::from(&dj_dir).join(&filename);
    let valid_ext = path
        .extension()
        .and_then(|s| s.to_str())
        .and_then(normalize_video_ext)
        .is_some();
    if !valid_ext || !path.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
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
                let app_h = state.app.clone();
                let shared_ref = state.shared.clone();
                let song_id = vid;
                tokio::spawn(async move {
                    if let Ok(resolved) = crate::yt_search::fetch_video_title(&song_id).await {
                        {
                            let mut guard = shared_ref.lock().unwrap();
                            for item in &mut guard.queue {
                                if item.id == song_id && item.title == "Mengambil info..." {
                                    item.title = resolved.clone();
                                }
                            }
                        }
                        let _ = app_h.emit_to(
                            "controller-ui",
                            "video-title-resolved",
                            json!({ "id": song_id, "title": resolved }),
                        );
                    }
                });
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
        let app_h = state.app.clone();
        let shared_ref = state.shared.clone();
        let song_id = vid;
        tokio::spawn(async move {
            if let Ok(resolved) = crate::yt_search::fetch_video_title(&song_id).await {
                {
                    let mut guard = shared_ref.lock().unwrap();
                    for item in &mut guard.queue {
                        if item.id == song_id && item.title == "Mengambil info..." {
                            item.title = resolved.clone();
                        }
                    }
                }
                let _ = app_h.emit_to(
                    "controller-ui",
                    "video-title-resolved",
                    json!({ "id": song_id, "title": resolved }),
                );
            }
        });
    }

    let mut resp = Json(json!({ "ok": true })).into_response();
    attach_cors_pna(&req_headers, resp.headers_mut(), ALLOWED_YT_ORIGINS, "Content-Type");
    resp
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
    fn shared_state_queue_operations() {
        let mut state = SharedState::default();
        assert!(state.add_song(QueueItem {
            id: "dQw4w9WgXcQ".to_string(),
            title: "Song 1".to_string(),
        }));
        // Duplicate tail rejected
        assert!(!state.add_song(QueueItem {
            id: "dQw4w9WgXcQ".to_string(),
            title: "Song 1 duplicate".to_string(),
        }));
        // Invalid ID rejected
        assert!(!state.add_song(QueueItem {
            id: "bad".to_string(),
            title: "Bad".to_string(),
        }));

        assert!(state.add_song(QueueItem {
            id: "abcdef12345".to_string(),
            title: "Song 2".to_string(),
        }));
        assert!(state.add_song(QueueItem {
            id: "uvwxyz67890".to_string(),
            title: "Song 3".to_string(),
        }));
        assert_eq!(state.queue.len(), 3);

        // Move song 2 down
        assert!(state.move_song(1, 1));
        assert_eq!(state.queue[2].id, "abcdef12345");

        // Delete song at index 1
        let deleted = state.delete_song(1);
        assert_eq!(deleted.unwrap().id, "uvwxyz67890");
        assert_eq!(state.queue.len(), 2);

        // Pop current
        let popped = state.pop_current();
        assert_eq!(popped.unwrap().id, "dQw4w9WgXcQ");
        assert_eq!(state.queue.len(), 1);

        state.clear_queue();
        assert!(state.queue.is_empty());
    }
}
