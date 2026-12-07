//! Android clipboard backend.
//!
//! Keeps rich flavors (HTML, RTF, RGBA8, MathML) in-process via `MemoryClipboard` while syncing
//! plain text and images with Android's `ClipboardManager` through `<ipc_dir>/clip_in.txt`,
//! `<ipc_dir>/clip_img_in.bin` (read), and `<ipc_dir>/clip_out.txt` (written for `MainActivity`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use craft::platform::clipboard::{BITMAP, ClipboardBackend, ClipboardError, ClipboardImage, Flavor, MemoryClipboard, TEXT};

use crate::android_files::{atomic_write, read_bounded};

/// Maximum clipboard text payload synced with Android's `ClipboardManager` (16 MiB).
const MAX_CLIPBOARD_TEXT_BYTES: u64 = 16 << 20;
/// Maximum external clipboard image payload synced from Android (64 MiB).
const MAX_CLIPBOARD_IMAGE_BYTES: u64 = 64 << 20;
const MAX_IMAGE_SIDE: u32 = 16_000;
const MAX_IMAGE_PIXELS: u64 = 50_000_000;

fn take_staged(path: &Path, limit: u64) -> Option<Vec<u8>> {
    // Kotlin publishes by rename. Claim the payload so subsequent queries can use the
    // in-memory clipboard and cleanup cannot remove a newly published payload.
    let claimed = path.with_extension("reading");
    fs::rename(path, &claimed).ok()?;
    let bytes = read_bounded(&claimed, limit).ok();
    let _ = fs::remove_file(claimed);
    bytes
}

/// Shared handle used by `AndroidShell` to push incoming Android clipboard changes into memory.
#[derive(Clone)]
pub struct ClipboardBridge {
    ipc_dir: PathBuf,
    last_in: Arc<Mutex<Option<String>>>,
    last_img_in: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ClipboardBridge {
    pub fn new(ipc_dir: PathBuf) -> Self {
        Self { ipc_dir, last_in: Arc::new(Mutex::new(None)), last_img_in: Arc::new(Mutex::new(None)) }
    }

    fn clip_in_path(&self) -> PathBuf {
        self.ipc_dir.join("clip_in.txt")
    }

    fn clip_img_in_path(&self) -> PathBuf {
        self.ipc_dir.join("clip_img_in.bin")
    }

    fn clip_out_path(&self) -> PathBuf {
        self.ipc_dir.join("clip_out.txt")
    }

    /// Reads any updated plain text placed by `MainActivity` in `clip_in.txt`.
    fn poll_external_text(&self) -> Option<String> {
        let path = self.clip_in_path();
        let bytes = take_staged(&path, MAX_CLIPBOARD_TEXT_BYTES)?;
        let text = String::from_utf8(bytes).ok()?;
        let mut last = self.last_in.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(text.as_str()) {
            return None;
        }
        *last = Some(text.clone());
        *self.last_img_in.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Some(text)
    }

    /// Reads and decodes any updated image placed by `MainActivity` in `clip_img_in.bin`.
    fn poll_external_image(&self) -> Option<ClipboardImage> {
        if self.clip_in_path().is_file() {
            return None;
        }
        let path = self.clip_img_in_path();
        let bytes = take_staged(&path, MAX_CLIPBOARD_IMAGE_BYTES)?;
        if bytes.is_empty() {
            return None;
        }
        let mut last = self.last_img_in.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(bytes.as_slice()) {
            return None;
        }
        *last = Some(bytes.clone());
        *self.last_in.lock().unwrap_or_else(|e| e.into_inner()) = None;
        decode_clipboard_image(&bytes)
    }

    fn publish_external_text(&self, text: &str) {
        *self.last_in.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_owned());
        *self.last_img_in.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // A local copy supersedes any clipboard data staged before it.
        let _ = fs::remove_file(self.clip_in_path());
        let _ = fs::remove_file(self.clip_img_in_path());
        if let Err(err) = atomic_write(&self.clip_out_path(), text.as_bytes()) {
            log::warn!("android clipboard write failed: {err}");
        }
    }
}

fn decode_clipboard_image(bytes: &[u8]) -> Option<ClipboardImage> {
    let (w, h) = wordcraft_geom::picture::dimensions(bytes)?;
    let pixels = u64::from(w).checked_mul(u64::from(h))?;
    if w == 0 || h == 0 || w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE || pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    let budget = MAX_IMAGE_PIXELS.saturating_mul(8);
    let decoded = wordcraft_geom::picture::decode_for_drawing(bytes, budget, MAX_IMAGE_SIDE).ok()?;
    let img = ClipboardImage { width: w, height: h, rgba: decoded.into_rgba8().into_raw() };
    img.is_whole().then_some(img)
}

pub struct AndroidClipboard {
    memory: MemoryClipboard,
    bridge: ClipboardBridge,
}

