//! Platform-independent part of Blink Viewer: cloud client, media cache + loopback
//! server, live relay. The Android app (src-tauri) is a thin layer over this crate.

pub mod api;
pub mod blink;
pub mod live;
pub mod media;
