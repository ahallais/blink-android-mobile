//! Blink's answers reduced to what the interface shows.

use crate::blink::Blink;
use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
struct Device {
    id: u64,
    kind: &'static str,
    name: String,
    model: String,
    serial: String,
    network_id: u64,
    network_name: String,
    status: String,
    battery: Option<String>,
    armed: bool,
    temperature_f: Option<f64>,
    wifi: Option<i64>,
    thumbnail: Option<String>,
}

fn thumbnail_path(acct: u64, network: u64, model: &str, id: u64, v: &Value) -> Option<String> {
    if let Some(ts) = v.as_u64() {
        return Some(format!(
            "/api/v3/media/accounts/{acct}/networks/{network}/{model}/{id}/thumbnail/thumbnail.jpg?ts={ts}&ext="
        ));
    }
    let s = v.as_str()?;
    if s.is_empty() {
        None
    } else if s.contains('?') {
        Some(s.to_string())
    } else {
        Some(format!("{s}.jpg"))
    }
}

/// Cameras, Minis and doorbells of the account, with their networks.
pub async fn home(blink: &Blink) -> Result<Value> {
    let acct = blink.account_id().await?;
    let home = blink.homescreen().await?;
    let networks: Vec<(u64, String, bool)> = home["networks"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|n| {
                    (
                        n["id"].as_u64().unwrap_or(0),
                        n["name"].as_str().unwrap_or("").to_string(),
                        n["armed"].as_bool().unwrap_or(false),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut devices = Vec::new();
    for (key, kind) in [("cameras", "camera"), ("owls", "owl"), ("doorbells", "doorbell")] {
        for d in home[key].as_array().into_iter().flatten() {
            let id = d["id"].as_u64().unwrap_or(0);
            let network_id = d["network_id"].as_u64().unwrap_or(0);
            let model = d["type"].as_str().unwrap_or(kind).to_string();
            devices.push(Device {
                id,
                kind,
                name: d["name"].as_str().unwrap_or("Camera").to_string(),
                serial: d["serial"].as_str().unwrap_or("").to_string(),
                network_id,
                network_name: networks
                    .iter()
                    .find(|n| n.0 == network_id)
                    .map(|n| n.1.clone())
                    .unwrap_or_default(),
                status: d["status"].as_str().unwrap_or("").to_string(),
                battery: d["battery"].as_str().map(|s| s.to_string()),
                armed: d["enabled"].as_bool().unwrap_or(false),
                temperature_f: d["signals"]["temp"].as_f64(),
                wifi: d["signals"]["wifi"].as_i64(),
                thumbnail: thumbnail_path(acct, network_id, &model, id, &d["thumbnail"]),
                model,
            });
        }
    }
    Ok(json!({
        "devices": devices,
        "networks": networks.iter().map(|n| json!({"id": n.0, "name": n.1, "armed": n.2})).collect::<Vec<_>>(),
    }))
}

/// Keep only the path of a Blink media URL (the local proxy re-adds the regional host).
fn media_path(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    if s.starts_with('/') {
        return Some(s.to_string());
    }
    let u = url::Url::parse(s).ok()?;
    if !u.host_str()?.ends_with(".immedia-semi.com") {
        return None;
    }
    Some(match u.query() {
        Some(q) => format!("{}?{}", u.path(), q),
        None => u.path().to_string(),
    })
}

/// One page of recorded clips, newest first, and the key of the next page.
pub async fn clips(blink: &Blink, pagination_key: Option<&str>) -> Result<Value> {
    let page = blink.media_page(pagination_key).await?;
    let mut clips = Vec::new();
    for m in page["media"].as_array().into_iter().flatten() {
        if m["deleted"].as_bool() == Some(true) {
            continue;
        }
        let Some(media) = media_path(&m["media"]) else {
            continue;
        };
        // Ids exceed JavaScript's safe integer range, so they travel as strings.
        clips.push(json!({
            "id": m["id"].as_u64().map(|v| v.to_string()),
            "created_at": m["created_at"],
            "device_id": m["device_id"],
            "device_name": m["device_name"],
            "source": m["source"],
            "watched": m["watched"],
            "seconds": m["clip_length"],
            "thumbnail": media_path(&m["thumbnail"]),
            "media": media,
        }));
    }
    let next = match &page["pagination_key"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    Ok(json!({ "clips": clips, "next": next }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_urls_are_reduced_to_blink_paths() {
        let p = |s: &str| media_path(&json!(s));
        assert_eq!(p("/api/v3/x/thumbnail"), Some("/api/v3/x/thumbnail".into()));
        assert_eq!(
            p("https://rest-prde.immedia-semi.com/api/v3/x/clip?a=1"),
            Some("/api/v3/x/clip?a=1".into())
        );
        assert_eq!(p("https://example.com/api/v3/x"), None);
        assert_eq!(media_path(&Value::Null), None);
    }

    #[test]
    fn camera_previews_get_one_address_per_snapshot() {
        let t = |v: Value| thumbnail_path(1, 2, "owl", 3, &v);
        assert!(t(json!(1700000000u64)).unwrap().ends_with("thumbnail.jpg?ts=1700000000&ext="));
        assert_eq!(t(json!("/a/b?ts=5&ext=")), Some("/a/b?ts=5&ext=".into()));
        assert_eq!(t(json!("/a/b")), Some("/a/b.jpg".into()));
        assert_eq!(t(json!("")), None);
    }
}
