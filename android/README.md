# Pluto for Android

An early version. Pages render in Android System WebView (Chromium, updated by the
Play Store). `core/` compiles the same Rust files the other builds use, so
addresses, settings and Magic Guard's decisions match theirs.

## Build

Needs the Android SDK with NDK 27.3.13750724, a JDK from 17 to 21, `cargo-ndk`, and
`rustup target add aarch64-linux-android x86_64-linux-android`.

```bash
./gradlew assembleDebug lintDebug     # app/build/outputs/apk/debug/app-debug.apk
cd core && cargo test                 # the shared code, on this computer
```

Gradle runs cargo itself. Put `sdk.dir` in `local.properties` or set `ANDROID_HOME`.
Android 11 or newer. A debug build is signed with this computer's debug key, so one
built elsewhere will not install over it.

## Using it

- The islands are at the bottom. Scrolling down or swiping them down hides them;
  scrolling up or touching the nub brings them back. "Always show the bar" in the
  menu keeps them, with the page above.
- Hold a link to open it in a new tab. Back closes a tab that a link opened.
- At most six tabs stay loaded; the others load again when opened. Open tabs are
  kept when Android ends Pluto, without their back history.

## Layout

| File | Role |
|---|---|
| `core/src/lib.rs` | settings, recent sites and Magic Guard, on `../src` |
| `core/src/bridge.rs`, `Core.java` | the two halves of the binding |
| `Pages.java` | the WebViews: blocking, phishing, new windows, errors |
| `MainActivity.java` | tabs, menu, downloads, what pages ask for |
| `Bar.java` | the islands and panels |

## Limits of WebView

- Requests come without `Sec-Fetch-Dest`, so Magic Guard goes by `Accept`. For
  scripts, fetches, fonts and media it cannot tell which, and tries the first two.
- WebSocket connections are not reported, so they are not filtered.
- There are no browser extensions.
- Android cannot blur what is behind a view, so the glass is plain tint.

## Not built yet

Saved passwords (the phone's own autofill works), updates, find in page, private
tabs, camera, microphone and location for sites, `blob:` downloads, sites that ask
for a name and password by HTTP, AI agents, and a signed release build.
