//! Runs the phone interface in a desktop browser, for working on `ui/` without a phone:
//!   cargo run -p blink-core --example devserver -- <state dir> [port]
//! then open http://127.0.0.1:<port>/ (use the browser's phone-size view).
//!
//! `window.__TAURI__` is replaced by a shim that posts each command here. Covers signing
//! in by session file, cameras, clips, thumbnails, clip playback and the cache; live view,
//! downloads and deletion need the real app.

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use blink_core::{api, blink::Blink, media, media::Media};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

const SHIM: &str = r#"
window.__TAURI__ = {
  core: {
    invoke: async (cmd, args) => {
      const r = await fetch("/invoke/" + cmd, { method: "POST", body: JSON.stringify(args || {}) });
      const v = await r.json();
      if (!r.ok) throw v;
      return v;
    },
  },
  event: { listen: async () => () => {} },
};
"#;

struct Dev {
    blink: Arc<Blink>,
    media: Arc<Media>,
    media_port: u16,
    ui: PathBuf,
}

async fn invoke(State(d): State<Arc<Dev>>, Path(cmd): Path<String>, body: Bytes) -> Response {
    let a: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let out: anyhow::Result<Value> = async {
        Ok(match cmd.as_str() {
            "session_status" => {
                let email = d.blink.status().await;
                json!({
                    "logged_in": email.is_some(),
                    "email": email,
                    "media_base": format!("http://127.0.0.1:{}/{}", d.media_port, d.media.token),
                })
            }
            "import_session" => {
                let content = a["content"].as_str().unwrap_or("");
                d.blink
                    .import_session(content.as_bytes(), a["passphrase"].as_str().unwrap_or(""))
                    .await?;
                Value::Null
            }
            "get_home" => api::home(&d.blink).await?,
            "list_clips" => api::clips(&d.blink, a["paginationKey"].as_str()).await?,
            "cache_usage" => {
                let (thumbs, clips) = d.media.usage();
                json!({ "thumbs": thumbs, "clips": clips })
            }
            "clear_cache" => json!(d.media.clear()),
            "logout" => {
                d.blink.logout().await;
                d.media.clear();
                Value::Null
            }
            "stop_live" => Value::Null,
            other => anyhow::bail!("{other} is not available in the browser preview"),
        })
    }
    .await;
    let (status, v) = match out {
        Ok(v) => (StatusCode::OK, v),
        Err(e) => (StatusCode::BAD_REQUEST, json!(e.to_string())),
    };
    (status, [(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response()
}

async fn file(d: Arc<Dev>, name: String) -> Response {
    if name == "__shim.js" {
        return ([(header::CONTENT_TYPE, "text/javascript")], SHIM).into_response();
    }
    if name.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(mut data) = std::fs::read(d.ui.join(&name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ctype = match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js") => "text/javascript",
        _ => "application/octet-stream",
    };
    if name == "index.html" {
        let html = String::from_utf8_lossy(&data)
            .replace("<script src=\"vendor/mpegts.js\">", "<script src=\"__shim.js\"></script>\n  <script src=\"vendor/mpegts.js\">");
        data = html.into_bytes();
    }
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "no-store")], data).into_response()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(a.get(1).expect("usage: devserver <state dir> [port]"));
    let port: u16 = a.get(2).and_then(|p| p.parse().ok()).unwrap_or(1420);
    let blink = Blink::new(dir.join("data"))?;
    let media = Media::new(blink.clone(), dir.join("cache"));
    let (media_port, listener) = media::bind()?;
    tokio::spawn(media::serve(listener, media.clone()));
    let dev = Arc::new(Dev {
        blink,
        media,
        media_port,
        ui: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui"),
    });
    let app = Router::new()
        .route("/invoke/{cmd}", post(invoke))
        .route("/", get(|State(d): State<Arc<Dev>>| file(d, "index.html".into())))
        .route("/{*name}", get(|State(d): State<Arc<Dev>>, Path(name): Path<String>| file(d, name)))
        .with_state(dev);
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("http://127.0.0.1:{port}/");
    axum::serve(l, app).await?;
    Ok(())
}
