use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use adblock::request::Request;
use adblock::Engine;

const CACHE_FILENAME: &str = "adblock-filters.txt";
const UPDATE_INTERVAL_SECS: u64 = 24 * 60 * 60; // 24 jam

/// Sumber filter paling mutakhir untuk YouTube (uBlock Origin Quick Fixes + AdGuard DNS Filter)
const FILTER_URLS: &[&str] = &[
    "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/quick-fixes.txt",
    "https://adguardteam.github.io/AdGuardSDNSFilter/Filters/filter.txt",
];

/// Fallback rules built-in agar aplikasi langsung memblokir iklan bahkan saat offline / startup pertama.
const BUILTIN_RULES: &str = r#"
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||pagead2.googlesyndication.com^
||adservice.google.com^
||google-analytics.com^
||googletagmanager.com^
||youtube.com/api/stats/ads*
||youtube.com/pagead/*
||youtube.com/ptracking*
||youtube.com/get_midroll_*
||play.google.com/log*
||static.doubleclick.net^
||ad.doubleclick.net^
||pubads.g.doubleclick.net^
||securepubads.g.doubleclick.net^
"#;

static ENGINE: OnceLock<RwLock<Engine>> = OnceLock::new();
static CACHE_PATH: OnceLock<PathBuf> = OnceLock::new();
static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn build_engine_from_rules(rules_text: &str) -> Engine {
    Engine::new_with_list_text(format!("{BUILTIN_RULES}\n{rules_text}"))
}

fn cache_is_fresh(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(elapsed) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    elapsed < Duration::from_secs(UPDATE_INTERVAL_SECS)
}

/// Inisialisasi instan dari cache lokal (atau built-in fallback), lalu jalankan auto-updater di background.
pub fn init_and_spawn_updater(cache_dir: PathBuf) {
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_file = cache_dir.join(CACHE_FILENAME);
    let _ = CACHE_PATH.set(cache_file.clone());

    let initial_rules = std::fs::read_to_string(&cache_file).unwrap_or_default();
    let engine = build_engine_from_rules(&initial_rules);
    let _ = ENGINE.set(RwLock::new(engine));

    if !cache_is_fresh(&cache_file) {
        tauri::async_runtime::spawn(async move {
            let _ = force_update().await;
        });
    }
}

/// Unduh filter terbaru (uBlock Origin Quick Fixes + AdGuard), simpan ke cache, dan hot-swap di memori.
pub async fn force_update() -> Result<usize, String> {
    let client = HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default()
    });

    let mut combined = String::new();
    let mut fetched_sources = 0usize;

    for url in FILTER_URLS {
        if let Ok(resp) = client.get(*url).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    combined.push_str(&text);
                    combined.push('\n');
                    fetched_sources += 1;
                }
            }
        }
    }

    if fetched_sources == 0 {
        return Err("Gagal mengunduh filter dari semua sumber (cek koneksi internet)".to_string());
    }

    let line_count = combined.lines().count();

    if let Some(path) = CACHE_PATH.get() {
        let _ = tokio::fs::write(path, &combined).await;
    }

    let new_engine = build_engine_from_rules(&combined);
    if let Some(lock) = ENGINE.get() {
        if let Ok(mut guard) = lock.write() {
            *guard = new_engine;
        }
    }

    Ok(line_count)
}

/// Cek apakah URL request jaringan harus diblokir.
/// Selalu meloloskan localhost, stream video googlevideo.com, dan halaman utama youtube.com/watch.
pub fn should_block(url: &str, source_url: &str, request_type: &str) -> bool {
    if url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost")
        || url.contains("googlevideo.com")
        || url.contains("youtube.com/watch")
        || url.contains("m.youtube.com/results")
    {
        return false;
    }

    let Some(lock) = ENGINE.get() else {
        return false;
    };
    let Ok(engine) = lock.read() else {
        return false;
    };
    let Ok(req) = Request::new(url, source_url, request_type, source_url) else {
        return false;
    };
    let res = engine.check_network_request(&req);
    res.filter.is_some() && res.exception.is_none()
}
