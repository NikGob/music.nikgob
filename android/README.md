# music.nikgob for Android (Native Rust)

Almost the entire Android app runs in native Rust:

- **UI & animations**: `nikgob-mobile` + `nikgob-md3e` over OpenGL ES 3 (`eframe` / `egui` / `glow`)
- **Audio**: `nikgob-audio` + `nikgob-playback` over native Android **AAudio** (`cpal` NDK backend, real-time priority, gapless, crossfade, ReplayGain, EQ, visualizer)
- **Brain & storage**: `nikgob-library` (SQLite), `nikgob-recs` (My Wave & Daily Mixes), `nikgob-youtube`, `nikgob-deezer`, `nikgob-mesh` (iroh QUIC + mDNS)
- **Android shell (`android/`)**: ~300 lines of Kotlin solely for OS components Android requires in the manifest (`GameActivity`, `MediaPlaybackService`, `MediaSessionCompat`, `AudioFocus`, headphone unplug, Wi-Fi `MulticastLock`, edge-to-edge insets, IME).

## One-time setup

1. Install **JDK 17** and the **Android SDK** (API 35) + **Android NDK** (r27+):
   - Set `ANDROID_HOME` and `ANDROID_NDK_HOME`.
2. Add the ARM64 Android Rust target and `cargo-ndk`:
   ```sh
   rustup target add aarch64-linux-android
   cargo install cargo-ndk
   ```

## Build & install

```sh
cd android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

For an optimized, stripped, compact APK ready to sideload directly onto a phone:

```sh
cd android
./gradlew assembleDebug -PrustRelease
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Gradle automatically runs `cargo ndk -t arm64-v8a` for `nikgob-android`, packs `libnikgob_android.so` into the APK, and matches the `rustls-platform-verifier` Android bridge version directly against the workspace `Cargo.lock`.

For a signed Play/production release build:

```sh
cd android
./gradlew assembleRelease
```
