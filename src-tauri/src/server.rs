use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tower_http::services::{ServeDir, ServeFile};

use crate::config::{normalize_image_ext, normalize_video_ext, AppConfig};
use crate::yt_search::search_youtube;

const MAX_IDLE_VIDEO_BYTES: usize = 200 * 1024 * 1024; // 200 MB
const MAX_VENUE_LOGO_BYTES: usize = 10 * 1024 * 1024; // 10 MB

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
        "next" | "toggle-pause" | "restart" | "vol-up" | "vol-down" | "idle" => true,
        _ => cmd
            .strip_prefix("set-vol:")
            .and_then(|v| v.parse::<u8>().ok())
            .is_some_and(|v| v <= 100),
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
}

#[derive(Clone)]
pub struct ServerState {
    pub app: AppHandle,
    pub shared: Arc<Mutex<SharedState>>,
    pub config: Arc<Mutex<AppConfig>>,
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
    remote_title: String,
    append_karaoke_suffix: bool,
}

#[derive(Serialize)]
struct PlayerStateResponse {
    volume: u8,
    next_song: String,
    venue_name: String,
    has_venue_logo: bool,
    next_banner_secs: u32,
    end_trigger_secs: u32,
    media_version: u64,
}

async fn add_cache_control(req: axum::extract::Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| HeaderValue::from_static("public, max-age=3600"));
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
        .route_service(
            "/remote-bg.png",
            ServeFile::new(assets_dir.join("remote-bg.png")),
        )
        .route_service("/pad.jpeg", ServeFile::new(assets_dir.join("pad.jpeg")))
        .route_service("/skin.png", ServeFile::new(assets_dir.join("skin.png")))
        .route_service("/bg.mp4", ServeFile::new(assets_dir.join("bg.mp4")))
        .layer(middleware::from_fn(add_cache_control));

    let router = Router::new()
        .route("/", get(serve_remote_html))
        .route("/api/search", get(handle_search))
        .route("/api/status", get(handle_status))
        .route(
            "/api/player-state",
            get(handle_player_state).options(handle_yt_preflight),
        )
        .route("/api/action", post(handle_action))
        .route("/media/idle-video", get(handle_media_idle_video))
        .route("/media/venue-logo", get(handle_media_venue_logo))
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

