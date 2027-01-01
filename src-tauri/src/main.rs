#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adguard;
mod audio;
mod config;
mod scripts;
mod server;
mod updater;
mod yt_search;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewBuilder, WebviewUrl,
    WindowBuilder,
};

use crate::audio::{
    merge_audio_config_preserving_live, stream_params_changed, AudioConfig, AudioEngine,
    AudioMeterSnapshot, DeviceInfo, VocalFxConfig, MAX_GAIN,
};
use crate::config::{format_window_title, AppConfig, StageVisualState, ThemeConfig};
use crate::scripts::{controller_browse_init_script, player_yt_init_script};
use crate::server::{
    apply_vocal_fx_patch_value, broadcast_status, is_valid_video_id, start_http_server, QueueItem,
    SharedState,
};

const DEFAULT_PORT: u16 = 3000;
const PORT_RETRY_RANGE: u16 = 10;

struct AppState {
    shared: Arc<Mutex<SharedState>>,
    config: Arc<Mutex<AppConfig>>,
    theme: Arc<Mutex<ThemeConfig>>,
    audio: Arc<AudioEngine>,
    audio_config: Arc<Mutex<AudioConfig>>,
    sse_tx: tokio::sync::broadcast::Sender<String>,
    data_dir: PathBuf,
    actual_port: u16,
}

fn resolve_assets_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("remote.html").exists() {
                return dir.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for candidate in [
            cwd.join("public"),
            cwd.clone(),
            cwd.parent().map(|p| p.join("public")).unwrap_or_default(),
        ] {
            if !candidate.as_os_str().is_empty() && candidate.join("remote.html").exists() {
                return candidate;
            }
        }
    }
    PathBuf::from("public")
}

