#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adguard;
mod scripts;
mod server;
mod yt_search;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewBuilder, WebviewUrl,
    WindowBuilder,
};

use crate::scripts::{CONTROLLER_BROWSE_INIT_SCRIPT, PLAYER_YT_INIT_SCRIPT};
use crate::server::{start_http_server, QueueItem, SharedState};

const PORT: u16 = 3000;

struct AppState {
    shared: Arc<Mutex<SharedState>>,
    server_url: String,
}

fn resolve_assets_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("controller.html").exists() {
                return dir.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("controller.html").exists() {
            return cwd;
        }
        if let Some(parent) = cwd.parent() {
            if parent.join("controller.html").exists() {
                return parent.to_path_buf();
            }
        }
    }
    PathBuf::from(".")
}

fn get_local_ip() -> String {
    local_ip_address::local_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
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
    state.server_url.clone()
}

#[tauri::command]
fn sync_queue(app: AppHandle, state: tauri::State<'_, AppState>, queue: Vec<QueueItem>) {
    let next_title = queue.get(1).map(|q| q.title.clone()).unwrap_or_default();
    {
        let mut guard = state.shared.lock().unwrap();
        guard.queue = queue.clone();
    }
    let _ = app.emit_to("player-ui", "sync-queue", queue);
    if let Some(yt) = app.get_webview("yt-player") {
        let escaped = serde_json::to_string(&next_title).unwrap_or_else(|_| "\"\"".to_string());
        let _ = yt.eval(format!("window.__SENDANA_NEXT_SONG = {escaped};"));
    }
}

#[tauri::command]
fn play_video(app: AppHandle, state: tauri::State<'_, AppState>, video_id: String) {
    let vol_f = {
        let guard = state.shared.lock().unwrap();
        (guard.volume as f64) / 100.0
    };
    let _ = app.emit_to("player-ui", "play-video", &video_id);
    if let Some(player_win) = app.get_window("player") {
        if let Some(yt) = app.get_webview("yt-player") {
            if let Ok(size) = player_win.inner_size() {
                let scale = player_win.scale_factor().unwrap_or(1.0);
                let _ = yt.set_position(LogicalPosition::new(0.0, 0.0));
                let _ = yt.set_size(LogicalSize::new(
                    size.width as f64 / scale,
                    size.height as f64 / scale,
                ));
            }
            let url = format!("https://www.youtube.com/watch?v={video_id}");
            let _ = yt.eval(format!(
                "window.__SENDANA_VOL = {vol_f}; window.__SENDANA_ENDING_SENT = false; window.location.href = {url:?};"
            ));
        }
    }
}

#[tauri::command]
fn control_player(app: AppHandle, state: tauri::State<'_, AppState>, action: String) {
    apply_player_control(&app, &state.shared, &action);
}

#[tauri::command]
fn resize_browse_webview(app: AppHandle, x: f64, y: f64, width: f64, height: f64) {
    if let Some(wv) = app.get_webview("yt-browse") {
        let _ = wv.set_position(LogicalPosition::new(x, y));
        let _ = wv.set_size(LogicalSize::new(width.max(100.0), height.max(100.0)));
    }
}

