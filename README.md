# Blink Viewer for Android

A lightweight unofficial Android client for Blink cameras, for phones with Android 8 or later (arm64).

> Not affiliated with or endorsed by Blink or Amazon. It uses an undocumented API that can change at
> any time; endpoints follow the blinkpy project. Use it at your own risk.

## Features

- Sign in with email, password and SMS code, or import a session file. The password is never stored.
- Cameras with preview, new snapshot and live view
- Clips: list, filter by camera, play, download, and delete one or several
- Session export, cache clearing and sign out in the Account tab

## Install

Download the APK from the **Releases** page to the phone and open it (allow "install unknown apps"), or:

```sh
adb install -r BlinkViewer-0.1.1-mobile.apk
```

Saving clips needs Android 11 or later. They go to `Movies/Blink Clips` and show up in the gallery.

To sign in without an SMS code, choose *Import a session file from another device* on the sign-in
screen, pick a `.blinksession` file, and enter its passphrase.


## Cache

Media that never changes is kept on the phone and never downloaded twice:

- `thumbs/` — clip thumbnails **and camera previews** (a new snapshot has a new address), 256 MB
- `clips/` — recorded videos, 1 GB

Both are least-recently-used stores inside the app's cache directory, separate so that watching
clips never evicts thumbnails. In front of them sits a small memory layer (12 MB of thumbnails,
4 clips) so scrolling back does not even read the disk. At most 6 downloads run at once.
The camera and clip lists of the last run are shown immediately at start, then refreshed.
Account → Cache shows the usage and clears everything.

## Build

Needs Rust with the Android targets, Node, JDK 17, and the Android SDK and NDK. Set their paths in `env.sh`.

```sh
rustup target add aarch64-linux-android
./build.sh        # produces BlinkViewer.apk
```

To sign the release, create `src-tauri/gen/android/keystore.properties` (ignored by git):

```properties
storeFile=/absolute/path/to/your.jks
password=...
keyAlias=...
```

An update installs over an existing copy only if it is signed with the same key. The build strips
local paths from the binary and stops if any remain.

## Working on the interface without a phone

    cargo run -p blink-core --example devserver -- /tmp/blink-dev 1420

then open http://127.0.0.1:1420/ in a desktop browser in phone-size view. Real data, real cache;
live view, downloads and deletion are only in the app. The state folder holds a session: delete it
when done.

## Layout

- `core/` — everything that is not Android-specific, testable on the PC (`cargo test -p blink-core`)
  - `blink.rs` – login, token refresh, REST calls, session export / import
  - `api.rs` – Blink's answers reduced to what the interface shows
  - `media.rs` – cache + loopback media server used by the webview (thumbnails, clips, live)
  - `live.rs` – live view relay protocol ("immis", MPEG-TS over TLS)
  - `examples/smoke.rs` – read-only check of a session file against the real service
  - `examples/devserver.rs` – runs `ui/` in a desktop browser, for interface work without a phone
- `src-tauri/` – Tauri commands and the Android project (`gen/android`)
- `ui/` – interface (`vendor/mpegts.js` plays the live stream)