async fn handle_search(Query(params): Query<SearchQuery>) -> Response {
    let q = params.q.unwrap_or_default();
    if q.trim().is_empty() {
        return Json(Vec::<Value>::new()).into_response();
    }
    match search_youtube(&q).await {
        Ok(results) => Json(results).into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn handle_status(State(state): State<ServerState>) -> Json<StatusResponse> {
    let (queue, volume) = {
        let guard = state.shared.lock().unwrap();
        (guard.queue.clone(), guard.volume)
    };
    let (remote_title, append_karaoke_suffix) = {
        let cfg = state.config.lock().unwrap();
        (cfg.remote_title.clone(), cfg.append_karaoke_suffix)
    };
    Json(StatusResponse {
        queue,
        volume,
        remote_title,
        append_karaoke_suffix,
    })
}

async fn handle_player_state(
    req_headers: HeaderMap,
    State(state): State<ServerState>,
) -> Response {
    let (volume, next_song) = {
        let guard = state.shared.lock().unwrap();
        let next = guard.queue.get(1).map(|q| q.title.clone()).unwrap_or_default();
        (guard.volume, next)
    };
    let (venue_name, has_venue_logo, next_banner_secs, end_trigger_secs, media_version) = {
        let cfg = state.config.lock().unwrap();
        (
            cfg.venue_name.clone(),
            cfg.has_venue_logo(&state.data_dir, &state.assets_dir),
            cfg.next_banner_secs,
            cfg.end_trigger_secs,
            cfg.media_version,
        )
    };
    let mut resp = Json(PlayerStateResponse {
        volume,
        next_song,
        venue_name,
        has_venue_logo,
        next_banner_secs,
        end_trigger_secs,
        media_version,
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
        Some(name) if AppConfig::media_dir(&state.data_dir).join(&name).exists() => {
            format!("/custom-media/{name}?v={version}")
        }
        _ => format!("/bg.mp4?v={version}"),
    };
    let mut resp = Redirect::temporary(&target).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn handle_media_venue_logo(State(state): State<ServerState>) -> Response {
    let (custom_logo, version) = {
        let cfg = state.config.lock().unwrap();
        (cfg.venue_logo.clone(), cfg.media_version)
    };
    let target = match custom_logo {
        Some(s) if s.is_empty() => return StatusCode::NOT_FOUND.into_response(),
        Some(name) if AppConfig::media_dir(&state.data_dir).join(&name).exists() => {
            format!("/custom-media/{name}?v={version}")
        }
        _ => format!("/sendana-logo.png?v={version}"),
    };
    let mut resp = Redirect::temporary(&target).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn remove_prefixed_media(media_dir: &PathBuf, prefix: &str) {
    if let Ok(entries) = std::fs::read_dir(media_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with(prefix) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

async fn handle_upload_idle_video(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    body: Bytes,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ext_raw = req_headers
        .get("x-file-ext")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("mp4");
    let Some(ext) = normalize_video_ext(ext_raw) else {
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Format video tidak didukung. Gunakan MP4, WebM, MOV, atau M4V." })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    };
    if body.is_empty() {
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "File video kosong." })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    }

    let media_dir = AppConfig::media_dir(&state.data_dir);
    let _ = tokio::fs::create_dir_all(&media_dir).await;
    remove_prefixed_media(&media_dir, "idle-video.");
    let filename = format!("idle-video.{ext}");
    let dest = media_dir.join(&filename);
    if let Err(e) = tokio::fs::write(&dest, &body).await {
        let mut resp = (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Gagal menyimpan video: {e}") })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    }

    let updated = {
        let mut cfg = state.config.lock().unwrap();
        cfg.idle_video = Some(filename);
        cfg.media_version = cfg.media_version.wrapping_add(1);
        let _ = cfg.save(&state.data_dir);
        cfg.clone()
    };
    let _ = state.app.emit_to("controller-ui", "config-updated", &updated);
    let _ = state.app.emit_to("player-ui", "config-updated", &updated);

    let mut resp = Json(json!({ "success": true, "config": updated })).into_response();
    attach_cors_pna(
        &req_headers,
        resp.headers_mut(),
        ALLOWED_APP_ORIGINS,
        "Content-Type, X-File-Ext",
    );
    resp
}

async fn handle_upload_venue_logo(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
    State(state): State<ServerState>,
    body: Bytes,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ext_raw = req_headers
        .get("x-file-ext")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("png");
    let Some(ext) = normalize_image_ext(ext_raw) else {
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Format gambar tidak didukung. Gunakan PNG, JPG, WEBP, atau GIF." })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    };
    if body.is_empty() {
        let mut resp = (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "File logo kosong." })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    }

    let media_dir = AppConfig::media_dir(&state.data_dir);
    let _ = tokio::fs::create_dir_all(&media_dir).await;
    remove_prefixed_media(&media_dir, "venue-logo.");
    let filename = format!("venue-logo.{ext}");
    let dest = media_dir.join(&filename);
    if let Err(e) = tokio::fs::write(&dest, &body).await {
        let mut resp = (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Gagal menyimpan logo: {e}") })),
        )
            .into_response();
        attach_cors_pna(
            &req_headers,
            resp.headers_mut(),
            ALLOWED_APP_ORIGINS,
            "Content-Type, X-File-Ext",
        );
        return resp;
    }

    let updated = {
        let mut cfg = state.config.lock().unwrap();
        cfg.venue_logo = Some(filename);
        cfg.media_version = cfg.media_version.wrapping_add(1);
        let _ = cfg.save(&state.data_dir);
        cfg.clone()
    };
    let _ = state.app.emit_to("controller-ui", "config-updated", &updated);
    let _ = state.app.emit_to("player-ui", "config-updated", &updated);

    let mut resp = Json(json!({ "success": true, "config": updated })).into_response();
    attach_cors_pna(
        &req_headers,
        resp.headers_mut(),
        ALLOWED_APP_ORIGINS,
        "Content-Type, X-File-Ext",
    );
    resp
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
            let _ = state.app.emit_to(
                "controller-ui",
                "remote-add-song",
                QueueItem {
                    id: id.to_string(),
                    title,
                },
            );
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
    let _ = state.app.emit_to(
        "controller-ui",
        "remote-add-song",
        QueueItem {
            id: song.id,
            title,
        },
    );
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
}
