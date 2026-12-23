use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{
    extract::{ConnectInfo, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tower_http::services::ServeFile;

use crate::yt_search::{search_youtube, SearchResult};

pub const ALLOWED_YT_ORIGINS: &[&str] = &[
    "https://www.youtube.com",
    "https://m.youtube.com",
    "https://youtube.com",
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
    pub assets_dir: PathBuf,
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
}

async fn add_cache_control(req: axum::extract::Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| HeaderValue::from_static("public, max-age=3600"));
    resp
}

fn attach_yt_pna_headers(req_headers: &HeaderMap, resp_headers: &mut HeaderMap) {
    if let Some(origin) = req_headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if ALLOWED_YT_ORIGINS.contains(&origin) {
            if let Ok(hv) = HeaderValue::from_str(origin) {
                resp_headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
                resp_headers.insert(
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    HeaderValue::from_static("POST, GET, OPTIONS"),
                );
                resp_headers.insert(
                    header::ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static("Content-Type"),
                );
                resp_headers.insert(
                    header::HeaderName::from_static("access-control-allow-private-network"),
                    HeaderValue::from_static("true"),
                );
            }
        }
    }
}

async fn handle_internal_preflight(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req_headers: HeaderMap,
) -> Response {
    if !addr.ip().is_loopback() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    attach_yt_pna_headers(&req_headers, resp.headers_mut());
    resp
}

pub async fn start_http_server(
    app: AppHandle,
    shared: Arc<Mutex<SharedState>>,
    assets_dir: PathBuf,
    std_listener: std::net::TcpListener,
) {
    let state = ServerState {
        app,
        shared,
        assets_dir: assets_dir.clone(),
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
        .route("/api/action", post(handle_action))
        .route(
            "/internal/add-song",
            post(handle_internal_add_song).options(handle_internal_preflight),
        )
        .route(
            "/internal/song-ended",
            post(handle_internal_song_ended).options(handle_internal_preflight),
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

async fn handle_search(Query(params): Query<SearchQuery>) -> Json<Vec<SearchResult>> {
    let q = params.q.unwrap_or_default();
    if q.trim().is_empty() {
        return Json(Vec::new());
    }
    Json(search_youtube(&q).await)
}

async fn handle_status(State(state): State<ServerState>) -> Json<StatusResponse> {
    let guard = state.shared.lock().unwrap();
    Json(StatusResponse {
        queue: guard.queue.clone(),
        volume: guard.volume,
    })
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
    attach_yt_pna_headers(&req_headers, resp.headers_mut());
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
    attach_yt_pna_headers(&req_headers, resp.headers_mut());
    resp
}
