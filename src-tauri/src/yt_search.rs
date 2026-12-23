use std::sync::OnceLock;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SearchResult {
    pub id: String,
    pub title: String,
    pub thumb: String,
    pub timestamp: String,
}

/// Searches YouTube directly via the public Innertube search endpoint (no Node.js needed).
pub async fn search_youtube(query: &str) -> Result<Vec<SearchResult>, String> {
    let client = HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    });
    let body = json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20250101.00.00",
                "hl": "id",
                "gl": "ID"
            }
        },
        "query": query
    });

    let resp = client
        .post("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "Koneksi ke YouTube timeout (cek jaringan)".to_string()
            } else {
                format!("Gagal menghubungi YouTube: {e}")
            }
        })?;

    if !resp.status().is_success() {
        return Err(format!("YouTube mengembalikan status HTTP {}", resp.status().as_u16()));
    }

    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("Gagal membaca hasil pencarian YouTube: {e}"))?;

    let mut results = Vec::new();
    extract_videos(&data, &mut results, 15);
    Ok(results)
}

fn extract_videos(node: &Value, out: &mut Vec<SearchResult>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    match node {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer") {
                if let Some(id) = vr.get("videoId").and_then(|v| v.as_str()) {
                    let title = vr
                        .pointer("/title/runs/0/text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown Title")
                        .to_string();
                    let thumb = vr
                        .pointer("/thumbnail/thumbnails/0/url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"));
                    let timestamp = vr
                        .pointer("/lengthText/simpleText")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();

                    out.push(SearchResult {
                        id: id.to_string(),
                        title,
                        thumb,
                        timestamp,
                    });
                    return;
                }
            }
            for val in map.values() {
                if out.len() >= limit {
                    break;
                }
                extract_videos(val, out, limit);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if out.len() >= limit {
                    break;
                }
                extract_videos(item, out, limit);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_videos_parses_and_limits_results() {
        let sample = json!({
            "contents": [
                {
                    "videoRenderer": {
                        "videoId": "abc123XYZ01",
                        "title": { "runs": [{ "text": "Lagu Karaoke 1" }] },
                        "lengthText": { "simpleText": "4:12" }
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "def456XYZ02",
                        "title": { "runs": [{ "text": "Lagu Karaoke 2" }] },
                        "thumbnail": { "thumbnails": [{ "url": "https://img.example/2.jpg" }] }
                    }
                }
            ]
        });
        let mut out = Vec::new();
        extract_videos(&sample, &mut out, 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "abc123XYZ01");
        assert_eq!(out[0].title, "Lagu Karaoke 1");
        assert_eq!(out[0].thumb, "https://i.ytimg.com/vi/abc123XYZ01/hqdefault.jpg");
        assert_eq!(out[0].timestamp, "4:12");

        let mut all = Vec::new();
        extract_videos(&sample, &mut all, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].thumb, "https://img.example/2.jpg");
        assert_eq!(all[1].timestamp, "");
    }
}
