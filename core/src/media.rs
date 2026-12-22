//! Loopback HTTP server that lets the webview load authenticated Blink media:
//! thumbnails, clips (with Range support for seeking) and the live MPEG-TS stream.
//! Every URL carries a random per-run token so other local apps cannot use it.
//!
//! Media that never changes is cached on disk in two independent stores, so that
//! watching a lot of clips never pushes the (small, constantly needed) thumbnails out:
//!   thumbs/  camera previews and clip thumbnails
//!   clips/   recorded videos

use crate::blink::Blink;
use anyhow::{bail, Result};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use bytes::Bytes;
use reqwest::Method;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::Write,
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::SystemTime,
};
use tokio::sync::{mpsc, Semaphore};
use tokio_stream::{wrappers::ReceiverStream, StreamExt};

/// Clips held in memory, so that playing, seeking and saving one downloads it once.
const MEM_CLIPS: usize = 4;
const MEM_CLIP_MAX: usize = 32 * 1024 * 1024;
/// Thumbnails held in memory: scrolling back up the list does not touch the disk.
const MEM_THUMBS_BYTES: usize = 12 * 1024 * 1024;
/// Size limits of the on-disk stores; the least recently used files go first.
const THUMBS_DISK_MAX: u64 = 256 * 1024 * 1024;
const CLIPS_DISK_MAX: u64 = 1024 * 1024 * 1024;
/// Simultaneous downloads from Blink (a fast scroll asks for dozens of thumbnails).
const PARALLEL_DOWNLOADS: usize = 6;

/// What may be done with a media file once it is downloaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keep {
    /// It can change behind the same URL: always ask Blink.
    No,
    /// An image that never changes.
    Thumb,
    /// A recorded clip.
    Clip,
}

impl Keep {
    fn from_query(k: Option<&str>) -> Self {
        match k {
            Some("t") => Keep::Thumb,
            Some(_) => Keep::Clip,
            None => Keep::No,
        }
    }
}

/// One on-disk store: a directory, its size limit and its current size.
struct Store {
    dir: PathBuf,
    max: u64,
    used: AtomicU64,
}

impl Store {
    fn new(dir: PathBuf, max: u64) -> Self {
        std::fs::create_dir_all(&dir).ok();
        let used = AtomicU64::new(prune(&dir, max, true));
        Self { dir, max, used }
    }

    /// Cache file of a media path. The account id is part of the key, so one
    /// account never reads what another one stored.
    fn file(&self, account: u64, path: &str) -> PathBuf {
        let hash = Sha256::digest(format!("{account}\n{path}").as_bytes());
        self.dir.join(hash.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    async fn put(&self, file: PathBuf, ctype: String, data: Bytes) {
        let written = tokio::task::spawn_blocking(move || write_entry(&file, &ctype, &data)).await;
        if let Ok(Ok(n)) = written {
            if self.used.fetch_add(n, Ordering::Relaxed) + n > self.max {
                let (dir, target) = (self.dir.clone(), self.max / 10 * 8);
                if let Ok(left) = tokio::task::spawn_blocking(move || prune(&dir, target, false)).await {
                    self.used.store(left, Ordering::Relaxed);
                }
            }
        }
    }

    fn remove(&self, file: &FsPath) {
        if let Ok(meta) = std::fs::metadata(file) {
            if std::fs::remove_file(file).is_ok() {
                // Not exact under a concurrent write; the next prune recounts anyway.
                let used = self.used.load(Ordering::Relaxed);
                self.used.store(used.saturating_sub(meta.len()), Ordering::Relaxed);
            }
        }
    }

    fn clear(&self) -> u64 {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        self.used.swap(0, Ordering::Relaxed)
    }
}

/// Small in-memory layer in front of the disk: (path, content type, bytes), oldest first.
#[derive(Default)]
struct Memory {
    clips: VecDeque<(String, String, Bytes)>,
    thumbs: VecDeque<(String, String, Bytes)>,
    thumbs_bytes: usize,
}

impl Memory {
    fn get(&self, path: &str) -> Option<(String, Bytes)> {
        self.clips
            .iter()
            .chain(self.thumbs.iter())
            .find(|(p, _, _)| p == path)
            .map(|(_, c, d)| (c.clone(), d.clone()))
    }

    fn put(&mut self, path: &str, ctype: &str, data: &Bytes) {
        if self.get(path).is_some() {
            return;
        }
        let entry = (path.to_string(), ctype.to_string(), data.clone());
        if ctype.starts_with("video/") {
            if data.len() <= MEM_CLIP_MAX {
                if self.clips.len() >= MEM_CLIPS {
                    self.clips.pop_front();
                }
                self.clips.push_back(entry);
            }
        } else if ctype.starts_with("image/") && data.len() <= MEM_THUMBS_BYTES / 8 {
            self.thumbs_bytes += data.len();
            self.thumbs.push_back(entry);
            while self.thumbs_bytes > MEM_THUMBS_BYTES {
                match self.thumbs.pop_front() {
                    Some(old) => self.thumbs_bytes -= old.2.len(),
                    None => break,
                }
            }
        }
    }

    fn forget(&mut self, path: &str) {
        self.clips.retain(|(p, _, _)| p != path);
        if let Some(i) = self.thumbs.iter().position(|(p, _, _)| p == path) {
            if let Some(old) = self.thumbs.remove(i) {
                self.thumbs_bytes -= old.2.len();
            }
        }
    }
}

pub struct Media {
    pub blink: Arc<Blink>,
    pub token: String,
    pub lives: Mutex<HashMap<String, mpsc::Receiver<Bytes>>>,
    memory: Mutex<Memory>,
    thumbs: Store,
    clips: Store,
    downloads: Semaphore,
}

impl Media {
    /// `dir` is the app cache directory; the two stores are created inside it.
    pub fn new(blink: Arc<Blink>, dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            blink,
            token: uuid::Uuid::new_v4().simple().to_string(),
            lives: Mutex::new(HashMap::new()),
            memory: Mutex::new(Memory::default()),
            thumbs: Store::new(dir.join("thumbs"), THUMBS_DISK_MAX),
            clips: Store::new(dir.join("clips"), CLIPS_DISK_MAX),
            downloads: Semaphore::new(PARALLEL_DOWNLOADS),
        })
    }

