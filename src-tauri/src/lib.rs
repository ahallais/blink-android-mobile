//! Tauri commands of the Android app. Everything that talks to Blink lives in `blink-core`.

use blink_core::{
    api,
    blink::{Blink, LoginOutcome},
    live,
    media::{self, Keep, Media},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Emitter, Manager, State};

struct App {
    blink: Arc<Blink>,
    media: Arc<Media>,
    port: u16,
    live: Mutex<Option<live::LiveSession>>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    e.to_string()
}

#[tauri::command]
async fn session_status(app: State<'_, App>) -> CmdResult<Value> {
    let email = app.blink.status().await;
    Ok(json!({
        "logged_in": email.is_some(),
        "email": email,
        "media_base": format!("http://127.0.0.1:{}/{}", app.port, app.media.token),
    }))
}

#[tauri::command]
async fn login(app: State<'_, App>, email: String, password: String) -> CmdResult<Value> {
    match app.blink.login(email.trim(), &password).await.map_err(err)? {
        LoginOutcome::LoggedIn => Ok(json!({ "otp": false })),
        LoginOutcome::OtpRequired { phone, method } => {
            Ok(json!({ "otp": true, "phone": phone, "method": method }))
        }
    }
}

#[tauri::command]
async fn verify_otp(app: State<'_, App>, code: String) -> CmdResult<()> {
    app.blink.verify_otp(code.trim()).await.map_err(err)
}

#[tauri::command]
async fn logout(app: State<'_, App>) -> CmdResult<()> {
    stop_live_inner(&app);
    app.blink.logout().await;
    app.media.clear();
    Ok(())
}

/// Delete every cached clip and thumbnail. Returns the number of bytes freed.
#[tauri::command]
fn clear_cache(app: State<'_, App>) -> u64 {
    app.media.clear()
}

/// Disk space used by the caches, in bytes.
#[tauri::command]
fn cache_usage(app: State<'_, App>) -> Value {
    let (thumbs, clips) = app.media.usage();
    json!({ "thumbs": thumbs, "clips": clips })
}

// ------------------------------------------------------------ shared storage

/// Where files meant for the user go: first choice a public folder of the phone
/// ("Movies", "Download"), where the gallery and the file manager show them. Since
/// Android 11 an app may create its own files there without any permission, as long as
/// the file type fits the folder (videos in Movies, anything in Download). Second
/// choice, should the phone refuse: the app's own folder on shared storage.
fn save_dirs(handle: &AppHandle, name: &str) -> Vec<PathBuf> {
    // Tauri only knows the app's own folder (<storage>/Android/data/<app>/files/<name>);
    // the public one has the same name at the root of that storage.
    let own = match name {
        "Movies" => handle.path().video_dir(),
        _ => handle.path().download_dir(),
    }
    .ok();
    let root = own
        .as_ref()
        .and_then(|p| p.to_str())
        .and_then(|p| p.split_once("/Android/data/"))
        .map(|(root, _)| PathBuf::from(root))
        .unwrap_or_else(|| PathBuf::from("/storage/emulated/0"));
    let mut dirs = vec![root.join(name)];
    dirs.extend(own);
    dirs
}