fn get_local_ip() -> String {
    local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

fn bind_http_server(preferred_port: u16) -> Result<(std::net::TcpListener, u16), String> {
    let start = if preferred_port < 1024 {
        DEFAULT_PORT
    } else {
        preferred_port
    };
    let end = start.saturating_add(PORT_RETRY_RANGE);
    let mut last_err = String::new();
    for port in start..=end {
        match std::net::TcpListener::bind(format!("0.0.0.0:{port}")) {
            Ok(listener) => return Ok((listener, port)),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!(
        "Gagal bind port {start}-{end} untuk server HTTP lokal: {last_err}"
    ))
}

pub fn apply_player_control(app: &AppHandle, shared: &Arc<Mutex<SharedState>>, action: &str) {
    if action == "idle" {
        if let Some(yt) = app.get_webview("yt-player") {
            let _ = yt.eval("window.location.href = 'about:blank';");
            let _ = yt.set_position(LogicalPosition::new(-10000.0, -10000.0));
        }
        let _ = app.emit_to("player-ui", "control-player", "idle");
        return;
    }

    let mut new_vol: Option<u8> = None;
    let mut new_pitch: Option<i8> = None;
    {
        let mut guard = shared.lock().unwrap();
        if action == "vol-up" {
            guard.volume = (guard.volume + 5).min(100);
            new_vol = Some(guard.volume);
        } else if action == "vol-down" {
            guard.volume = guard.volume.saturating_sub(5);
            new_vol = Some(guard.volume);
        } else if let Some(val_str) = action.strip_prefix("set-vol:") {
            if let Ok(v) = val_str.parse::<u8>() {
                guard.volume = v.min(100);
                new_vol = Some(guard.volume);
            }
        } else if action == "pitch-up" {
            guard.pitch = (guard.pitch + 1).clamp(-6, 6);
            new_pitch = Some(guard.pitch);
        } else if action == "pitch-down" {
            guard.pitch = (guard.pitch - 1).clamp(-6, 6);
            new_pitch = Some(guard.pitch);
        } else if action == "pitch-reset" {
            guard.pitch = 0;
            new_pitch = Some(0);
        } else if let Some(val_str) = action.strip_prefix("set-pitch:") {
            if let Ok(p) = val_str.parse::<i8>() {
                guard.pitch = p.clamp(-6, 6);
                new_pitch = Some(guard.pitch);
            }
        }
    }

    if let Some(vol) = new_vol {
        let vol_f = (vol as f64) / 100.0;
        let _ = app.emit_to("controller-ui", "volume-updated", vol);
        if let Some(yt) = app.get_webview("yt-player") {
            let js = format!(
                "window.__SENDANA_VOL = {vol_f}; var v = document.querySelector('video'); if(v) v.volume = {vol_f};"
            );
            let _ = yt.eval(&js);
        }
        return;
    }

    if let Some(pitch) = new_pitch {
        let _ = app.emit_to("controller-ui", "pitch-updated", pitch);
        if let Some(yt) = app.get_webview("yt-player") {
            let js = format!(
                "window.__SENDANA_PITCH = {pitch}; if (window.__SENDANA_SET_PITCH) window.__SENDANA_SET_PITCH({pitch});"
            );
            let _ = yt.eval(&js);
        }
        return;
    }

    if let Some(yt) = app.get_webview("yt-player") {
        match action {
            "toggle-pause" => {
                let _ = yt.eval("var v = document.querySelector('video'); if(v) { if(v.paused) v.play(); else v.pause(); }");
            }
            "restart" => {
                let _ = yt.eval("var v = document.querySelector('video'); if(v) { v.currentTime = 0; v.play(); }");
            }
            _ => {}
        }
    }
}

#[tauri::command]
fn get_server_ip(state: tauri::State<'_, AppState>) -> String {
    format!("http://{}:{}", get_local_ip(), state.actual_port)
}

#[tauri::command]
fn get_server_port(state: tauri::State<'_, AppState>) -> u16 {
    state.actual_port
}

pub fn emit_config_updated(app: &AppHandle, cfg: &AppConfig) {
    let _ = app.emit_to("controller-ui", "config-updated", cfg);
    let _ = app.emit_to("player-ui", "config-updated", cfg);
}

#[tauri::command]
fn get_config(state: tauri::State<'_, AppState>) -> AppConfig {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
fn save_config(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    mut new_config: AppConfig,
) -> Result<AppConfig, String> {
    new_config.sanitize();
    let updated = {
        let mut cfg = state.config.lock().unwrap();
        // Preserve server-managed uploaded media fields so text edits cannot clobber them.
        new_config.idle_video = cfg.idle_video.clone();
        new_config.venue_logo = cfg.venue_logo.clone();
        new_config.media_version = cfg.media_version;
        new_config.save(&state.data_dir)?;
        *cfg = new_config;
        cfg.clone()
    };
    if let Some(win) = app.get_window("controller") {
        let _ = win.set_title(&format_window_title(&updated.venue_name, "Control Station"));
    }
    if let Some(win) = app.get_window("player") {
        let _ = win.set_title(&format_window_title(&updated.venue_name, "Player Stage"));
    }
    emit_config_updated(&app, &updated);
    broadcast_status(&state.shared, &state.config, &state.sse_tx);
    Ok(updated)
}

#[tauri::command]
fn reset_idle_video(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<AppConfig, String> {
    let media_dir = AppConfig::media_dir(&state.data_dir);
    let updated = {
        let mut cfg = state.config.lock().unwrap();
        if let Some(old) = cfg.idle_video.take() {
            let _ = std::fs::remove_file(media_dir.join(old));
        }
        cfg.media_version = cfg.media_version.wrapping_add(1);
        cfg.save(&state.data_dir)?;
        cfg.clone()
    };
    emit_config_updated(&app, &updated);
    Ok(updated)
}

#[tauri::command]
fn set_venue_logo_mode(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    mode: String,
) -> Result<AppConfig, String> {
    let media_dir = AppConfig::media_dir(&state.data_dir);
    let updated = {
        let mut cfg = state.config.lock().unwrap();
        match mode.as_str() {
            "default" => {
                if let Some(old) = cfg.venue_logo.take() {
                    if !old.is_empty() {
                        let _ = std::fs::remove_file(media_dir.join(old));
                    }
                }
            }
            "none" => {
                if let Some(old) = cfg.venue_logo.replace(String::new()) {
                    if !old.is_empty() {
                        let _ = std::fs::remove_file(media_dir.join(old));
                    }
                }
            }
            _ => return Err("Mode logo tidak valid".to_string()),
        }
        cfg.media_version = cfg.media_version.wrapping_add(1);
        cfg.save(&state.data_dir)?;
        cfg.clone()
    };
    emit_config_updated(&app, &updated);
    Ok(updated)
}

#[tauri::command]
fn get_theme_config(state: tauri::State<'_, AppState>) -> ThemeConfig {
    state.theme.lock().unwrap().clone()
}

#[tauri::command]
fn save_theme_config(
    state: tauri::State<'_, AppState>,
    mut new_theme: ThemeConfig,
) -> Result<ThemeConfig, String> {
    new_theme.sanitize();
    let updated = {
        let mut theme = state.theme.lock().unwrap();
        // Preserve server-managed uploaded asset filenames
        new_theme.bg_asset = theme.bg_asset.clone();
        new_theme.deck_asset = theme.deck_asset.clone();
        new_theme.logo_asset = theme.logo_asset.clone();
        new_theme.asset_version = theme.asset_version;
        new_theme.save(&state.data_dir)?;
        *theme = new_theme;
        theme.clone()
    };
    Ok(updated)
}

#[tauri::command]
fn delete_theme_asset(
    state: tauri::State<'_, AppState>,
    slot: String,
) -> Result<ThemeConfig, String> {
    let media_dir = AppConfig::media_dir(&state.data_dir);
    let updated = {
        let mut theme = state.theme.lock().unwrap();
        let old = match slot.as_str() {
            "bg" => theme.bg_asset.take(),
            "deck" => theme.deck_asset.take(),
            "logo" => theme.logo_asset.take(),
            _ => return Err("Slot aset tema tidak valid".to_string()),
        };
        if let Some(name) = old {
            let _ = std::fs::remove_file(media_dir.join(name));
        }
        theme.asset_version = theme.asset_version.wrapping_add(1);
        theme.save(&state.data_dir)?;
        theme.clone()
    };
    Ok(updated)
}

#[tauri::command]
fn reset_theme_config(state: tauri::State<'_, AppState>) -> Result<ThemeConfig, String> {
    let media_dir = AppConfig::media_dir(&state.data_dir);
    let updated = {
        let mut theme = state.theme.lock().unwrap();
        for old in [
            theme.bg_asset.take(),
            theme.deck_asset.take(),
            theme.logo_asset.take(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = std::fs::remove_file(media_dir.join(old));
        }
        let next_ver = theme.asset_version.wrapping_add(1);
        *theme = ThemeConfig {
            asset_version: next_ver,
            ..Default::default()
        };
        theme.save(&state.data_dir)?;
        theme.clone()
    };
    Ok(updated)
}

#[tauri::command]
async fn get_audio_devices() -> Vec<DeviceInfo> {
    tokio::task::spawn_blocking(audio::enumerate_devices)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn get_audio_config(state: tauri::State<'_, AppState>) -> AudioConfig {
    let mut cfg = state.audio_config.lock().unwrap().clone();
    cfg.vocal_gain = state.audio.control.gain();
    cfg.vocal_mute = state.audio.control.mute();
    cfg
}

#[tauri::command]
fn save_audio_config(
    state: tauri::State<'_, AppState>,
    new_config: AudioConfig,
) -> Result<AudioConfig, String> {
    let live_gain = state.audio.control.gain();
    let live_mute = state.audio.control.mute();
    let (updated, needs_reload) = {
        let mut cfg = state.audio_config.lock().unwrap();
        let merged = merge_audio_config_preserving_live(&cfg, new_config, live_gain, live_mute);
        let needs_reload = stream_params_changed(&cfg, &merged);
        merged.save(&state.data_dir)?;
        state.audio.control.apply_fx(&merged.fx);
        *cfg = merged;
        (cfg.clone(), needs_reload)
    };
    state.audio.control.set_gain(updated.vocal_gain);
    state.audio.control.set_mute(updated.vocal_mute);
    if needs_reload {
        state.audio.reload_config(updated.clone());
    }
    Ok(updated)
}

#[tauri::command]
fn set_vocal_mixer(
    state: tauri::State<'_, AppState>,
    vocal_gain: Option<f32>,
    vocal_mute: Option<bool>,
) -> Result<serde_json::Value, String> {
    if let Some(g) = vocal_gain {
        if !g.is_finite() || !(0.0..=MAX_GAIN).contains(&g) {
            return Err("vocal_gain harus finite dalam rentang 0.0..=1.5".to_string());
        }
        state.audio.control.set_gain(g);
    }
    if let Some(m) = vocal_mute {
        state.audio.control.set_mute(m);
    }
    Ok(serde_json::json!({
        "vocal_gain": state.audio.control.gain(),
        "vocal_mute": state.audio.control.mute(),
    }))
}

#[tauri::command]
fn get_audio_status(state: tauri::State<'_, AppState>) -> AudioMeterSnapshot {
    state.audio.snapshot_meter()
}

#[tauri::command]
fn get_vocal_fx(state: tauri::State<'_, AppState>) -> VocalFxConfig {
    state.audio_config.lock().unwrap().fx.clone()
}

#[tauri::command]
fn set_vocal_fx(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    patch: serde_json::Value,
) -> Result<VocalFxConfig, String> {
    apply_vocal_fx_patch_value(
        &state.audio,
        &state.audio_config,
        &state.sse_tx,
        &state.data_dir,
        Some(&app),
        &patch,
    )
}

#[tauri::command]
fn sync_queue(app: AppHandle, state: tauri::State<'_, AppState>, queue: Vec<QueueItem>) {
    let next_title = queue.get(1).map(|q| q.title.clone()).unwrap_or_default();
    {
        let mut guard = state.shared.lock().unwrap();
        guard.queue = queue;
    }
    broadcast_status(&state.shared, &state.config, &state.sse_tx);
    if let Some(yt) = app.get_webview("yt-player") {
        let escaped = serde_json::to_string(&next_title).unwrap_or_else(|_| "\"\"".to_string());
        let _ = yt.eval(format!("window.__SENDANA_NEXT_SONG = {escaped};"));
    }
}

pub fn apply_stage_visual(
    app: &AppHandle,
    shared: &Arc<Mutex<SharedState>>,
    config: &Arc<Mutex<AppConfig>>,
    sse_tx: &tokio::sync::broadcast::Sender<String>,
    mut next_visual: StageVisualState,
) -> StageVisualState {
    next_visual.sanitize();
    let (dj_mode, has_active_song) = {
        let mut guard = shared.lock().unwrap();
        guard.visual = next_visual.clone();
        (guard.visual.dj_mode, !guard.queue.is_empty())
    };

    if let Some(yt) = app.get_webview("yt-player") {
        if dj_mode {
            // Keep YouTube audio playing in background while hiding its video layer
            let _ = yt.set_position(LogicalPosition::new(-10000.0, -10000.0));
        } else if has_active_song {
            let _ = yt.set_position(LogicalPosition::new(0.0, 0.0));
            sync_player_webview_sizes(app);
        }
        if let Ok(vis_json) = serde_json::to_string(&next_visual) {
            let js = format!(
                "if (window.__SENDANA_STATE) {{ window.__SENDANA_STATE.visual = {vis_json}; if (window.__SENDANA_APPLY_VISUAL) window.__SENDANA_APPLY_VISUAL(); }}"
            );
            let _ = yt.eval(&js);
        }
    }

    let _ = app.emit_to("player-ui", "visual-updated", &next_visual);
    let _ = app.emit_to("controller-ui", "visual-updated", &next_visual);
    broadcast_status(shared, config, sse_tx);
    next_visual
}

#[tauri::command]
fn get_stage_visual(state: tauri::State<'_, AppState>) -> StageVisualState {
    state.shared.lock().unwrap().visual.clone()
}

#[tauri::command]
fn set_stage_visual(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    visual: StageVisualState,
) -> StageVisualState {
    apply_stage_visual(&app, &state.shared, &state.config, &state.sse_tx, visual)
}

#[tauri::command]
fn list_dj_videos(state: tauri::State<'_, AppState>) -> Vec<String> {
    state.config.lock().unwrap().list_dj_videos()
}

#[tauri::command]
fn play_video(app: AppHandle, state: tauri::State<'_, AppState>, video_id: String) {
    if !is_valid_video_id(&video_id) {
        return;
    }
    let dj_mode = state.shared.lock().unwrap().visual.dj_mode;
    let _ = app.emit_to("player-ui", "play-video", &video_id);
    if let Some(player_win) = app.get_window("player") {
        if let Some(yt) = app.get_webview("yt-player") {
            if !dj_mode {
                if let Ok(size) = player_win.inner_size() {
                    let scale = player_win.scale_factor().unwrap_or(1.0);
                    let _ = yt.set_position(LogicalPosition::new(0.0, 0.0));
                    let _ = yt.set_size(LogicalSize::new(
                        size.width as f64 / scale,
                        size.height as f64 / scale,
                    ));
                }
            }
            let url = format!("https://www.youtube.com/watch?v={video_id}");
            let _ = yt.eval(format!("window.location.href = {url:?};"));
        }
    }
}

#[tauri::command]
fn control_player(app: AppHandle, state: tauri::State<'_, AppState>, action: String) {
    apply_player_control(&app, &state.shared, &action);
    broadcast_status(&state.shared, &state.config, &state.sse_tx);
}

#[tauri::command]
fn resize_browse_webview(app: AppHandle, x: f64, y: f64, width: f64, height: f64) {
    if let Some(wv) = app.get_webview("yt-browse") {
        let _ = wv.set_position(LogicalPosition::new(x, y));
        let _ = wv.set_size(LogicalSize::new(width.max(100.0), height.max(100.0)));
    }
}

fn sync_player_webview_sizes(app: &AppHandle) {
    if let Some(win) = app.get_window("player") {
        if let Ok(size) = win.inner_size() {
            let scale = win.scale_factor().unwrap_or(1.0);
            let w = size.width as f64 / scale;
            let h = size.height as f64 / scale;
            if let Some(ui) = app.get_webview("player-ui") {
                let _ = ui.set_size(LogicalSize::new(w, h));
            }
            if let Some(yt) = app.get_webview("yt-player") {
                let _ = yt.set_size(LogicalSize::new(w, h));
            }
        }
    }
}

fn find_secondary_monitor(app: &AppHandle, ref_win: &tauri::Window) -> Option<tauri::Monitor> {
    let monitors = ref_win.available_monitors().ok()?;
    if monitors.len() < 2 {
        return None;
    }
    let primary_pos = app
        .get_window("controller")
        .and_then(|w| w.current_monitor().ok().flatten())
        .or_else(|| ref_win.primary_monitor().ok().flatten())
        .map(|m| *m.position())
        .unwrap_or(tauri::PhysicalPosition::new(0, 0));

    monitors
        .into_iter()
        .find(|m| *m.position() != primary_pos)
}

fn position_player_on_secondary(app: &AppHandle, player_win: &tauri::Window) -> bool {
    if let Some(ext) = find_secondary_monitor(app, player_win) {
        let _ = player_win.set_fullscreen(false);
        let _ = player_win.set_position(*ext.position());
        let _ = player_win.set_size(*ext.size());
        let _ = player_win.set_fullscreen(true);
        sync_player_webview_sizes(app);
        return true;
    }
    false
}

#[tauri::command]
fn move_player_to_secondary(app: AppHandle) -> Result<String, String> {
    let player_win = app
        .get_window("player")
        .ok_or_else(|| "Jendela Player tidak ditemukan".to_string())?;
    if position_player_on_secondary(&app, &player_win) {
        Ok("Player dipindahkan ke layar eksternal (fullscreen).".to_string())
    } else {
        let is_fs = player_win.is_fullscreen().unwrap_or(false);
        let _ = player_win.set_fullscreen(!is_fs);
        sync_player_webview_sizes(&app);
        if is_fs {
            Ok("Layar eksternal tidak terdeteksi — mode windowed aktif.".to_string())
        } else {
            Ok("Layar eksternal tidak terdeteksi — fullscreen di layar utama.".to_string())
        }
    }
}

#[tauri::command]
async fn force_update_adblock() -> Result<usize, String> {
    adguard::force_update().await
}

#[tauri::command]
async fn get_video_title(video_id: String) -> Result<String, String> {
    crate::yt_search::fetch_video_title(&video_id).await
}

#[tauri::command]
async fn check_app_update() -> Result<updater::UpdateInfo, String> {
    updater::check_for_update().await
}

#[tauri::command]
async fn install_app_update(app: AppHandle, download_url: String) -> Result<String, String> {
    let path = updater::download_and_launch_installer(&download_url).await?;
    let exit_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        exit_handle.exit(0);
    });
    Ok(path)
}

fn extract_yt_video_id(url: &tauri::Url) -> Option<String> {
    if url.path() == "/watch" {
        for (k, v) in url.query_pairs() {
            if k == "v" && !v.is_empty() {
                return Some(v.into_owned());
            }
        }
    }
    if let Some(rest) = url.path().strip_prefix("/shorts/") {
        let id = rest.split('/').next().unwrap_or("");
        if id.len() >= 6 {
            return Some(id.to_string());
        }
    }
    None
}

fn build_yt_browse_url(default_query: &str) -> String {
    let trimmed = default_query.trim();
    let q = if trimmed.is_empty() { "karaoke" } else { trimmed };
    let mut url = tauri::Url::parse("https://m.youtube.com/results").expect("static valid url");
    url.query_pairs_mut().append_pair("search_query", q);
    url.into()
}

#[cfg(windows)]
fn attach_adblock_hook(webview: &tauri::Webview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2WebResourceRequestedEventArgs, ICoreWebView2_2,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST,
    };
    use webview2_com::{take_pwstr, WebResourceRequestedEventHandler};
    use windows::core::{w, Interface, PWSTR};

    let _ = webview.with_webview(|platform_wv| unsafe {
        let controller = platform_wv.controller();
        let Ok(core): Result<ICoreWebView2, _> = controller.CoreWebView2() else {
            return;
        };
        let _ = core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);

        let handler = WebResourceRequestedEventHandler::create(Box::new(
            move |sender: Option<ICoreWebView2>,
                  args: Option<ICoreWebView2WebResourceRequestedEventArgs>| {
                if let (Some(wv), Some(args)) = (sender, args) {
                    if let Ok(req) = args.Request() {
                        let mut uri_ptr = PWSTR::null();
                        if req.Uri(&mut uri_ptr).is_ok() {
                            let url = take_pwstr(uri_ptr);
                            let mut src_ptr = PWSTR::null();
                            let source_url = if wv.Source(&mut src_ptr).is_ok() {
                                let s = take_pwstr(src_ptr);
                                if s.is_empty() {
                                    "https://www.youtube.com/".to_string()
                                } else {
                                    s
                                }
                            } else {
                                "https://www.youtube.com/".to_string()
                            };
                            let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                            let _ = args.ResourceContext(&mut ctx);
                            let req_type = match ctx {
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT => "subdocument",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET => "stylesheet",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE => "image",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA => "media",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT => "font",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT => "script",
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST => {
                                    "xmlhttprequest"
                                }
                                _ => "other",
                            };
                            if adguard::should_block(&url, &source_url, req_type) {
                                if let Ok(wv2) = wv.cast::<ICoreWebView2_2>() {
                                    if let Ok(env) = wv2.Environment() {
                                        // WHY: Returning empty 200 OK instead of 403 avoids triggering YouTube ad-error retries and anti-adblock signals.
                                        if let Ok(resp) = env.CreateWebResourceResponse(
                                            None,
                                            200,
                                            w!("OK"),
                                            w!("Content-Type: text/plain"),
                                        ) {
                                            let _ = args.SetResponse(&resp);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            },
        ));
        let mut token = 0i64;
        let _ = core.add_WebResourceRequested(&handler, &mut token);
    });
}

#[cfg(not(windows))]
fn attach_adblock_hook(_webview: &tauri::Webview) {}

fn main() {
    // WebView2 flags inspired by yt-lite: allow autoplay without click & reduce RAM usage
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        std::env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--autoplay-policy=no-user-gesture-required --disable-features=BackForwardCache,CalculateNativeWinOcclusion",
        );
    }

    let assets_dir = resolve_assets_dir();

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_server_ip,
            get_server_port,
            get_config,
            save_config,
            reset_idle_video,
            set_venue_logo_mode,
            get_theme_config,
            save_theme_config,
            delete_theme_asset,
            reset_theme_config,
            get_stage_visual,
            set_stage_visual,
            list_dj_videos,
            sync_queue,
            play_video,
            control_player,
            resize_browse_webview,
            move_player_to_secondary,
            force_update_adblock,
            get_video_title,
            check_app_update,
            install_app_update,
            get_audio_devices,
            get_audio_config,
            save_audio_config,
            set_vocal_mixer,
            get_audio_status,
            get_vocal_fx,
            set_vocal_fx
        ])
        .setup(move |app| {
            let cache_dir = app
                .path()
                .app_local_data_dir()
                .unwrap_or_else(|_| assets_dir.clone());
            let data_dir = cache_dir.clone();
            let initial_config = AppConfig::load(&data_dir);
            let initial_audio_config = AudioConfig::load(&data_dir);

            let (std_listener, actual_port) = bind_http_server(initial_config.port)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::AddrInUse, err))?;

            let shared = Arc::new(Mutex::new(SharedState {
                queue: Vec::new(),
                volume: initial_config.default_volume,
                pitch: 0,
                visual: StageVisualState::default(),
            }));
            let browse_script = controller_browse_init_script(actual_port);
            let player_script = player_yt_init_script(actual_port);

            let config = Arc::new(Mutex::new(initial_config.clone()));
            let theme = Arc::new(Mutex::new(ThemeConfig::load(&data_dir)));
            let audio = Arc::new(AudioEngine::start(initial_audio_config.clone()));
            let audio_config = Arc::new(Mutex::new(initial_audio_config));
            let (sse_tx, _) = tokio::sync::broadcast::channel::<String>(32);

            app.manage(AppState {
                shared: shared.clone(),
                config: config.clone(),
                theme: theme.clone(),
                audio: audio.clone(),
                audio_config: audio_config.clone(),
                sse_tx: sse_tx.clone(),
                data_dir: data_dir.clone(),
                actual_port,
            });

            adguard::init_and_spawn_updater(cache_dir);

            let handle = app.handle().clone();
            let shared_srv = shared.clone();
            let config_srv = config.clone();
            let theme_srv = theme.clone();
            let audio_srv = audio.clone();
            let audio_cfg_srv = audio_config.clone();
            let sse_srv = sse_tx.clone();
            let dir_srv = assets_dir.clone();
            let data_srv = data_dir.clone();

            tauri::async_runtime::spawn(async move {
                start_http_server(
                    handle,
                    shared_srv,
                    config_srv,
                    theme_srv,
                    audio_srv,
                    audio_cfg_srv,
                    sse_srv,
                    dir_srv,
                    data_srv,
                    std_listener,
                )
                .await;
            });

            // 1. Controller Window (multi-webview: trusted local app UI + embedded m.youtube.com browse webview)
            let controller_window = WindowBuilder::new(app, "controller")
                .title(format_window_title(
                    &initial_config.venue_name,
                    "Control Station",
                ))
                .inner_size(1100.0, 750.0)
                .build()?;

            let (ctrl_w, ctrl_h) = controller_window
                .inner_size()
                .ok()
                .map(|size| {
                    let scale = controller_window.scale_factor().unwrap_or(1.0);
                    (size.width as f64 / scale, size.height as f64 / scale)
                })
                .unwrap_or((1100.0, 750.0));

            let _controller_ui = controller_window.add_child(
                WebviewBuilder::new("controller-ui", WebviewUrl::App("controller.html".into())),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(ctrl_w, ctrl_h),
            )?;

            let yt_browse_url: tauri::Url =
                build_yt_browse_url(&initial_config.default_search_query).parse()?;
            let nav_handle = app.handle().clone();
            let nav_shared = shared.clone();
            let yt_browse = controller_window.add_child(
                WebviewBuilder::new("yt-browse", WebviewUrl::External(yt_browse_url))
                    .initialization_script(&browse_script)
                    .on_navigation(move |url| {
                        // Kunci total: cegah navigasi ke /watch atau /shorts/ di Controller,
                        // langsung masukkan video ke antrean playlist.
                        if let Some(vid) = extract_yt_video_id(url) {
                            if is_valid_video_id(&vid) {
                                let _ = nav_handle.emit_to(
                                    "controller-ui",
                                    "remote-add-song",
                                    QueueItem {
                                        id: vid.clone(),
                                        title: "Mengambil info...".to_string(),
                                    },
                                );
                                crate::server::spawn_title_resolver(
                                    nav_handle.clone(),
                                    nav_shared.clone(),
                                    vid,
                                );
                            }
                            return false;
                        }
                        true
                    }),
                LogicalPosition::new(32.0, 96.0),
                LogicalSize::new(500.0, 620.0),
            )?;
            attach_adblock_hook(&yt_browse);

            // Keep controller-ui full-size when window resizes & exit cleanly when controller closes
            let ctrl_handle = app.handle().clone();
            controller_window.on_window_event(move |event| match event {
                tauri::WindowEvent::Resized(size) => {
                    if let Some(win) = ctrl_handle.get_window("controller") {
                        let scale = win.scale_factor().unwrap_or(1.0);
                        if let Some(ui) = ctrl_handle.get_webview("controller-ui") {
                            let _ = ui.set_size(LogicalSize::new(
                                size.width as f64 / scale,
                                size.height as f64 / scale,
                            ));
                        }
                    }
                }
                tauri::WindowEvent::CloseRequested { .. } => {
                    ctrl_handle.exit(0);
                }
                _ => {}
            });

            // 2. Player Stage Window (automatically thrown to secondary screen in fullscreen if available)
            let player_window = WindowBuilder::new(app, "player")
                .title(format_window_title(
                    &initial_config.venue_name,
                    "Player Stage",
                ))
                .inner_size(800.0, 600.0)
                .build()?;

            position_player_on_secondary(app.handle(), &player_window);

            let (init_w, init_h) = player_window
                .inner_size()
                .ok()
                .map(|size| {
                    let scale = player_window.scale_factor().unwrap_or(1.0);
                    (size.width as f64 / scale, size.height as f64 / scale)
                })
                .unwrap_or((800.0, 600.0));

            let _player_ui = player_window.add_child(
                WebviewBuilder::new("player-ui", WebviewUrl::App("player.html".into())),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(init_w, init_h),
            )?;

            // YouTube Player child webview (starts offscreen until a song is played)
            let blank_url: tauri::Url = "about:blank".parse()?;
            let yt_player = player_window.add_child(
                WebviewBuilder::new("yt-player", WebviewUrl::External(blank_url))
                    .initialization_script(&player_script),
                LogicalPosition::new(-10000.0, -10000.0),
                LogicalSize::new(init_w, init_h),
            )?;
            attach_adblock_hook(&yt_player);

            let player_handle = app.handle().clone();
            player_window.on_window_event(move |event| match event {
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. } => {
                    sync_player_webview_sizes(&player_handle);
                }
                _ => {}
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Sendana Karaoke Pro");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_youtube_video_ids() {
        let watch = tauri::Url::parse("https://m.youtube.com/watch?v=dQw4w9WgXcQ&list=abc").unwrap();
        assert_eq!(extract_yt_video_id(&watch).as_deref(), Some("dQw4w9WgXcQ"));

        let shorts = tauri::Url::parse("https://m.youtube.com/shorts/AbCdEf12345").unwrap();
        assert_eq!(extract_yt_video_id(&shorts).as_deref(), Some("AbCdEf12345"));

        let search = tauri::Url::parse("https://m.youtube.com/results?search_query=karaoke").unwrap();
        assert_eq!(extract_yt_video_id(&search), None);
    }

    #[test]
    fn builds_yt_browse_url_with_fallback_and_encoding() {
        assert_eq!(
            build_yt_browse_url("pop indonesia karaoke"),
            "https://m.youtube.com/results?search_query=pop+indonesia+karaoke"
        );
        assert_eq!(
            build_yt_browse_url("   "),
            "https://m.youtube.com/results?search_query=karaoke"
        );
        assert_eq!(
            build_yt_browse_url("dangdut & koplo"),
            "https://m.youtube.com/results?search_query=dangdut+%26+koplo"
        );
    }
}
