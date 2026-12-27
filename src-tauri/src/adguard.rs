use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use adblock::request::Request;
use adblock::Engine;

const CACHE_FILENAME: &str = "adblock-filters.txt";
const UPDATE_INTERVAL_SECS: u64 = 24 * 60 * 60; // 24 jam

/// Sumber filter YouTube & web paling mutakhir (uBlock Origin Quick Fixes + uBlock Origin Filters).
/// WHY: AdGuardSDNSFilter adalah list DNS-only yang tidak bisa membedakan iklan YouTube dari stream video.
const FILTER_URLS: &[&str] = &[
    "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/quick-fixes.txt",
    "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/filters.txt",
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
||youtube.com/api/stats/atr*
||youtube.com/pagead/*
||youtube.com/ptracking*
||youtube.com/get_midroll_*
||youtube.com/youtubei/v1/log_event*
||s.youtube.com/api/stats/ads*
||play.google.com/log*
||static.doubleclick.net^
||ad.doubleclick.net^
||googleads.g.doubleclick.net^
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

/// Inisialisasi instan dengan built-in rules (non-blocking), muat cache di background,
/// lalu jalankan auto-updater berkala setiap 24 jam.
pub fn init_and_spawn_updater(cache_dir: PathBuf) {
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_file = cache_dir.join(CACHE_FILENAME);
    let _ = CACHE_PATH.set(cache_file.clone());

    let engine = build_engine_from_rules("");
    let _ = ENGINE.set(RwLock::new(engine));

    tauri::async_runtime::spawn(async move {
        // Muat cache disk di background thread agar pembukaan jendela tidak tertahan.
        let path_for_load = cache_file.clone();
        if let Ok(Some(cached_engine)) = tokio::task::spawn_blocking(move || {
            let text = std::fs::read_to_string(&path_for_load).ok()?;
            if text.is_empty() {
                return None;
            }
            Some(build_engine_from_rules(&text))
        })
        .await
        {
            if let Some(lock) = ENGINE.get() {
                if let Ok(mut guard) = lock.write() {
                    *guard = cached_engine;
                }
            }
        }

        if !cache_is_fresh(&cache_file) {
            let _ = force_update().await;
        }

        let mut interval = tokio::time::interval(Duration::from_secs(UPDATE_INTERVAL_SECS));
        interval.tick().await; // skip immediate first tick
        loop {
            interval.tick().await;
            let _ = force_update().await;
        }
    });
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
    let mut errors = Vec::new();

    for url in FILTER_URLS {
        let short_name = url.rsplit('/').next().unwrap_or(url);
        match client.get(*url).send().await {
            Ok(resp) => {
                if resp.status().is_success() {
                    match resp.text().await {
                        Ok(text) if !text.trim().is_empty() => {
                            combined.push_str(&text);
                            combined.push('\n');
                            fetched_sources += 1;
                        }
                        Ok(_) => errors.push(format!("{short_name}: isi kosong")),
                        Err(e) => errors.push(format!("{short_name}: gagal baca ({e})")),
                    }
                } else {
                    errors.push(format!("{short_name}: HTTP {}", resp.status().as_u16()));
                }
            }
            Err(e) => {
                let reason = if e.is_timeout() {
                    "timeout"
                } else if e.is_connect() {
                    "gagal terhubung"
                } else {
                    "error jaringan"
                };
                errors.push(format!("{short_name}: {reason}"));
            }
        }
    }

    if fetched_sources == 0 {
        return Err(format!(
            "Gagal mengunduh filter ({})",
            errors.join("; ")
        ));
    }

    let line_count = combined.lines().count();

    if let Some(path) = CACHE_PATH.get() {
        let _ = tokio::fs::write(path, &combined).await;
    }

    let new_engine = tokio::task::spawn_blocking(move || build_engine_from_rules(&combined))
        .await
        .map_err(|e| format!("Gagal memproses filter: {e}"))?;
    if let Some(lock) = ENGINE.get() {
        if let Ok(mut guard) = lock.write() {
            *guard = new_engine;
        }
    }

    Ok(line_count)
}

pub fn is_whitelisted_url(url: &str) -> bool {
    let Ok(parsed) = tauri::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "127.0.0.1" || host == "localhost" || host == "::1" {
        return true;
    }
    if host == "googlevideo.com" || host.ends_with(".googlevideo.com") {
        return true;
    }
    let path = parsed.path();
    if (host == "www.youtube.com" || host == "youtube.com") && path == "/watch" {
        return true;
    }
    if host == "m.youtube.com" && path == "/results" {
        return true;
    }
    false
}

/// Cek apakah URL request jaringan harus diblokir.
/// Selalu meloloskan loopback, stream video googlevideo.com, dan halaman utama youtube.com/watch.
#[allow(dead_code)]
pub fn should_block(url: &str, source_url: &str, request_type: &str) -> bool {
    if is_whitelisted_url(url) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_allows_expected_hosts_and_blocks_spoofed_urls() {
        assert!(is_whitelisted_url("http://127.0.0.1:3000/api/status"));
        assert!(is_whitelisted_url("http://localhost:3005/logo.png"));
        assert!(is_whitelisted_url("https://rr1---sn-test.googlevideo.com/videoplayback"));
        assert!(is_whitelisted_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(is_whitelisted_url("https://m.youtube.com/results?search_query=karaoke"));

        assert!(!is_whitelisted_url("https://ads.example.com/?ref=youtube.com/watch"));
        assert!(!is_whitelisted_url("https://www.youtube.com/pagead/viewthroughconversion"));
        assert!(!is_whitelisted_url("https://fake-googlevideo.com/ad.mp4"));
    }

    #[test]
    fn builtin_rules_block_ads_and_allow_streams() {
        let engine = build_engine_from_rules("");
        let check = |url: &str, req_type: &str| -> bool {
            if is_whitelisted_url(url) {
                return false;
            }
            let Ok(req) = Request::new(url, "https://www.youtube.com/", req_type, "https://www.youtube.com/") else {
                return false;
            };
            let res = engine.check_network_request(&req);
            res.filter.is_some() && res.exception.is_none()
        };

        // Positive: ad & telemetry endpoints must be blocked
        assert!(check("https://www.youtube.com/pagead/adview", "xmlhttprequest"));
        assert!(check("https://www.youtube.com/api/stats/ads?ns=yt", "xmlhttprequest"));
        assert!(check("https://www.youtube.com/api/stats/atr?ns=yt", "xmlhttprequest"));
        assert!(check("https://www.youtube.com/youtubei/v1/log_event", "xmlhttprequest"));
        assert!(check("https://googleads.g.doubleclick.net/pagead/id", "xmlhttprequest"));
        assert!(check("https://s.youtube.com/api/stats/ads?ver=2", "xmlhttprequest"));

        // Negative: core video/playback/search/local endpoints must never be blocked
        assert!(!check("https://rr1---sn-test.googlevideo.com/videoplayback", "media"));
        assert!(!check("https://www.youtube.com/watch?v=dQw4w9WgXcQ", "subdocument"));
        assert!(!check("https://m.youtube.com/results?search_query=karaoke", "subdocument"));
        assert!(!check("http://127.0.0.1:3000/api/player-state", "xmlhttprequest"));
    }
}