impl AndroidClipboard {
    pub fn new(bridge: ClipboardBridge) -> Self {
        Self { memory: MemoryClipboard::default(), bridge }
    }

    fn sync_from_system(&mut self) {
        if let Some(text) = self.bridge.poll_external_text() {
            let _ = self.memory.write(&[Flavor::text(&text)]);
        } else if let Some(img) = self.bridge.poll_external_image() {
            let _ = self.memory.write(&[Flavor::rgba8(&img)]);
        }
    }
}

impl ClipboardBackend for AndroidClipboard {
    fn write(&mut self, flavors: &[Flavor]) -> Result<usize, ClipboardError> {
        let index = self.memory.write(flavors)?;
        if let Some(text_flavor) = flavors.iter().find(|f| f.mime == TEXT) {
            let text = String::from_utf8_lossy(&text_flavor.data);
            self.bridge.publish_external_text(&text);
        }
        Ok(index)
    }

    fn read(&mut self, mimes: &[&str], limit: u64) -> Result<Option<Flavor>, ClipboardError> {
        self.sync_from_system();
        self.memory.read(mimes, limit)
    }

    fn read_image(&mut self, limit: u64) -> Result<Option<ClipboardImage>, ClipboardError> {
        self.sync_from_system();
        self.memory.read_image(limit)
    }

    fn read_files(&mut self, limit: usize) -> Result<Option<Vec<PathBuf>>, ClipboardError> {
        self.memory.read_files(limit)
    }

    fn has(&mut self, mimes: &[&str]) -> bool {
        self.sync_from_system();
        self.memory.has(mimes) || (mimes.contains(&BITMAP) && self.memory.read_image(MAX_CLIPBOARD_IMAGE_BYTES).ok().flatten().is_some())
    }

    fn formats(&mut self) -> Vec<String> {
        self.sync_from_system();
        self.memory.formats()
    }
}

impl Drop for AndroidClipboard {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.bridge.clip_in_path());
        let _ = fs::remove_file(self.bridge.clip_img_in_path());
    }
}

#[cfg(test)]
mod tests {
    use craft::platform::clipboard::HTML;

    use super::*;

    #[test]
    fn writes_plain_text_to_bridge_while_keeping_rich_flavors_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = ClipboardBridge::new(dir.path().to_path_buf());
        let mut clip = AndroidClipboard::new(bridge);

        fs::write(dir.path().join("clip_in.txt"), "Previous clipboard contents").unwrap();
        let html = Flavor::new(HTML, b"<b>Hello</b>".to_vec());
        clip.write(&[Flavor::text("Hello"), html]).unwrap();

        let published = fs::read_to_string(dir.path().join("clip_out.txt")).unwrap();
        assert_eq!(published, "Hello");
        assert_eq!(clip.read(&[TEXT], 1024).unwrap().unwrap().data, b"Hello");
        assert_eq!(clip.read(&[HTML], 1024).unwrap().unwrap().data, b"<b>Hello</b>");
    }

    #[test]
    fn picks_up_external_system_clipboard_text() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = ClipboardBridge::new(dir.path().to_path_buf());
        let mut clip = AndroidClipboard::new(bridge);

        fs::write(dir.path().join("clip_in.txt"), "From another app").unwrap();
        let got = clip.read(&[TEXT], 1024).unwrap().unwrap();
        assert_eq!(String::from_utf8_lossy(&got.data), "From another app");
    }

    #[test]
    fn consumes_large_staged_text_once_and_accepts_the_next_update() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = ClipboardBridge::new(dir.path().to_path_buf());
        let mut clip = AndroidClipboard::new(bridge);
        let path = dir.path().join("clip_in.txt");

        let text = "WordCraft — texto para colar.\n".repeat(8_000);
        fs::write(&path, &text).unwrap();
        assert!(clip.has(&[TEXT]));
        assert!(!path.exists());
        assert_eq!(clip.read(&[TEXT], MAX_CLIPBOARD_TEXT_BYTES).unwrap().unwrap().data, text.as_bytes());

        fs::write(&path, "Next clipboard value").unwrap();
        assert_eq!(clip.read(&[TEXT], MAX_CLIPBOARD_TEXT_BYTES).unwrap().unwrap().data, b"Next clipboard value");
    }

    #[test]
    fn picks_up_external_system_clipboard_image() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = ClipboardBridge::new(dir.path().to_path_buf());
        let mut clip = AndroidClipboard::new(bridge);

        let png = wordcraft_ui_egui::paste_picture::png_from_rgba(2, 2, vec![120; 16]).unwrap();
        fs::write(dir.path().join("clip_img_in.bin"), &png).unwrap();
        assert!(clip.has(&[BITMAP]));
        let img = clip.read_image(1024).unwrap().unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.rgba.len(), 16);
    }
}
