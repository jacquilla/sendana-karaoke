use std::sync::OnceLock;
use serde::Serialize;
use serde_json::{json, Value};

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub id: String,
    pub title: String,
    pub thumb: String,
    pub timestamp: String,
}

/// Searches YouTube directly via the public Innertube search endpoint (no Node.js needed).
pub async fn search_youtube(query: &str) -> Vec<SearchResult> {
    let client = HTTP_CLIENT.get_or_init(reqwest::Client::new);
    let body = json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20241001.00.00",
                "hl": "id",
                "gl": "ID"
            }
        },
        "query": query
    });

    let resp = match client
        .post("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };

    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let mut results = Vec::new();
    extract_videos(&data, &mut results, 15);
    results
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