/// Write a new file into the first of `dirs` (+ `sub`) that accepts it. Returns the folder.
fn save(dirs: &[PathBuf], sub: &str, stem: &str, ext: &str, data: &[u8]) -> std::io::Result<(PathBuf, PathBuf)> {
    let mut last = std::io::Error::other("no folder to save to");
    for d in dirs {
        let dir = if sub.is_empty() { d.clone() } else { d.join(sub) };
        match write_new(&dir, stem, ext, data) {
            Ok(file) => return Ok((dir, file)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        "clip".into()
    } else {
        cleaned
    }
}

/// Write `data` as a new file "<stem>.<ext>" in `dir`, numbering it when the name is
/// taken. The name can be taken by a file this app cannot even see (left by an earlier
/// installation), hence create-new instead of checking for existence first.
fn write_new(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut last = None;
    for n in 1..200 {
        let path = if n == 1 {
            dir.join(format!("{stem}.{ext}"))
        } else {
            dir.join(format!("{stem} ({n}).{ext}"))
        };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                return match f.write_all(data).and_then(|()| f.sync_all()) {
                    Ok(()) => Ok(path),
                    Err(e) => {
                        drop(f);
                        let _ = std::fs::remove_file(&path);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || path.exists() => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free file name")))
}

/// How a folder is shown to the user: "Movies/Blink Clips" rather than the raw path.
fn display_dir(dir: &Path) -> String {
    let s = dir.to_string_lossy();
    match s.strip_prefix("/storage/emulated/") {
        Some(rest) => rest.split_once('/').map(|(_, p)| p.to_string()).unwrap_or(s.to_string()),
        None => s.to_string(),
    }
}

const SESSION_EXT: &str = "blinksession";

#[tauri::command]
async fn export_session(handle: AppHandle, app: State<'_, App>, passphrase: String) -> CmdResult<Value> {
    if passphrase.chars().count() < 8 {
        return Err("Use a passphrase of at least 8 characters".into());
    }
    let blob = app.blink.export_session(&passphrase).await.map_err(err)?;
    let (dir, file) = save(&save_dirs(&handle, "Download"), "", "blink-session", SESSION_EXT, &blob)
        .map_err(|e| format!("Cannot write the session file: {e}"))?;
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
    Ok(json!({ "path": format!("{}/{name}", display_dir(&dir)) }))
}

/// `content` is the text of a .blinksession file, read by the UI from the file picker.
#[tauri::command]
async fn import_session(app: State<'_, App>, content: String, passphrase: String) -> CmdResult<()> {
    if content.len() > 1024 * 1024 {
        return Err("This is not a Blink Viewer session file".into());
    }
    stop_live_inner(&app);
    app.blink
        .import_session(content.as_bytes(), &passphrase)
        .await
        .map_err(err)?;
    app.media.clear();
    Ok(())
}

// ------------------------------------------------------------------ cameras

#[tauri::command]
async fn get_home(app: State<'_, App>) -> CmdResult<Value> {
    api::home(&app.blink).await.map_err(err)
}

#[tauri::command]
async fn refresh_snapshot(app: State<'_, App>, kind: String, network: u64, id: u64) -> CmdResult<()> {
    app.blink.snapshot(&kind, network, id).await.map_err(err)
}

// -------------------------------------------------------------------- clips

#[tauri::command]
async fn list_clips(app: State<'_, App>, pagination_key: Option<String>) -> CmdResult<Value> {
    api::clips(&app.blink, pagination_key.as_deref()).await.map_err(err)
}

#[derive(Deserialize)]
struct DownloadItem {
    media: String,
    name: String,
}

/// Save clips to "Movies/Blink Clips", where the phone's gallery and file apps find them.
#[tauri::command]
async fn download_clips(handle: AppHandle, app: State<'_, App>, items: Vec<DownloadItem>) -> CmdResult<Value> {
    let dirs = save_dirs(&handle, "Movies");
    let mut dir = dirs[0].join("Blink Clips");
    let total = items.len();
    let mut saved = 0usize;
    let mut failed: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match app.media.fetch(&item.media, Keep::Clip).await {
            Ok((_, data)) => {
                let (dirs, stem) = (dirs.clone(), safe_file_name(&item.name));
                let written =
                    tauri::async_runtime::spawn_blocking(move || save(&dirs, "Blink Clips", &stem, "mp4", &data)).await;
                match written {
                    Ok(Ok((d, _))) => {
                        saved += 1;
                        dir = d;
                    }
                    Ok(Err(e)) => failed.push(format!("{}: {e}", item.name)),
                    Err(e) => failed.push(format!("{}: {e}", item.name)),
                }
            }
            Err(e) => failed.push(format!("{}: {e}", item.name)),
        }
        let _ = handle.emit("download-progress", json!({ "done": i + 1, "total": total }));
    }
    Ok(json!({
        "dir": display_dir(&dir),
        "saved": saved,
        "failed": failed,
    }))
}

#[derive(Deserialize)]
struct DeleteItem {
    id: String,
    media: String,
    thumbnail: Option<String>,
}

#[tauri::command]
async fn delete_clips(app: State<'_, App>, items: Vec<DeleteItem>) -> CmdResult<()> {
    let ids: Vec<u64> = items
        .iter()
        .map(|i| i.id.parse::<u64>().map_err(|_| format!("Bad clip id {}", i.id)))
        .collect::<Result<_, _>>()?;
    for chunk in ids.chunks(100) {
        app.blink.delete_media(chunk).await.map_err(err)?;
    }
    for i in &items {
        app.media.forget(&i.media).await;
        if let Some(t) = &i.thumbnail {
            app.media.forget(t).await;
        }
    }
    Ok(())
}

// --------------------------------------------------------------------- live

fn stop_live_inner(app: &App) {
    if let Some(s) = app.live.lock().unwrap().take() {
        s.task.abort();
        app.media.lives.lock().unwrap().remove(&s.sid);
        if let Some(command) = s.command {
            let blink = app.blink.clone();
            tauri::async_runtime::spawn(async move {
                live::command_done(&blink, s.network, command).await;
            });
        }
    }
}

#[tauri::command]
async fn start_live(
    handle: AppHandle,
    app: State<'_, App>,
    kind: String,
    network: u64,
    id: u64,
    serial: String,
) -> CmdResult<String> {
    stop_live_inner(&app);
    let on_end = move |sid: &str, reason: &str| {
        let _ = handle.emit("live-ended", json!({ "sid": sid, "reason": reason }));
    };
    let session = live::start(on_end, app.blink.clone(), app.media.clone(), kind, network, id, serial)
        .await
        .map_err(err)?;
    let sid = session.sid.clone();
    *app.live.lock().unwrap() = Some(session);
    Ok(sid)
}

#[tauri::command]
fn stop_live(app: State<'_, App>) {
    stop_live_inner(&app);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let blink = Blink::new(app.path().app_data_dir()?)?;
            let media = Media::new(blink.clone(), app.path().app_cache_dir()?.join("media"));
            let (port, listener) = media::bind()?;
            tauri::async_runtime::spawn(media::serve(listener, media.clone()));
            app.manage(App {
                blink,
                media,
                port,
                live: Mutex::new(None),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            session_status,
            login,
            verify_otp,
            logout,
            clear_cache,
            cache_usage,
            export_session,
            import_session,
            get_home,
            refresh_snapshot,
            list_clips,
            download_clips,
            delete_clips,
            start_live,
            stop_live,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_files_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("blink-viewer-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = write_new(&dir, "Door 2026-12-16 10.00.00", "mp4", b"one").unwrap();
        let b = write_new(&dir, "Door 2026-12-16 10.00.00", "mp4", b"two").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert!(b.to_string_lossy().ends_with(" (2).mp4"));

        // A folder that refuses the file is skipped for the next one.
        let blocked = dir.join("Door 2026-12-16 10.00.00.mp4"); // a file, not a folder
        let (used, file) = save(&[blocked, dir.clone()], "Blink Clips", "x", "mp4", b"3").unwrap();
        assert_eq!(used, dir.join("Blink Clips"));
        assert_eq!(std::fs::read(file).unwrap(), b"3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_are_shown_without_the_storage_prefix() {
        assert_eq!(display_dir(Path::new("/storage/emulated/0/Movies/Blink Clips")), "Movies/Blink Clips");
        assert_eq!(display_dir(Path::new("/data/x")), "/data/x");
        assert_eq!(safe_file_name("a/b:c?"), "a-b-c-");
    }
}
