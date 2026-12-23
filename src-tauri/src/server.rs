use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Query, State},
    response::Html,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;

use crate::yt_search::{search_youtube, SearchResult};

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

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let router = Router::new()
        .route("/", get(serve_remote_html))
        .route("/api/search", get(handle_search))
        .route("/api/status", get(handle_status))
        .route("/api/action", post(handle_action))
        .route("/internal/add-song", post(handle_internal_add_song))
        .route("/internal/song-ended", post(handle_internal_song_ended))
        .fallback_service(ServeDir::new(assets_dir))
        .layer(cors)
        .with_state(state);

    let _ = std_listener.set_nonblocking(true);
    match tokio::net::TcpListener::from_std(std_listener) {
        Ok(listener) => {
            if let Ok(addr) = listener.local_addr() {
                println!("Server Remote Rust (Axum): http://{addr}");
            }
            let _ = axum::serve(listener, router).await;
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
) -> Json<Value> {
    match body.action.as_str() {
        "add-song" => {
            let _ = state.app.emit_to("controller-ui", "remote-add-song", body.payload);
        }
        "control" => {
            if body.payload.as_str() == Some("next") {
                let _ = state.app.emit_to("controller-ui", "remote-next-song", ());
            } else if let Some(cmd) = body.payload.as_str() {
                crate::apply_player_control(&state.app, &state.shared, cmd);
            }
        }
        "move-song" => {
            let _ = state.app.emit_to("controller-ui", "remote-move-song", body.payload);
        }
        "delete-song" => {
            let _ = state.app.emit_to("controller-ui", "remote-delete-song", body.payload);
        }
        _ => {}
    }
    Json(json!({ "success": true }))
}

async fn handle_internal_add_song(
    State(state): State<ServerState>,
    Json(song): Json<QueueItem>,
) -> Json<Value> {
    let _ = state.app.emit_to("controller-ui", "remote-add-song", song);
    Json(json!({ "ok": true }))
}

async fn handle_internal_song_ended(State(state): State<ServerState>) -> Json<Value> {
    let _ = state.app.emit_to("controller-ui", "song-ended", ());
    Json(json!({ "ok": true }))
}
