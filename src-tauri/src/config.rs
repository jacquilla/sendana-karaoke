use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const CONFIG_FILENAME: &str = "config.json";

pub const ALLOWED_VIDEO_EXTS: &[&str] = &["mp4", "webm", "mov", "m4v"];
pub const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

fn default_venue_name() -> String {
    "SENDANA KTV".to_string()
}
fn default_welcome_top() -> String {
    "WELCOME TO".to_string()
}
fn default_welcome_bottom() -> String {
    "SENDANA CAFE".to_string()
}
fn default_remote_title() -> String {
    "Poetra Robinson".to_string()
}
fn default_credit_text() -> String {
    "BY POETRA ROBINSON".to_string()
}
fn default_port() -> u16 {
    3000
}
fn default_volume() -> u8 {
    100
}
fn default_next_banner_secs() -> u32 {
    90
}
fn default_end_trigger_secs() -> u32 {
    5
}
fn default_search_query() -> String {
    "karaoke".to_string()
}
fn default_true() -> bool {
    true
}

/// Persistent app configuration stored in `app_local_data_dir/config.json`.
/// Empty strings are intentionally preserved so users can leave branding fields blank.
/// Note: `logo.png` (developer watermark) is intentionally NOT configurable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppConfig {
    #[serde(default = "default_venue_name")]
    pub venue_name: String,
    #[serde(default = "default_welcome_top")]
    pub welcome_top: String,
    #[serde(default = "default_welcome_bottom")]
    pub welcome_bottom: String,
    /// `None` = default bundled `sendana-logo.png`, `Some("")` = hidden/empty, `Some(file)` = custom file in data_dir.
    #[serde(default)]
    pub venue_logo: Option<String>,
    /// `None` = default bundled `bg.mp4`, `Some(file)` = custom video file in data_dir.
    #[serde(default)]
    pub idle_video: Option<String>,
    #[serde(default = "default_remote_title")]
    pub remote_title: String,
    #[serde(default = "default_credit_text")]
    pub credit_text: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_volume")]
    pub default_volume: u8,
    #[serde(default = "default_next_banner_secs")]
    pub next_banner_secs: u32,
    #[serde(default = "default_end_trigger_secs")]
    pub end_trigger_secs: u32,
    #[serde(default = "default_search_query")]
    pub default_search_query: String,
    #[serde(default = "default_true")]
    pub append_karaoke_suffix: bool,
    /// Monotonic counter bumped whenever idle_video or venue_logo changes to bust caches.
    #[serde(default)]
    pub media_version: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            venue_name: default_venue_name(),
            welcome_top: default_welcome_top(),
            welcome_bottom: default_welcome_bottom(),
            venue_logo: None,
            idle_video: None,
            remote_title: default_remote_title(),
            credit_text: default_credit_text(),
            port: default_port(),
            default_volume: default_volume(),
            next_banner_secs: default_next_banner_secs(),
            end_trigger_secs: default_end_trigger_secs(),
            default_search_query: default_search_query(),
            append_karaoke_suffix: true,
            media_version: 1,
        }
    }
}