    fn store(&self, keep: Keep) -> Option<&Store> {
        match keep {
            Keep::No => None,
            Keep::Thumb => Some(&self.thumbs),
            Keep::Clip => Some(&self.clips),
        }
    }

    /// Get a media file: from memory, else from the disk store, else from Blink
    /// (and then it is stored for the next time, when `keep` allows it).
    pub async fn fetch(&self, path: &str, keep: Keep) -> Result<(String, Bytes)> {
        if !path.starts_with('/') || path.starts_with("//") {
            bail!("Invalid media path");
        }
        if let Some(hit) = self.memory.lock().unwrap().get(path) {
            return Ok(hit);
        }
        let store = self.store(keep);
        let file = match store {
            Some(s) => Some(s.file(self.blink.account_id().await?, path)),
            None => None,
        };
        if let Some(f) = file.clone() {
            let hit = tokio::task::spawn_blocking(move || read_entry(&f)).await;
            if let Ok(Some((ctype, data))) = hit {
                self.memory.lock().unwrap().put(path, &ctype, &data);
                return Ok((ctype, data));
            }
        }
        let _slot = self.downloads.acquire().await?;
        // Someone else may have fetched the same file while this request waited.
        if let Some(hit) = self.memory.lock().unwrap().get(path) {
            return Ok(hit);
        }
        let r = self.blink.send(Method::GET, path, None).await?;
        if !r.status().is_success() {
            bail!("Blink returned HTTP {}", r.status().as_u16());
        }
        let ctype = r
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let data = r.bytes().await?;
        drop(_slot);
        let wanted = match keep {
            Keep::No => false,
            Keep::Thumb => ctype.starts_with("image/"),
            Keep::Clip => ctype.starts_with("video/"),
        };
        if keep != Keep::No || ctype.starts_with("video/") {
            self.memory.lock().unwrap().put(path, &ctype, &data);
        }
        if let (Some(s), Some(f), true) = (store, file, wanted && !ctype.contains('\n') && !data.is_empty()) {
            s.put(f, ctype.clone(), data.clone()).await;
        }
        Ok((ctype, data))
    }

    /// Drop a media file from the caches (it was deleted from the account).
    pub async fn forget(&self, path: &str) {
        self.memory.lock().unwrap().forget(path);
        if let Ok(account) = self.blink.account_id().await {
            for s in [&self.thumbs, &self.clips] {
                s.remove(&s.file(account, path));
            }
        }
    }

    /// Empty every cache (sign-out, "Clear cache"). Returns the disk space freed.
    pub fn clear(&self) -> u64 {
        *self.memory.lock().unwrap() = Memory::default();
        self.thumbs.clear() + self.clips.clear()
    }

    /// Bytes on disk: (thumbnails, clips).
    pub fn usage(&self) -> (u64, u64) {
        (
            self.thumbs.used.load(Ordering::Relaxed),
            self.clips.used.load(Ordering::Relaxed),
        )
    }
}

/// A cache file is the content type, a line feed, then the media bytes.
fn read_entry(file: &FsPath) -> Option<(String, Bytes)> {
    let raw = std::fs::read(file).ok()?;
    let nl = raw.iter().take(128).position(|&b| b == b'\n')?;
    let ctype = std::str::from_utf8(&raw[..nl]).ok()?.to_string();
    // Mark it as recently used, so that pruning removes it last.
    if let Ok(f) = std::fs::File::options().write(true).open(file) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some((ctype, Bytes::from(raw).slice(nl + 1..)))
}

fn write_entry(file: &FsPath, ctype: &str, data: &[u8]) -> std::io::Result<u64> {
    // Written under a temporary name first: a crash never leaves half a clip behind.
    let tmp = file.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let done = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(ctype.as_bytes())?;
        f.write_all(b"\n")?;
        f.write_all(data)?;
        drop(f);
        std::fs::rename(&tmp, file)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map(|()| (ctype.len() + 1 + data.len()) as u64)
}