#[tauri::command]
async fn force_update_adblock() -> Result<usize, String> {
    adguard::force_update().await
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

#[cfg(windows)]
fn attach_adblock_hook(webview: &tauri::Webview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2WebResourceRequestedEventArgs, ICoreWebView2_2,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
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
                            if adguard::should_block(&url, "https://www.youtube.com/", "other") {
                                if let Ok(wv2) = wv.cast::<ICoreWebView2_2>() {
                                    if let Ok(env) = wv2.Environment() {
                                        if let Ok(resp) = env.CreateWebResourceResponse(
                                            None,
                                            403,
                                            w!("Blocked"),
                                            w!(""),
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

    let shared = Arc::new(Mutex::new(SharedState {
        queue: Vec::new(),
        volume: 100,
    }));
    let server_ip = get_local_ip();
    let server_url = format!("http://{server_ip}:{PORT}");
    let assets_dir = resolve_assets_dir();

    tauri::Builder::default()
        .manage(AppState {
            shared: shared.clone(),
            server_url: server_url.clone(),
        })
        .invoke_handler(tauri::generate_handler![
            get_server_ip,
            sync_queue,
            play_video,
            control_player,
            resize_browse_webview,
            force_update_adblock
        ])
        .setup(move |app| {
            let cache_dir = app
                .path()
                .app_local_data_dir()
                .unwrap_or_else(|_| assets_dir.clone());
            adguard::init_and_spawn_updater(cache_dir);

            let handle = app.handle().clone();
            let shared_srv = shared.clone();
            let dir_srv = assets_dir.clone();

            let std_listener = std::net::TcpListener::bind(format!("0.0.0.0:{PORT}"))
                .expect("Gagal bind port 3000 untuk server HTTP");

            tauri::async_runtime::spawn(async move {
                start_http_server(handle, shared_srv, dir_srv, std_listener).await;
            });

            // 1. Controller Window (multi-webview: UI + embedded m.youtube.com browse webview)
            let controller_window = WindowBuilder::new(app, "controller")
                .title("Sendana Control Station")
                .inner_size(1100.0, 750.0)
                .build()?;

            let controller_ui_url: tauri::Url =
                format!("http://127.0.0.1:{PORT}/controller.html").parse()?;
            let _controller_ui = controller_window.add_child(
                WebviewBuilder::new("controller-ui", WebviewUrl::External(controller_ui_url)),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(1100.0, 750.0),
            )?;

            let yt_browse_url: tauri::Url =
                "https://m.youtube.com/results?search_query=karaoke".parse()?;
            let nav_handle = app.handle().clone();
            let yt_browse = controller_window.add_child(
                WebviewBuilder::new("yt-browse", WebviewUrl::External(yt_browse_url))
                    .initialization_script(CONTROLLER_BROWSE_INIT_SCRIPT)
                    .on_navigation(move |url| {
                        // Kunci total: cegah navigasi ke /watch atau /shorts/ di Controller,
                        // langsung masukkan video ke antrean playlist.
                        if let Some(vid) = extract_yt_video_id(url) {
                            let _ = nav_handle.emit_to(
                                "controller-ui",
                                "remote-add-song",
                                QueueItem {
                                    id: vid,
                                    title: "Mengambil info...".to_string(),
                                },
                            );
                            return false;
                        }
                        true
                    }),
                LogicalPosition::new(32.0, 96.0),
                LogicalSize::new(500.0, 620.0),
            )?;
            attach_adblock_hook(&yt_browse);

            // Keep controller-ui full-size when window resizes
            let ctrl_handle = app.handle().clone();
            controller_window.on_window_event(move |event| {
                if let tauri::WindowEvent::Resized(size) = event {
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
            });

            // 2. Player Stage Window (external display fullscreen if available)
            let mut player_x = 0.0;
            let mut player_y = 0.0;
            let mut has_external = false;
            if let Ok(monitors) = controller_window.available_monitors() {
                if let Some(ext) = monitors
                    .into_iter()
                    .find(|m| m.position().x != 0 || m.position().y != 0)
                {
                    player_x = ext.position().x as f64;
                    player_y = ext.position().y as f64;
                    has_external = true;
                }
            }

            let player_window = WindowBuilder::new(app, "player")
                .title("Sendana Player Stage")
                .position(player_x, player_y)
                .inner_size(800.0, 600.0)
                .fullscreen(has_external)
                .build()?;

            let player_ui_url: tauri::Url =
                format!("http://127.0.0.1:{PORT}/player.html").parse()?;
            let _player_ui = player_window.add_child(
                WebviewBuilder::new("player-ui", WebviewUrl::External(player_ui_url)),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(800.0, 600.0),
            )?;

            // YouTube Player child webview (starts offscreen until a song is played)
            let blank_url: tauri::Url = "about:blank".parse()?;
            let yt_player = player_window.add_child(
                WebviewBuilder::new("yt-player", WebviewUrl::External(blank_url))
                    .initialization_script(PLAYER_YT_INIT_SCRIPT),
                LogicalPosition::new(-10000.0, -10000.0),
                LogicalSize::new(800.0, 600.0),
            )?;
            attach_adblock_hook(&yt_player);

            let player_handle = app.handle().clone();
            player_window.on_window_event(move |event| {
                if let tauri::WindowEvent::Resized(size) = event {
                    if let Some(win) = player_handle.get_window("player") {
                        let scale = win.scale_factor().unwrap_or(1.0);
                        let w = size.width as f64 / scale;
                        let h = size.height as f64 / scale;
                        if let Some(ui) = player_handle.get_webview("player-ui") {
                            let _ = ui.set_size(LogicalSize::new(w, h));
                        }
                        if let Some(yt) = player_handle.get_webview("yt-player") {
                            let _ = yt.set_size(LogicalSize::new(w, h));
                        }
                    }
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Sendana Karaoke Pro");
}
