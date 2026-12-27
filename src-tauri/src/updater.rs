use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/jacquilla/sendana-karaoke/releases/latest";
const ALLOWED_DOWNLOAD_PREFIX: &str =
    "https://github.com/jacquilla/sendana-karaoke/releases/download/";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub available: bool,
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub release_url: String,
    pub changelog: String,
}

fn parse_semver(ver: &str) -> Option<(u32, u32, u32)> {
    let clean = ver.trim().trim_start_matches(['v', 'V']);
    let core = clean.split('-').next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

pub fn is_allowed_download_url(url: &str) -> bool {
    url.starts_with(ALLOWED_DOWNLOAD_PREFIX) && url.ends_with(".exe")
}

pub fn format_changelog(body: &str) -> String {
    let cleaned = body.trim().replace("\r\n", "\n");
    if cleaned.is_empty() {
        return String::new();
    }
    let mut chars = cleaned.chars();
    let truncated: String = chars.by_ref().take(600).collect();
    if chars.next().is_some() {
        format!("{}...", truncated.trim_end())
    } else {
        truncated
    }
}

/// Lean GitHub Releases update checker (zero extra crates).
pub async fn check_for_update() -> Result<UpdateInfo, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent(format!("sendana-karaoke/{CURRENT_VERSION}"))
        .build()
        .map_err(|e| format!("Gagal membuat HTTP client: {e}"))?;

    let resp = client
        .get(GITHUB_LATEST_RELEASE_URL)
        .send()
        .await
        .map_err(|e| format!("Gagal memeriksa update: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub API mengembalikan HTTP {}", resp.status().as_u16()));
    }

    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("Gagal membaca respons GitHub Release: {e}"))?;

    let tag = data
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let release_url = data
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://github.com/jacquilla/sendana-karaoke/releases/latest")
        .to_string();

    let download_url = data
        .get("assets")
        .and_then(|v| v.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                let url = a.get("browser_download_url")?.as_str()?;
                if is_allowed_download_url(url) {
                    Some(url.to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default();

    let changelog = format_changelog(
        data.get("body")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    );

    let latest_version = tag.trim_start_matches(['v', 'V']).to_string();
    let available = is_newer_version(CURRENT_VERSION, &latest_version) && !download_url.is_empty();

    Ok(UpdateInfo {
        available,
        current_version: CURRENT_VERSION.to_string(),
        latest_version,
        download_url,
        release_url,
        changelog,
    })
}

/// Downloads the verified NSIS installer from GitHub Releases and launches it.
pub async fn download_and_launch_installer(download_url: &str) -> Result<String, String> {
    if !is_allowed_download_url(download_url) {
        return Err("URL installer tidak valid atau bukan dari repositori resmi.".to_string());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("sendana-karaoke/{CURRENT_VERSION}"))
        .build()
        .map_err(|e| format!("Gagal membuat HTTP client: {e}"))?;

    let resp = client
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("Gagal mengunduh installer: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Gagal mengunduh installer (HTTP {})", resp.status().as_u16()));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Gagal membaca file installer: {e}"))?;

    // Verify Windows PE executable magic bytes ('MZ')
    if bytes.len() < 2 || &bytes[..2] != b"MZ" {
        return Err("File yang diunduh bukan installer Windows (.exe) yang valid.".to_string());
    }

    let installer_path = std::env::temp_dir().join("sendana-karaoke-update-setup.exe");
    tokio::fs::write(&installer_path, &bytes)
        .await
        .map_err(|e| format!("Gagal menyimpan installer sementara: {e}"))?;

    #[cfg(windows)]
    {
        std::process::Command::new(&installer_path)
            .spawn()
            .map_err(|e| format!("Gagal menjalankan installer: {e}"))?;
    }

    Ok(installer_path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer_version("2.1.0", "2.1.1"));
        assert!(is_newer_version("2.1.0", "v2.2.0"));
        assert!(is_newer_version("2.1.0", "3.0.0"));
        assert!(!is_newer_version("2.1.0", "2.1.0"));
        assert!(!is_newer_version("2.1.0", "2.0.9"));
        assert!(!is_newer_version("2.1.0", "invalid"));
    }

    #[test]
    fn validates_official_release_download_url() {
        assert!(is_allowed_download_url(
            "https://github.com/jacquilla/sendana-karaoke/releases/download/v2.2.0/Sendana_2.2.0_x64-setup.exe"
        ));
        assert!(!is_allowed_download_url("https://evil.com/malware.exe"));
        assert!(!is_allowed_download_url(
            "https://github.com/jacquilla/sendana-karaoke/releases/download/v2.2.0/notes.txt"
        ));
    }

    #[test]
    fn formats_and_truncates_changelog() {
        assert_eq!(format_changelog("   "), "");
        assert_eq!(format_changelog("Line 1\r\nLine 2"), "Line 1\nLine 2");
        let long = "a".repeat(650);
        let out = format_changelog(&long);
        assert!(out.ends_with("..."));
        assert_eq!(out.chars().count(), 603);
    }
}