/// Delete the least recently used cache files until at most `target` bytes are left.
/// Returns the size that remains. At startup, leftover temporary files go too.
fn prune(dir: &FsPath, target: u64, startup: bool) -> u64 {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let path = e.path();
        if path.extension().is_some_and(|x| x == "tmp") {
            if startup {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        files.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), path));
    }
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (_, len, path) in &files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
    total
}

#[derive(Deserialize)]
struct MediaQuery {
    p: String,
    /// Present when the media never changes: "t" thumbnail, "c" clip.
    k: Option<String>,
}

fn parse_range(h: &HeaderMap, len: usize) -> Option<(usize, usize)> {
    let v = h.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?;
    let (a, b) = v.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let n: usize = b.parse().ok()?;
        (len.saturating_sub(n), len - 1)
    } else {
        let start: usize = a.parse().ok()?;
        let end = if b.is_empty() {
            len - 1
        } else {
            b.parse::<usize>().ok()?.min(len - 1)
        };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

async fn media(
    State(m): State<Arc<Media>>,
    Path(token): Path<String>,
    Query(q): Query<MediaQuery>,
    headers: HeaderMap,
) -> Response {
    if token != m.token {
        return StatusCode::FORBIDDEN.into_response();
    }
    let keep = Keep::from_query(q.k.as_deref());
    let (ctype, data) = match m.fetch(&q.p, keep).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let len = data.len();
    let mut out = HeaderMap::new();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ctype).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    // The address changes at every start (port and token), so the webview's own
    // disk cache would only fill up with entries it can never use again.
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    match parse_range(&headers, len) {
        Some((start, end)) => {
            if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")) {
                out.insert(header::CONTENT_RANGE, v);
            }
            (StatusCode::PARTIAL_CONTENT, out, Body::from(data.slice(start..=end))).into_response()
        }
        None => (StatusCode::OK, out, Body::from(data)).into_response(),
    }
}

async fn live(State(m): State<Arc<Media>>, Path((token, sid)): Path<(String, String)>) -> Response {
    if token != m.token {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(rx) = m.lives.lock().unwrap().remove(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let stream = ReceiverStream::new(rx).map(Ok::<_, std::convert::Infallible>);
    let mut out = HeaderMap::new();
    out.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    (StatusCode::OK, out, Body::from_stream(stream)).into_response()
}

/// Bind on a random loopback port. Returns the port and the listener to hand to `serve`.
pub fn bind() -> Result<(u16, std::net::TcpListener)> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    Ok((listener.local_addr()?.port(), listener))
}

/// Serve until the process ends. Must run inside the tokio runtime.
pub async fn serve(listener: std::net::TcpListener, media: Arc<Media>) {
    let app = Router::new()
        .route("/{token}/media", get(self::media))
        .route("/{token}/live/{sid}", get(live))
        .with_state(media);
    match tokio::net::TcpListener::from_std(listener) {
        Ok(l) => {
            let _ = axum::serve(l, app).await;
        }
        Err(e) => eprintln!("media server failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_cache_round_trip_and_prune() {
        let dir = std::env::temp_dir().join(format!("blink-viewer-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        assert!(read_entry(&a).is_none());
        let n = write_entry(&a, "video/mp4", &[7u8; 1000]).unwrap();
        assert_eq!(n, 1010);
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_entry(&b, "image/jpeg", b"\nraw\nbytes").unwrap();
        let (ctype, data) = read_entry(&b).unwrap();
        assert_eq!((ctype.as_str(), &data[..]), ("image/jpeg", &b"\nraw\nbytes"[..]));
        std::fs::write(dir.join("x.tmp"), b"left over").unwrap();

        // Nothing to remove while under the limit, except the temporary file at startup.
        assert_eq!(prune(&dir, 5000, true), 1010 + 21);
        assert!(!dir.join("x.tmp").exists());
        // Reading "a" makes it the most recently used one, so "b" is evicted first.
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(read_entry(&a).unwrap().1.len(), 1000);
        assert_eq!(prune(&dir, 1010, false), 1010);
        assert!(a.exists() && !b.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_keeps_recent_thumbnails_within_budget() {
        let mut m = Memory::default();
        let img = Bytes::from(vec![1u8; 1024 * 1024]);
        for i in 0..20 {
            m.put(&format!("/t/{i}"), "image/jpeg", &img);
        }
        assert!(m.thumbs_bytes <= MEM_THUMBS_BYTES);
        assert!(m.get("/t/0").is_none() && m.get("/t/19").is_some());
        m.forget("/t/19");
        assert!(m.get("/t/19").is_none());
        assert_eq!(m.thumbs_bytes, m.thumbs.iter().map(|t| t.2.len()).sum::<usize>());

        let clip = Bytes::from(vec![2u8; 10]);
        for i in 0..MEM_CLIPS + 2 {
            m.put(&format!("/c/{i}"), "video/mp4", &clip);
        }
        assert_eq!(m.clips.len(), MEM_CLIPS);
        assert!(m.get("/c/0").is_none());
    }
}
