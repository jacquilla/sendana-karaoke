use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const CONFIG_FILENAME: &str = "config.json";

pub const ALLOWED_VIDEO_EXTS: &[&str] = &["mp4", "webm", "mov", "m4v"];
pub const ALLOWED_IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

/// Persistent app configuration stored in `app_local_data_dir/config.json`.
/// Empty strings are intentionally preserved so users can leave branding fields blank.
/// Note: `logo.png` (developer watermark) is intentionally NOT configurable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub venue_name: String,
    pub welcome_top: String,
    pub welcome_bottom: String,
    /// `None` = default bundled `sendana-logo.png`, `Some("")` = hidden/empty, `Some(file)` = custom file in data_dir/media.
    pub venue_logo: Option<String>,
    /// Height in px for the venue logo on the TV YouTube HUD (16..=160, default 42).
    pub venue_logo_size: u16,
    /// Height in px for the developer watermark logo on the TV Idle screen (12..=120, default 22).
    pub watermark_logo_size: u16,
    /// `None` = default bundled `bg.mp4`, `Some(file)` = custom video file in data_dir/media.
    pub idle_video: Option<String>,
    pub remote_title: String,
    pub credit_text: String,
    pub port: u16,
    pub default_volume: u8,
    pub next_banner_secs: u32,
    pub end_trigger_secs: u32,
    pub default_search_query: String,
    pub append_karaoke_suffix: bool,
    pub auto_check_update: bool,
    /// Local PC folder path scanned for DJ seamless loop videos (.mp4/.webm/.mov/.m4v).
    pub dj_video_dir: String,
    /// Monotonic counter bumped whenever idle_video or venue_logo changes to bust caches.
    pub media_version: u64,
    /// UI language for Controller & Mobile Remote ("en" or "id").
    pub language: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            venue_name: "SENDANA KTV".to_string(),
            welcome_top: String::new(),
            welcome_bottom: String::new(),
            venue_logo: None,
            venue_logo_size: 42,
            watermark_logo_size: 22,
            idle_video: None,
            remote_title: "Poetra Robinson".to_string(),
            credit_text: "BY POETRA ROBINSON".to_string(),
            port: 3000,
            default_volume: 100,
            next_banner_secs: 90,
            end_trigger_secs: 5,
            default_search_query: "karaoke".to_string(),
            append_karaoke_suffix: true,
            auto_check_update: true,
            dj_video_dir: String::new(),
            media_version: 1,
            language: "en".to_string(),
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
        self.dj_video_dir = self.dj_video_dir.trim().chars().take(400).collect();

        if self.port < 1024 {
            self.port = 3000;
        }
        self.default_volume = self.default_volume.min(100);
        self.next_banner_secs = self.next_banner_secs.min(600);
        self.end_trigger_secs = self.end_trigger_secs.clamp(1, 30);
        self.venue_logo_size = self.venue_logo_size.clamp(16, 160);
        self.watermark_logo_size = self.watermark_logo_size.clamp(12, 120);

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
        let lang = self.language.trim().to_ascii_lowercase();
        self.language = if lang == "id" {
            "id".to_string()
        } else {
            "en".to_string()
        };
    }

    /// Scans `dj_video_dir` (non-recursive) and returns sorted safe video filenames.
    pub fn list_dj_videos(&self) -> Vec<String> {
        let dir = self.dj_video_dir.trim();
        if dir.is_empty() {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut list: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if !path.is_file() {
                    return None;
                }
                let name = e.file_name().to_str()?.to_string();
                let ext = path.extension().and_then(|s| s.to_str())?;
                if normalize_video_ext(ext).is_some()
                    && !name.contains('/')
                    && !name.contains('\\')
                    && !name.contains("..")
                {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        list.sort_by_key(|s| s.to_lowercase());
        list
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

    pub fn custom_media_exists(data_dir: &Path, filename: &str) -> bool {
        Self::media_dir(data_dir).join(filename).exists()
    }

    pub fn has_venue_logo(&self) -> bool {
        !matches!(self.venue_logo.as_deref(), Some(""))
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

/// Inspects file magic bytes to verify the payload is genuinely a safe raster image
/// (PNG, JPEG, WebP, or GIF). Rejects disguised executables, scripts, HTML, and SVG.
pub fn detect_image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

const THEME_FILENAME: &str = "theme.json";

/// Persistent UI theme preferences & custom image asset references stored in `app_local_data_dir/theme.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct ThemeConfig {
    pub preset_id: String,
    pub accent: String,
    pub glass_opacity: u8,
    pub glass_blur: u8,
    pub bg_overlay: u8,
    pub bg_asset: Option<String>,
    pub deck_asset: Option<String>,
    pub logo_asset: Option<String>,
    /// Height in px for the custom footer logo in Control Station (16..=120, default 24).
    pub logo_size: u16,
    pub asset_version: u64,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            preset_id: "sendana-neon".to_string(),
            accent: "#f21375".to_string(),
            glass_opacity: 72,
            glass_blur: 18,
            bg_overlay: 58,
            bg_asset: None,
            deck_asset: None,
            logo_asset: None,
            logo_size: 24,
            asset_version: 1,
        }
    }
}

fn is_valid_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

impl ThemeConfig {
    pub fn sanitize(&mut self) {
        let pid: String = self.preset_id.trim().chars().take(40).collect();
        self.preset_id = if pid.is_empty() {
            "sendana-neon".to_string()
        } else {
            pid
        };
        if !is_valid_hex_color(&self.accent) {
            self.accent = "#f21375".to_string();
        }
        self.glass_opacity = self.glass_opacity.clamp(30, 95);
        self.glass_blur = self.glass_blur.clamp(0, 40);
        self.bg_overlay = self.bg_overlay.clamp(20, 90);
        self.logo_size = self.logo_size.clamp(16, 120);

        for slot in [&mut self.bg_asset, &mut self.deck_asset, &mut self.logo_asset] {
            if let Some(ref name) = slot {
                if !is_safe_filename(name) {
                    *slot = None;
                }
            }
        }
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(THEME_FILENAME);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| format!("Gagal membuat folder tema: {e}"))?;
        let path = data_dir.join(THEME_FILENAME);
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Gagal memformat tema: {e}"))?;
        std::fs::write(&path, json).map_err(|e| format!("Gagal menyimpan theme.json: {e}"))
    }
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
            language: "fr".to_string(),
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.port, 3000);
        assert_eq!(cfg.default_volume, 100);
        assert_eq!(cfg.next_banner_secs, 600);
        assert_eq!(cfg.end_trigger_secs, 1);
        assert_eq!(cfg.idle_video, None);
        assert_eq!(cfg.venue_logo, None);
        assert_eq!(cfg.language, "en");

        cfg.language = " ID ".to_string();
        cfg.sanitize();
        assert_eq!(cfg.language, "id");
    }

    #[test]
    fn extensions_are_strictly_allowlisted() {
        assert_eq!(normalize_video_ext(".MP4"), Some("mp4"));
        assert_eq!(normalize_video_ext("webm"), Some("webm"));
        assert_eq!(normalize_video_ext("exe"), None);
        assert_eq!(normalize_image_ext("PNG"), Some("png"));
        assert_eq!(normalize_image_ext("svg"), None);
    }

    #[test]
    fn detect_image_format_verifies_magic_bytes_and_rejects_malicious() {
        // Valid magic bytes
        assert_eq!(
            detect_image_format(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00]),
            Some("png")
        );
        assert_eq!(detect_image_format(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(detect_image_format(b"GIF89a\x01\x00"), Some("gif"));
        assert_eq!(detect_image_format(b"RIFF\x24\x00\x00\x00WEBP"), Some("webp"));

        // Malicious / disguised files must be rejected
        assert_eq!(detect_image_format(b"MZ\x90\x00\x03\x00\x00\x00"), None); // Windows PE .exe
        assert_eq!(detect_image_format(b"<svg onload=alert(1)>"), None); // SVG XSS
        assert_eq!(detect_image_format(b"#!/bin/bash\nrm -rf /"), None); // Shell script
        assert_eq!(detect_image_format(b"<html><script>evil()</script></html>"), None);
        assert_eq!(detect_image_format(b""), None);
    }

    #[test]
    fn theme_config_sanitizes_invalid_values() {
        let mut theme = ThemeConfig {
            preset_id: "   ".to_string(),
            accent: "javascript:alert(1)".to_string(),
            glass_opacity: 200,
            glass_blur: 99,
            bg_overlay: 5,
            logo_size: 200,
            bg_asset: Some("../secret.png".to_string()),
            deck_asset: Some("theme-deck.png".to_string()),
            logo_asset: Some("sub/evil.png".to_string()),
            asset_version: 2,
        };
        theme.sanitize();
        assert_eq!(theme.preset_id, "sendana-neon");
        assert_eq!(theme.accent, "#f21375");
        assert_eq!(theme.glass_opacity, 95);
        assert_eq!(theme.glass_blur, 40);
        assert_eq!(theme.bg_overlay, 20);
        assert_eq!(theme.logo_size, 120);
        assert_eq!(theme.bg_asset, None);
        assert_eq!(theme.deck_asset.as_deref(), Some("theme-deck.png"));
        assert_eq!(theme.logo_asset, None);
    }

    #[test]
    fn stage_visual_state_sanitizes_inputs() {
        let mut st = StageVisualState {
            dj_mode: true,
            video: "../evil.mp4".to_string(),
            text: "Happy Birthday!".to_string(),
            text_mode: "invalid".to_string(),
            text_effect: "hack".to_string(),
            text_font: "Comic Sans".to_string(),
            text_color: "not-a-color".to_string(),
            text_size: 250,
            marquee_speed: 99,
            text_position: "left".to_string(),
        };
        st.sanitize();
        assert_eq!(st.video, "");
        assert_eq!(st.text_mode, "off");
        assert_eq!(st.text_effect, "neon");
        assert_eq!(st.text_font, "Orbitron");
        assert_eq!(st.text_color, "#f21375");
        assert_eq!(st.text_size, 140);
        assert_eq!(st.marquee_speed, 10);
        assert_eq!(st.text_position, "bottom");
    }
}