impl AppConfig {
    pub fn sanitize(&mut self) {
        self.venue_name = self.venue_name.chars().take(80).collect();
        self.welcome_top = self.welcome_top.chars().take(80).collect();
        self.welcome_bottom = self.welcome_bottom.chars().take(80).collect();
        self.remote_title = self.remote_title.chars().take(80).collect();
        self.credit_text = self.credit_text.chars().take(100).collect();
        self.default_search_query = self.default_search_query.chars().take(100).collect();

        if self.port < 1024 {
            self.port = default_port();
        }
        self.default_volume = self.default_volume.min(100);
        self.next_banner_secs = self.next_banner_secs.min(600);
        self.end_trigger_secs = self.end_trigger_secs.clamp(1, 30);

        if let Some(ref v) = self.idle_video {
            if v.trim().is_empty() || !is_safe_filename(v) {
                self.idle_video = None;
            }
        }
        if let Some(ref l) = self.venue_logo {
            if !l.is_empty() && !is_safe_filename(l) {
                self.venue_logo = None;
            }
        }
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(CONFIG_FILENAME);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| format!("Gagal membuat folder konfigurasi: {e}"))?;
        let path = data_dir.join(CONFIG_FILENAME);
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Gagal memformat konfigurasi: {e}"))?;
        std::fs::write(&path, json)
            .map_err(|e| format!("Gagal menyimpan config.json: {e}"))
    }

    pub fn media_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("media")
    }

    pub fn idle_video_path(&self, data_dir: &Path, assets_dir: &Path) -> PathBuf {
        if let Some(ref filename) = self.idle_video {
            let candidate = Self::media_dir(data_dir).join(filename);
            if candidate.exists() {
                return candidate;
            }
        }
        assets_dir.join("bg.mp4")
    }

    pub fn has_venue_logo(&self, data_dir: &Path, assets_dir: &Path) -> bool {
        self.venue_logo_path(data_dir, assets_dir).is_some()
    }

    pub fn venue_logo_path(&self, data_dir: &Path, assets_dir: &Path) -> Option<PathBuf> {
        match &self.venue_logo {
            Some(s) if s.is_empty() => None,
            Some(filename) => {
                let candidate = Self::media_dir(data_dir).join(filename);
                if candidate.exists() {
                    Some(candidate)
                } else {
                    Some(assets_dir.join("sendana-logo.png"))
                }
            }
            None => Some(assets_dir.join("sendana-logo.png")),
        }
    }
}

pub fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

pub fn normalize_video_ext(ext: &str) -> Option<&'static str> {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    ALLOWED_VIDEO_EXTS
        .iter()
        .copied()
        .find(|allowed| *allowed == lower)
}

pub fn normalize_image_ext(ext: &str) -> Option<&'static str> {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    ALLOWED_IMAGE_EXTS
        .iter()
        .copied()
        .find(|allowed| *allowed == lower)
}

pub fn format_window_title(venue_name: &str, suffix: &str) -> String {
    let trimmed = venue_name.trim();
    if trimmed.is_empty() {
        suffix.to_string()
    } else {
        format!("{trimmed} - {suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_branding_fields_are_preserved() {
        let mut cfg = AppConfig {
            venue_name: String::new(),
            welcome_top: String::new(),
            welcome_bottom: String::new(),
            venue_logo: Some(String::new()),
            idle_video: None,
            remote_title: String::new(),
            credit_text: String::new(),
            default_search_query: String::new(),
            ..Default::default()
        };
        cfg.sanitize();
        let raw = serde_json::to_string(&cfg).unwrap();
        let decoded: AppConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded.venue_name, "");
        assert_eq!(decoded.welcome_top, "");
        assert_eq!(decoded.welcome_bottom, "");
        assert_eq!(decoded.venue_logo, Some(String::new()));
        assert_eq!(decoded.remote_title, "");
        assert_eq!(decoded.credit_text, "");
        assert_eq!(decoded.default_search_query, "");
        assert_eq!(format_window_title(&decoded.venue_name, "Control Station"), "Control Station");
    }

    #[test]
    fn sanitize_clamps_invalid_values() {
        let mut cfg = AppConfig {
            port: 80,
            default_volume: 150,
            next_banner_secs: 9999,
            end_trigger_secs: 0,
            idle_video: Some("../evil.mp4".to_string()),
            venue_logo: Some("sub/logo.png".to_string()),
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.port, 3000);
        assert_eq!(cfg.default_volume, 100);
        assert_eq!(cfg.next_banner_secs, 600);
        assert_eq!(cfg.end_trigger_secs, 1);
        assert_eq!(cfg.idle_video, None);
        assert_eq!(cfg.venue_logo, None);
    }

    #[test]
    fn extensions_are_strictly_allowlisted() {
        assert_eq!(normalize_video_ext(".MP4"), Some("mp4"));
        assert_eq!(normalize_video_ext("webm"), Some("webm"));
        assert_eq!(normalize_video_ext("exe"), None);
        assert_eq!(normalize_image_ext("PNG"), Some("png"));
        assert_eq!(normalize_image_ext("svg"), None);
    }
}
