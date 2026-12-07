# WordCraft for Android

WordCraft runs on Android through [`apps/wordcraft-android`](../apps/wordcraft-android), wrapping the shared [`wordcraft-ui-egui`](../crates/ui-egui) front end in `eframe` (`android-native-activity` + `glow`) and a Kotlin `NativeActivity` shell (`MainActivity.kt`).

## Architecture

- **Rust entry point** (`apps/wordcraft-android/src/lib.rs`): exports `android_main`, configures `wordcraft_control_key` and `craft-font-store` inside `AndroidApp::internal_data_path()`, installs `SystemReader`, `AndroidClipboard`, and `AndroidFiles`, and runs `WordApp` inside `AndroidShell`.
- **Storage & SAF** (`apps/wordcraft-android/src/android_files.rs` + `MainActivity.kt`): implements `craft::host::Files` with `browser_saves() == true` and bridges `ACTION_OPEN_DOCUMENT` / `ACTION_CREATE_DOCUMENT` and `ACTION_VIEW` intents through `<filesDir>/ipc` and `<filesDir>/inbox`.
- **Clipboard** (`apps/wordcraft-android/src/android_clipboard.rs`): preserves rich WordCraft clipboard flavors (HTML, RTF, images, MathML) in memory while syncing plain text with Android's `ClipboardManager`.
- **System fonts** (`crates/fonts/src/fontdb/names.rs`): scans `/system/fonts`, `/system_ext/fonts`, `/product/fonts`, and `/vendor/fonts` on Android.
- **Desktop-only exclusions** (`crates/ui-egui`): gates `craft-dialogs` (`rfd`), `craft-update`, Linux display-server options, and touchpad scroll settings out of `target_os = "android"` builds.

## Building locally

Prerequisites:

1. Rust (`>= 1.95`, matching root `Cargo.toml`) with the Android target:
   ```sh
   rustup target add aarch64-linux-android
   cargo install cargo-ndk
   ```
2. Android SDK (API 35, Build Tools 35.0.0) and Android NDK (e.g. 27.x), with `ANDROID_HOME` and `ANDROID_NDK_HOME` set.
3. JDK 17 and Gradle 8.10.2 (or generate a wrapper inside `apps/wordcraft-android/android` with `gradle wrapper`).

Build the native library and APK:

```sh
cargo ndk -t arm64-v8a -P 26 -o apps/wordcraft-android/android/app/src/main/jniLibs build --release -p wordcraft-android
gradle -p apps/wordcraft-android/android assembleDebug -PwordcraftAbis=arm64-v8a
```

The output APK is written to `apps/wordcraft-android/android/app/build/outputs/apk/debug/app-debug.apk`.