pub const ALLOWED_DJ_FONTS: &[&str] = &[
    "Orbitron",
    "Audiowide",
    "Bebas Neue",
    "Anton",
    "Righteous",
    "Bungee",
    "Monoton",
    "Tilt Neon",
    "Cinzel",
    "Syne",
];

/// Real-time DJ / Videotron stage state (synced via SSE to Remote HP & Tauri events to Player/Controller).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct StageVisualState {
    /// When true, Player Stage displays the muted seamless loop video while YouTube audio continues in background.
    pub dj_mode: bool,
    /// Selected video filename from `AppConfig::dj_video_dir` (empty = use custom idle video if set).
    pub video: String,
    /// Videotron text message (guest request, birthday shoutout, DJ name, promo).
    pub text: String,
    /// "off" | "marquee" | "static"
    pub text_mode: String,
    /// "neon" | "rgb" | "pulse" | "clean"
    pub text_effect: String,
    /// One of the 10 bundled offline nightlife fonts.
    pub text_font: String,
    /// Hex color (#RRGGBB) used for Neon / Clean / Pulse effects.
    pub text_color: String,
    /// Font size in px (32..=140).
    pub text_size: u8,
    /// Marquee speed level (1..=10).
    pub marquee_speed: u8,
    /// "top" | "center" | "bottom"
    pub text_position: String,
}

