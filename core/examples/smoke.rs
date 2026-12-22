//! Host-side check of the core against the real service, read-only:
//!   cargo run -p blink-core --example smoke -- <file.blinksession> <passphrase> <state dir>
//! Imports the session file, lists cameras and clips, downloads one thumbnail through the
//! media server (twice: Blink, then cache). If Blink renewed the tokens meanwhile, the
//! session file is rewritten (same passphrase) so it stays usable; the old one is kept as .bak.

use blink_core::{blink::Blink, media};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};

fn tokens(dir: &PathBuf) -> (String, String) {
    let j: Value = serde_json::from_slice(&std::fs::read(dir.join("session.dat")).unwrap()).unwrap();
    (
        j["access_token"].as_str().unwrap_or("").to_string(),
        j["refresh_token"].as_str().unwrap_or("").to_string(),
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let (file, pass, dir) = (PathBuf::from(&a[1]), &a[2], PathBuf::from(&a[3]));
    let blink = Blink::new(dir.join("data"))?;
    blink.import_session(&std::fs::read(&file)?, pass).await?;
    let before = tokens(&dir.join("data"));
    println!("import ok, account email present: {}", blink.status().await.is_some_and(|e| !e.is_empty()));

    let home = blink.homescreen().await?;
    let mut first_thumb = None;
    for key in ["cameras", "owls", "doorbells"] {
        let list = home[key].as_array().cloned().unwrap_or_default();
        println!("{key}: {}", list.len());
        for d in &list {
            println!("  - type={} status={} thumbnail={}", d["type"], d["status"], shape(&d["thumbnail"]));
        }
    }
    let page = blink.media_page(None).await?;
    let clips = page["media"].as_array().cloned().unwrap_or_default();
    println!("clips on first page: {}, more: {}", clips.len(), !page["pagination_key"].is_null());
    if let (Some(a), Some(b)) = (clips.first(), clips.last()) {
        println!("page 1 spans {} .. {}", a["created_at"], b["created_at"]);
    }
    let key = match &page["pagination_key"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    if let Some(k) = &key {
        let p2 = blink.media_page(Some(k)).await?;
        println!(
            "page 2: {} clips, next key present: {}",
            p2["media"].as_array().map(|a| a.len()).unwrap_or(0),
            !p2["pagination_key"].is_null()
        );
    }
    if let Some(c) = clips.first() {
        println!("first clip keys: {:?}", c.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
        println!("clip thumbnail shape: {}  media shape: {}", shape(&c["thumbnail"]), shape(&c["media"]));
        first_thumb = clips.iter().find_map(|c| {
            let u = url::Url::parse(c["thumbnail"].as_str()?).ok()?;
            Some(match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            })
        });
    }

    let m = media::Media::new(blink.clone(), dir.join("cache"));
    let (port, listener) = media::bind()?;
    tokio::spawn(media::serve(listener, m.clone()));
    if let Some(t) = first_thumb.filter(|t| t.starts_with('/')) {
        let url = format!("http://127.0.0.1:{port}/{}/media?k=t&p={}", m.token, urlencode(&t));
        for round in ["blink", "memory"] {
            let t0 = Instant::now();
            let r = reqwest::get(&url).await?;
            println!("thumbnail via {round}: HTTP {} {:?} {} bytes in {:?}", r.status().as_u16(),
                r.headers().get("content-type").cloned(), r.bytes().await?.len(), t0.elapsed());
        }
        // A second instance over the same directory only has the disk store.
        let m2 = media::Media::new(blink.clone(), dir.join("cache"));
        let t0 = Instant::now();
        let (ctype, data) = m2.fetch(&t, media::Keep::Thumb).await?;
        println!("thumbnail via disk: {ctype} {} bytes in {:?}, usage {:?}", data.len(), t0.elapsed(), m2.usage());
        let bad = reqwest::get(format!("http://127.0.0.1:{port}/wrong/media?p=%2Fx")).await?;
        println!("wrong token: HTTP {}", bad.status().as_u16());
    }

    let after = tokens(&dir.join("data"));
    if after != before {
        let bak = file.with_extension("blinksession.bak");
        if !bak.exists() {
            std::fs::copy(&file, &bak)?;
        }
        std::fs::write(&file, blink.export_session(pass).await?)?;
        println!("tokens were renewed (refresh token changed: {}): session file rewritten", after.1 != before.1);
    } else {
        println!("tokens unchanged");
    }
    Ok(())
}

/// The form of a value without its content: digits become 9, letters a.
fn shape(v: &Value) -> String {
    match v.as_str() {
        Some(s) => s.chars().map(|c| if c.is_ascii_digit() { '9' } else if c.is_alphabetic() { 'a' } else { c }).collect(),
        None => v.to_string().chars().map(|c| if c.is_ascii_digit() { '9' } else { c }).collect(),
    }
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