impl Default for StageVisualState {
    fn default() -> Self {
        Self {
            dj_mode: false,
            video: String::new(),
            text: String::new(),
            text_mode: "off".to_string(),
            text_effect: "neon".to_string(),
            text_font: "Orbitron".to_string(),
            text_color: "#f21375".to_string(),
            text_size: 72,
            marquee_speed: 5,
            text_position: "bottom".to_string(),
        }
    }
}

impl StageVisualState {
    pub fn sanitize(&mut self) {
        self.text = self.text.trim().chars().take(200).collect();
        let v = self.video.trim();
        if v.contains('/') || v.contains('\\') || v.contains("..") {
            self.video = String::new();
        } else {
            self.video = v.chars().take(200).collect();
        }
        if !matches!(self.text_mode.as_str(), "off" | "marquee" | "static") {
            self.text_mode = "off".to_string();
        }
        if !matches!(self.text_effect.as_str(), "neon" | "rgb" | "pulse" | "clean") {
            self.text_effect = "neon".to_string();
        }
        if !ALLOWED_DJ_FONTS.contains(&self.text_font.as_str()) {
            self.text_font = "Orbitron".to_string();
        }
        if !is_valid_hex_color(&self.text_color) {
            self.text_color = "#f21375".to_string();
        }
        self.text_size = self.text_size.clamp(32, 140);
        self.marquee_speed = self.marquee_speed.clamp(1, 10);
        if !matches!(self.text_position.as_str(), "top" | "center" | "bottom") {
            self.text_position = "bottom".to_string();
        }
    }
}
