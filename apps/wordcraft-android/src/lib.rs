//! WordCraft Android app shell.
//!
//! Runs the shared [`wordcraft_ui_egui::WordApp`] through `eframe` on Android (`NativeActivity`),
//! using app-private storage for settings, recovery, templates, and fonts, and an IPC directory
//! under internal storage for Android SAF file picking, `ACTION_VIEW` opens, and clipboard sync.

pub mod android_clipboard;
pub mod android_files;
pub mod prefs;

#[cfg(target_os = "android")]
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "android")]
use std::time::{Duration, Instant};

#[cfg(target_os = "android")]
use craft::host::{Files, Host, Wake};
#[cfg(target_os = "android")]
use craft::platform::appearance::SystemReader;
#[cfg(target_os = "android")]
use craft::platform::clipboard::Clipboard;
use craft::platform::open::{DropTarget, DroppedFile, IntakeSender};
#[cfg(target_os = "android")]
use craft::platform::open::FileIntake;
#[cfg(target_os = "android")]
use craft::settings::SharedSettings;
#[cfg(target_os = "android")]
use craft::ui::InstallSpec;
#[cfg(target_os = "android")]
use craft::ui::shell::embed;
#[cfg(target_os = "android")]
use craft::window::system::NoWindows;
#[cfg(target_os = "android")]
use wordcraft_engine::Session;
#[cfg(target_os = "android")]
use wordcraft_ui_egui::canvas::TouchKeyboardRequest;
#[cfg(target_os = "android")]
use wordcraft_ui_egui::prefs::Prefs;
#[cfg(target_os = "android")]
use wordcraft_ui_egui::{Services, WordApp};

#[cfg(target_os = "android")]
use crate::android_clipboard::{AndroidClipboard, ClipboardBridge};
#[cfg(target_os = "android")]
use crate::android_files::AndroidFiles;
use crate::android_files::{MAX_STAGED_BYTES, read_bounded};

/// Polls `<inbox_dir>` for documents handed to `MainActivity` via `Intent.ACTION_VIEW` / `SEND`.
pub fn drain_inbox(inbox_dir: &Path, intake: &IntakeSender) {
    let Ok(entries) = fs::read_dir(inbox_dir) else {
        return;
    };
    let mut ready: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ready"))
        .collect();
    ready.sort();
    for marker in ready {
        let file_path = marker.with_extension("");
        let display_name = fs::read_to_string(&marker)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| file_path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "Document.docx".into());
        match read_bounded(&file_path, MAX_STAGED_BYTES) {
            Ok(bytes) => {
                intake.dropped(vec![DroppedFile { path: None, name: display_name, bytes: Some(Arc::from(bytes)) }], DropTarget::Elsewhere);
            }
            Err(err) => log::warn!("android inbox skipped {}: {err}", file_path.display()),
        }
        let _ = fs::remove_file(&file_path);
        let _ = fs::remove_file(&marker);
    }
}

/// Runtime paths derived from Android's internal and external app directories.
pub struct AppPaths {
    pub settings_dir: Option<PathBuf>,
    pub ipc_dir: PathBuf,
    pub inbox_dir: PathBuf,
    pub docs_dir: PathBuf,
    pub font_store_dir: Option<PathBuf>,
}

impl AppPaths {
    pub fn from_roots(internal: Option<PathBuf>, external: Option<PathBuf>) -> Self {
        let base = internal.clone().or_else(|| external.clone()).unwrap_or_else(std::env::temp_dir);
        let settings_dir = Some(base.join("settings"));
        let ipc_dir = base.join("ipc");
        let inbox_dir = base.join("inbox");
        let docs_dir = external.unwrap_or_else(|| base.clone()).join("Documents");
        let font_store_dir = Some(base.join("FontStore"));
        Self { settings_dir, ipc_dir, inbox_dir, docs_dir, font_store_dir }
    }
}

#[cfg(target_os = "android")]
static WAKE_CTX: OnceLock<egui::Context> = OnceLock::new();
#[cfg(target_os = "android")]
static WAKE_DIRTY: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static IME_EVENTS: Mutex<Vec<ImeIpcEvent>> = Mutex::new(Vec::new());
#[cfg(target_os = "android")]
static EXPORT_IPC_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "C" fn Java_ai_storyteller_wordcraft_MainActivity_nativeWake(_env: *mut std::ffi::c_void, _clazz: *mut std::ffi::c_void) {
    WAKE_DIRTY.store(true, Ordering::Release);
    request_android_repaint();
}

#[cfg(target_os = "android")]
fn request_android_repaint() {
    if let Some(ctx) = WAKE_CTX.get() {
        ctx.request_repaint();
    }
}

#[cfg(target_os = "android")]
fn queue_ime_event(event: ImeIpcEvent) {
    let mut events = IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    let needs_repaint = events.is_empty();
    events.push(event);
    drop(events);
    if needs_repaint {
        request_android_repaint();
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_storyteller_wordcraft_MainActivity_nativeQueueImeText<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    text: jni::objects::JString<'local>,
    del_before: jni::sys::jint,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let text = text.try_to_string(env)?;
        queue_ime_event(ImeIpcEvent { text: Some(text), del_before: del_before.max(0) as usize, ..Default::default() });
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_storyteller_wordcraft_MainActivity_nativeQueueImeEvent<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    payload: jni::objects::JString<'local>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let payload = payload.try_to_string(env)?;
        match serde_json::from_str(&payload) {
            Ok(event) => queue_ime_event(event),
            Err(err) => log::warn!("invalid Android IME event: {err}"),
        }
        Ok(())
    })
    .resolve::<jni::errors::LogErrorAndDefault>();
}

#[cfg(target_os = "android")]
#[derive(Clone, Copy, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SafeInsetsPx {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    #[serde(default)]
    ime_visible: bool,
}

#[cfg(target_os = "android")]
fn read_safe_insets(ipc_dir: &Path) -> SafeInsetsPx {
    let path = ipc_dir.join("insets.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return SafeInsetsPx::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

#[cfg(target_os = "android")]
fn show_with_safe_area(ui: &mut egui::Ui, insets_px: SafeInsetsPx, show: impl FnOnce(&mut egui::Ui)) {
    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let left = (insets_px.left / ppp).max(0.0);
    let top = (insets_px.top / ppp).max(0.0);
    let right = (insets_px.right / ppp).max(0.0);
    let bottom = (insets_px.bottom / ppp).max(0.0);
    let full = ui.max_rect();
    let safe = egui::Rect::from_min_max(egui::pos2(full.min.x + left, full.min.y + top), egui::pos2(full.max.x - right, full.max.y - bottom));
    let safe = if !safe.is_positive() || (left <= 0.5 && top <= 0.5 && right <= 0.5 && bottom <= 0.5) {
        full
    } else {
        ui.painter().rect_filled(full, 0.0, egui::Color32::from_gray(18));
        safe
    };
    // Keep the editor's widget IDs stable as the IME changes the window insets.
    let _ = ui.scope_builder(egui::UiBuilder::new().max_rect(safe), show);
}

#[cfg(target_os = "android")]
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ImeIpcEvent {
    text: Option<String>,
    cmd: Option<String>,
    image_path: Option<String>,
    key: Option<String>,
    key_pressed: Option<bool>,
    #[serde(default)]
    key_repeat: bool,
    #[serde(default)]
    mods: u8,
    #[serde(default)]
    wheel_x: f32,
    #[serde(default)]
    wheel_y: f32,
    hover_x: Option<f32>,
    hover_y: Option<f32>,
    #[serde(default)]
    del_before: usize,
    #[serde(default)]
    del_after: usize,
}

#[cfg(target_os = "android")]
fn decode_modifiers(mods: u8) -> egui::Modifiers {
    egui::Modifiers {
        alt: (mods & 4) != 0,
        ctrl: (mods & 2) != 0,
        shift: (mods & 1) != 0,
        mac_cmd: false,
        command: (mods & 2) != 0,
    }
}

#[cfg(target_os = "android")]
fn parse_ipc_key(name: &str) -> Option<egui::Key> {
    if name.len() == 1 {
        let ch = name.as_bytes()[0];
        if ch.is_ascii_alphabetic() || ch.is_ascii_digit() {
            return egui::Key::from_name(name);
        }
    }
    Some(match name {
        "ArrowLeft" => egui::Key::ArrowLeft,
        "ArrowRight" => egui::Key::ArrowRight,
        "ArrowUp" => egui::Key::ArrowUp,
        "ArrowDown" => egui::Key::ArrowDown,
        "Home" => egui::Key::Home,
        "End" => egui::Key::End,
        "PageUp" => egui::Key::PageUp,
        "PageDown" => egui::Key::PageDown,
        "Insert" => egui::Key::Insert,
        "Escape" => egui::Key::Escape,
        "Backspace" => egui::Key::Backspace,
        "Delete" => egui::Key::Delete,
        "Enter" => egui::Key::Enter,
        "Tab" => egui::Key::Tab,
        "Space" => egui::Key::Space,
        "Plus" => egui::Key::Plus,
        "Minus" => egui::Key::Minus,
        "OpenBracket" => egui::Key::OpenBracket,
        "CloseBracket" => egui::Key::CloseBracket,
        "Comma" => egui::Key::Comma,
        "Period" => egui::Key::Period,
        "Semicolon" => egui::Key::Semicolon,
        "Slash" => egui::Key::Slash,
        "Backslash" => egui::Key::Backslash,
        "Quote" => egui::Key::Quote,
        "Backtick" => egui::Key::Backtick,
        _ if name.starts_with('F') => return egui::Key::from_name(name),
        _ => return None,
    })
}

#[cfg(target_os = "android")]
#[derive(Default)]
enum TouchUiScrollState {
    #[default]
    Idle,
    Pending {
        id: egui::TouchId,
        start: egui::Pos2,
        last: egui::Pos2,
        any_dir: bool,
    },
    Scrolling {
        id: egui::TouchId,
        last: egui::Pos2,
        velocity: egui::Vec2,
        last_time: Instant,
    },
    Inertia {
        pos: egui::Pos2,
        velocity: egui::Vec2,
        last_time: Instant,
    },
}

#[cfg(target_os = "android")]
fn ui_scroll_wheel(pos: egui::Pos2, delta: egui::Vec2, phase: egui::TouchPhase, out: &mut Vec<egui::Event>) {
    out.push(egui::Event::PointerMoved(pos));
    out.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta,
        phase,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: egui::Modifiers::NONE,
    });
}

#[cfg(target_os = "android")]
fn push_key_tap(events: &mut Vec<egui::Event>, key: egui::Key) {
    for pressed in [true, false] {
        events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
    }
}

#[cfg(target_os = "android")]
fn write_kbd_cmd(ipc_dir: &Path, cmd: &str) {
    let payload = format!("{{\"cmd\":\"{cmd}\"}}");
    let _ = crate::android_files::atomic_write(&ipc_dir.join("kbd_cmd.json"), payload.as_bytes());
}

#[cfg(target_os = "android")]
fn cursor_icon_name(icon: egui::CursorIcon) -> &'static str {
    match icon {
        egui::CursorIcon::Text | egui::CursorIcon::VerticalText => "text",
        egui::CursorIcon::PointingHand => "hand",
        egui::CursorIcon::Grab => "grab",
        egui::CursorIcon::Grabbing => "grabbing",
        egui::CursorIcon::Crosshair | egui::CursorIcon::Cell => "crosshair",
        egui::CursorIcon::ResizeHorizontal | egui::CursorIcon::ResizeEast | egui::CursorIcon::ResizeWest | egui::CursorIcon::ResizeColumn => {
            "hResize"
        }
        egui::CursorIcon::ResizeVertical | egui::CursorIcon::ResizeNorth | egui::CursorIcon::ResizeSouth | egui::CursorIcon::ResizeRow => "vResize",
        egui::CursorIcon::ResizeNwSe | egui::CursorIcon::ResizeNorthWest | egui::CursorIcon::ResizeSouthEast => "nwseResize",
        egui::CursorIcon::ResizeNeSw | egui::CursorIcon::ResizeNorthEast | egui::CursorIcon::ResizeSouthWest => "neswResize",
        egui::CursorIcon::AllScroll | egui::CursorIcon::Move => "allScroll",
        egui::CursorIcon::NotAllowed | egui::CursorIcon::NoDrop => "notAllowed",
        egui::CursorIcon::Wait | egui::CursorIcon::Progress => "wait",
        egui::CursorIcon::None => "none",
        _ => "default",
    }
}

#[cfg(target_os = "android")]
fn utf16_offset(text: &str, byte_off: usize) -> usize {
    let clamped = byte_off.min(text.len());
    let mut safe = clamped;
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    text[..safe].encode_utf16().count()
}

#[cfg(target_os = "android")]
fn sanitize_share_name(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    if cleaned.is_empty() { "Document.docx".into() } else { cleaned }
}

#[cfg(target_os = "android")]
struct AndroidImeOutput;

#[cfg(target_os = "android")]
impl egui::plugin::Plugin for AndroidImeOutput {
    fn debug_name(&self) -> &'static str {
        "android-ime-bridge"
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        // The Kotlin input connection owns the IME, including visibility. Do not
        // let winit toggle it when egui publishes a new text input context.
        output.platform_output.ime = None;
    }
}

#[cfg(target_os = "android")]
struct AndroidShell {
    app: WordApp,
    files: Arc<AndroidFiles>,
    settings: SharedSettings<Prefs>,
    ipc_dir: PathBuf,
    inbox_dir: PathBuf,
    intake_sender: IntakeSender,
    last_inbox_poll: Instant,
    last_window_width: f32,
    auto_fit_applied: bool,
    auto_collapsed_ribbon: bool,
    safe_insets: SafeInsetsPx,
    pending_pastes: Vec<String>,
    pending_cmds: Vec<String>,
    pending_images: Vec<PathBuf>,
    touch_ui_scroll: TouchUiScrollState,
    active_fingers: HashMap<u64, egui::Pos2>,
    pinch_prev: Option<(f32, egui::Pos2)>,
    pinching: bool,
    last_any_touch: bool,
    prev_wants_kbd: bool,
    prev_focus_id: Option<egui::Id>,
    soft_kbd_for_canvas: bool,
    last_cursor_icon: &'static str,
    prev_has_back_overlay: Option<bool>,
    last_ime_key: (u64, wordcraft_doc::Pos, wordcraft_doc::Pos),
}

#[cfg(target_os = "android")]
impl AndroidShell {
    fn drain_ime_into_raw(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let queued = {
            let mut events = IME_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *events)
        };
        let ppp = ctx.pixels_per_point().max(1.0);
        for event in queued {
            self.apply_ime_ipc_event(event, ppp, &mut raw.events);
        }
    }

    fn apply_ime_ipc_event(&mut self, ev: ImeIpcEvent, ppp: f32, events: &mut Vec<egui::Event>) {
        for _ in 0..ev.del_before.min(256) {
            push_key_tap(events, egui::Key::Backspace);
        }
        for _ in 0..ev.del_after.min(256) {
            push_key_tap(events, egui::Key::Delete);
        }
        let doc_focused = self.app.has_document() && !self.app.ui.backstage && self.app.dialog_host.is_empty();
        if let Some(image_path) = ev.image_path.filter(|p| !p.is_empty()) {
            self.pending_images.push(PathBuf::from(image_path));
        }
        if let Some(text) = ev.text.filter(|t| !t.is_empty()) {
            if doc_focused && (text.contains('\n') || text.contains('\r') || text.contains('\t')) {
                self.pending_pastes.push(text);
            } else {
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        push_key_tap(events, egui::Key::Enter);
                    }
                    let clean = line.trim_end_matches('\r');
                    if !clean.is_empty() {
                        events.push(egui::Event::Text(clean.to_owned()));
                    }
                }
            }
        }
        if let Some(name) = ev.key.as_deref()
            && let Some(key) = parse_ipc_key(name)
        {
            let modifiers = decode_modifiers(ev.mods);
            let pressed = ev.key_pressed.unwrap_or(true);
            events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: ev.key_repeat, modifiers });
            if ev.key_pressed.is_none() {
                events.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
            }
        }
        if let (Some(hx), Some(hy)) = (ev.hover_x, ev.hover_y) {
            events.push(egui::Event::PointerMoved(egui::pos2(hx / ppp, hy / ppp)));
        }
        if ev.wheel_x != 0.0 || ev.wheel_y != 0.0 {
            events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(ev.wheel_x, ev.wheel_y),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: decode_modifiers(ev.mods),
            });
        }
        match ev.cmd.as_deref() {
            Some("enter") => push_key_tap(events, egui::Key::Enter),
            Some("tab") => push_key_tap(events, egui::Key::Tab),
            Some("escape") => push_key_tap(events, egui::Key::Escape),
            Some(c @ ("paste" | "copy" | "cut" | "selectAll")) if doc_focused => self.pending_cmds.push(c.to_owned()),
            Some("paste") => events.push(egui::Event::Paste(String::new())),
            Some("copy") => events.push(egui::Event::Copy),
            Some("cut") => events.push(egui::Event::Cut),
            _ => {}
        }
    }

    fn ui_scroll_eligible(&self, ctx: &egui::Context, pos: egui::Pos2) -> Option<bool> {
        let in_overlay_or_backstage = self.app.ui.backstage
            || !self.app.dialog_host.is_empty()
            || craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys);
        if in_overlay_or_backstage {
            return Some(true);
        }
        if self.app.canvas.canvas_rect().is_none_or(|r| !r.contains(pos)) {
            return Some(false);
        }
        None
    }

    fn translate_ui_touch_scroll(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let now = Instant::now();
        let events = std::mem::take(&mut raw.events);
        let active_scroll_id = match self.touch_ui_scroll {
            TouchUiScrollState::Scrolling { id, .. } => Some(id),
            _ => None,
        };
        let suppress_release = active_scroll_id.is_some_and(|sid| {
            events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Touch { id, phase: egui::TouchPhase::End | egui::TouchPhase::Cancel, .. } if *id == sid
                )
            })
        });
        let mut out = Vec::with_capacity(events.len() + 4);

        for ev in events {
            match ev {
                egui::Event::Touch { id, phase: egui::TouchPhase::Start, pos, .. } => {
                    if let Some(any_dir) = self.ui_scroll_eligible(ctx, pos) {
                        self.touch_ui_scroll = TouchUiScrollState::Pending { id, start: pos, last: pos, any_dir };
                    } else {
                        self.touch_ui_scroll = TouchUiScrollState::Idle;
                    }
                    out.push(ev);
                }
                egui::Event::Touch { id, phase: egui::TouchPhase::Move, pos, .. } => match &mut self.touch_ui_scroll {
                    TouchUiScrollState::Pending { id: active, start, last, any_dir } if *active == id => {
                        let total = pos - *start;
                        let trigger = if *any_dir {
                            total.length() >= 8.0
                        } else {
                            total.y.abs() >= 8.0 && total.y.abs() >= total.x.abs()
                        };
                        if trigger {
                            out.push(egui::Event::PointerGone);
                            ui_scroll_wheel(pos, pos - *last, egui::TouchPhase::Start, &mut out);
                            self.touch_ui_scroll = TouchUiScrollState::Scrolling {
                                id,
                                last: pos,
                                velocity: egui::Vec2::ZERO,
                                last_time: now,
                            };
                        } else {
                            *last = pos;
                            out.push(ev);
                        }
                    }
                    TouchUiScrollState::Scrolling { id: active, last, velocity, last_time } if *active == id => {
                        let delta = pos - *last;
                        let dt = now.duration_since(*last_time).as_secs_f32().max(0.004);
                        *velocity = *velocity * 0.5 + (delta / dt) * 0.5;
                        *last = pos;
                        *last_time = now;
                        ui_scroll_wheel(pos, delta, egui::TouchPhase::Move, &mut out);
                    }
                    _ => out.push(ev),
                },
                egui::Event::Touch { id, phase: egui::TouchPhase::End | egui::TouchPhase::Cancel, pos, .. } => {
                    match &self.touch_ui_scroll {
                        TouchUiScrollState::Scrolling { id: active, velocity, .. } if *active == id => {
                            ui_scroll_wheel(pos, egui::Vec2::ZERO, egui::TouchPhase::End, &mut out);
                            let v = *velocity;
                            self.touch_ui_scroll = if v.length() > 80.0 {
                                TouchUiScrollState::Inertia { pos, velocity: v, last_time: now }
                            } else {
                                TouchUiScrollState::Idle
                            };
                        }
                        TouchUiScrollState::Pending { id: active, .. } if *active == id => {
                            self.touch_ui_scroll = TouchUiScrollState::Idle;
                            out.push(ev);
                        }
                        _ => out.push(ev),
                    }
                }
                egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, .. } if suppress_release => {}
                egui::Event::PointerButton { pressed: true, .. } | egui::Event::MouseWheel { .. } => {
                    if matches!(self.touch_ui_scroll, TouchUiScrollState::Inertia { .. }) {
                        self.touch_ui_scroll = TouchUiScrollState::Idle;
                    }
                    out.push(ev);
                }
                other => out.push(other),
            }
        }

        if let TouchUiScrollState::Inertia { pos, velocity, last_time } = &mut self.touch_ui_scroll {
            let dt = now.duration_since(*last_time).as_secs_f32().clamp(0.001, 0.05);
            *last_time = now;
            let delta = *velocity * dt;
            *velocity *= (-5.5 * dt).exp();
            if delta.length() < 0.25 || velocity.length() < 25.0 {
                self.touch_ui_scroll = TouchUiScrollState::Idle;
            } else {
                ui_scroll_wheel(*pos, delta, egui::TouchPhase::Move, &mut out);
                ctx.request_repaint();
            }
        }
        raw.events = out;
    }

    fn run_pending_ime_cmds(&mut self) {
        for text in self.pending_pastes.drain(..) {
            let _ = self.app.run("edit.paste", serde_json::json!({ "text": text }));
        }
        for cmd in self.pending_cmds.drain(..) {
            let id = match cmd.as_str() {
                "paste" => "edit.paste",
                "copy" => "edit.copy",
                "cut" => "edit.cut",
                "selectAll" => "select.all",
                _ => continue,
            };
            let _ = self.app.run(id, serde_json::json!({}));
        }
        let doc_focused = self.app.has_document() && !self.app.ui.backstage && self.app.dialog_host.is_empty();
        for path in self.pending_images.drain(..) {
            if doc_focused && let Ok(bytes) = read_bounded(&path, MAX_STAGED_BYTES) {
                let b64 = wordcraft_engine::cmd::insert::base64_encode(&bytes);
                let r = self.app.run("insert.picture", serde_json::json!({ "data": b64 }));
                if let Err(err) = &r {
                    log::warn!("ime image paste failed: {err}");
                }
            }
            let _ = fs::remove_file(&path);
        }
    }

    fn sync_touch_tool_and_pinch(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let tool = winit::platform::android::current_touch_tool();
        self.app.canvas.touch_tool = tool;
        if tool != 0 || winit::platform::android::stylus_recently_active() {
            self.app.canvas.stylus_palm_reject = true;
        }
        if tool != 0 {
            self.active_fingers.clear();
            self.pinch_prev = None;
            self.pinching = false;
            return;
        }
        let mut saw_touch = false;
        let mut saw_mouse = false;
        for ev in &raw.events {
            match ev {
                egui::Event::Touch { id, phase, pos, .. } => {
                    saw_touch = true;
                    match phase {
                        egui::TouchPhase::Start | egui::TouchPhase::Move => {
                            self.active_fingers.insert(id.0, *pos);
                        }
                        egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                            self.active_fingers.remove(&id.0);
                        }
                    }
                }
                egui::Event::PointerButton { pressed: true, .. } => saw_mouse = true,
                _ => {}
            }
        }
        if saw_touch {
            self.last_any_touch = true;
        } else if saw_mouse {
            self.last_any_touch = false;
        }
        if self.active_fingers.len() >= 2 {
            let mut pts = self.active_fingers.values().copied();
            if let (Some(a), Some(b)) = (pts.next(), pts.next()) {
                let dist = (a - b).length();
                let mid = egui::pos2((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
                if self.ui_scroll_eligible(ctx, mid).is_none() || self.pinching {
                    self.app.canvas.cancel_touch_gestures();
                    self.touch_ui_scroll = TouchUiScrollState::Idle;
                    if let Some((prev_dist, _)) = self.pinch_prev
                        && prev_dist > 16.0
                        && dist > 16.0
                    {
                        let factor = (dist / prev_dist).clamp(0.75, 1.35);
                        if (factor - 1.0).abs() > 0.002 {
                            self.app.canvas.touch_pinch_scale = Some((factor, mid));
                            ctx.request_repaint();
                        }
                    }
                    self.pinch_prev = Some((dist, mid));
                    self.pinching = true;
                }
            }
        } else {
            self.pinch_prev = None;
            if self.active_fingers.is_empty() {
                self.pinching = false;
            }
        }
        if self.pinching {
            raw.events.retain(|ev| {
                !matches!(
                    ev,
                    egui::Event::Touch { phase: egui::TouchPhase::Start | egui::TouchPhase::Move, .. }
                        | egui::Event::PointerButton { .. }
                        | egui::Event::PointerMoved(_)
                )
            });
        }
    }

    fn update_responsive_layout(&mut self, ctx: &egui::Context, prev_insets: SafeInsetsPx) {
        let rect = ctx.content_rect();
        let width = rect.width();
        if width > 0.0 && width.is_finite() && (width - self.last_window_width).abs() > 24.0 {
            self.last_window_width = width;
            if width < 700.0 && self.app.session.view.fit.is_empty() {
                self.app.session.view.fit = "pageWidth".into();
                self.auto_fit_applied = true;
            } else if width >= 700.0 && self.auto_fit_applied && self.app.session.view.fit == "pageWidth" {
                self.app.session.view.fit.clear();
                self.auto_fit_applied = false;
            }
        }
        let ppp = ctx.pixels_per_point().max(1.0);
        let safe_height = (rect.height() - (self.safe_insets.top + self.safe_insets.bottom) / ppp).max(0.0);
        if self.safe_insets.ime_visible && !prev_insets.ime_visible {
            self.app.canvas.scroll_to_caret = true;
        }
        let tight_ime = self.safe_insets.ime_visible && !self.app.ui.backstage && safe_height < 540.0;
        if tight_ime && !self.auto_collapsed_ribbon && !self.app.ui.ribbon_collapsed {
            self.auto_collapsed_ribbon = true;
            self.app.canvas.scroll_to_caret = true;
            let _ = self.app.run("ui.collapseRibbon", serde_json::json!({}));
        } else if (!self.safe_insets.ime_visible || safe_height >= 540.0) && self.auto_collapsed_ribbon {
            self.auto_collapsed_ribbon = false;
            if self.app.ui.ribbon_collapsed {
                let _ = self.app.run("ui.collapseRibbon", serde_json::json!({}));
            }
        }
    }

    fn publish_cursor_icon(&mut self, ctx: &egui::Context) {
        let name = cursor_icon_name(ctx.output(|o| o.cursor_icon));
        if name != self.last_cursor_icon {
            self.last_cursor_icon = name;
            let _ = crate::android_files::atomic_write(&self.ipc_dir.join("cursor_icon.txt"), name.as_bytes());
        }
    }

    fn publish_back_overlay_flag(&mut self, ctx: &egui::Context) {
        let has_overlay = self.app.ui.backstage
            || !self.app.dialog_host.is_empty()
            || self.app.canvas.context_menu_open
            || wordcraft_ui_egui::crop::active(&self.app).is_some()
            || !self.app.session.sel.is_collapsed()
            || wordcraft_engine::cmd::objects::selected(&self.app.session).is_some()
            || craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys);
        if self.prev_has_back_overlay != Some(has_overlay) {
            self.prev_has_back_overlay = Some(has_overlay);
            let flag = self.ipc_dir.join("has_back_overlay.flag");
            if has_overlay {
                let _ = crate::android_files::atomic_write(&flag, b"1");
            } else {
                let _ = fs::remove_file(&flag);
            }
        }
    }

    fn publish_ime_surrounding(&mut self) {
        if !self.app.has_document() || self.app.ui.backstage || self.app.session.math.is_some() {
            return;
        }
        let key = (self.app.session.rev(), self.app.session.sel.anchor.clone(), self.app.session.sel.focus.clone());
        if key == self.last_ime_key {
            return;
        }
        self.last_ime_key = key;
        if let Some(w) = self.app.session.doc.ime_surrounding(&self.app.session.sel.focus, &self.app.session.sel.anchor, 512) {
            let payload = serde_json::json!({
                "text": w.text,
                "selStart": utf16_offset(&w.text, w.anchor),
                "selEnd": utf16_offset(&w.text, w.cursor),
            });
            if let Ok(bytes) = serde_json::to_vec(&payload) {
                let _ = crate::android_files::atomic_write(&self.ipc_dir.join("surrounding_state.json"), &bytes);
            }
        }
    }

    fn update_soft_keyboard(&mut self, ctx: &egui::Context) {
        let tap_kbd = self.app.canvas.touch_keyboard_request.take();
        let focused_id = ctx.memory(|m| m.focused());
        let on_canvas = self.app.canvas.canvas_id().is_some_and(|id| focused_id == Some(id));
        let wants_kbd = ctx.output(|output| output.ime.is_some()) && !self.app.ui.backstage;
        let non_canvas_focus_gained = wants_kbd && !on_canvas && self.last_any_touch && focused_id.is_some() && focused_id != self.prev_focus_id;
        let touch_scrolling = self.pinching || self.app.canvas.is_touch_panning() || !matches!(self.touch_ui_scroll, TouchUiScrollState::Idle);
        let canvas_editing = self.app.has_document() && !self.app.ui.backstage && self.app.dialog_host.is_empty();
        if matches!(tap_kbd, Some(TouchKeyboardRequest::Show)) && canvas_editing {
            self.soft_kbd_for_canvas = true;
            write_kbd_cmd(&self.ipc_dir, "show");
        } else if non_canvas_focus_gained {
            self.soft_kbd_for_canvas = false;
            write_kbd_cmd(&self.ipc_dir, "show");
        } else if matches!(tap_kbd, Some(TouchKeyboardRequest::Hide)) {
            self.soft_kbd_for_canvas = false;
            write_kbd_cmd(&self.ipc_dir, "hide");
        } else if self.soft_kbd_for_canvas {
            // Layout and scroll passes can briefly give the canvas no egui keyboard focus.
            if !canvas_editing {
                self.soft_kbd_for_canvas = false;
                write_kbd_cmd(&self.ipc_dir, "hide");
            }
        } else if !wants_kbd && self.prev_wants_kbd && !on_canvas && !touch_scrolling {
            write_kbd_cmd(&self.ipc_dir, "hide");
        }
        self.prev_wants_kbd = wants_kbd;
        self.prev_focus_id = focused_id;
    }
}

#[cfg(target_os = "android")]
impl eframe::App for AndroidShell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.drain_ime_into_raw(ctx, raw);
        self.sync_touch_tool_and_pinch(ctx, raw);
        if !self.pinching {
            // egui-winit synthesizes the button release at the last move position.
            // Android also reports where the finger actually lifted.
            let mut touch_end = None;
            for event in &mut raw.events {
                let previous_end = touch_end.take();
                match event {
                    egui::Event::Touch { phase: egui::TouchPhase::End, pos, .. } => touch_end = Some(*pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                        if let Some(end) = previous_end {
                            *pos = end;
                        }
                    }
                    _ => {}
                }
            }
            self.translate_ui_touch_scroll(ctx, raw);
        }
        let files: Vec<DroppedFile> = raw
            .dropped_files
            .iter()
            .filter_map(|file| {
                let path = Some(file.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty());
                let name = path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Document.docx".into());
                let bytes = if path.is_none() { file.bytes().ok().map(Arc::from) } else { None };
                (path.is_some() || bytes.is_some()).then_some(DroppedFile { path, name, bytes })
            })
            .collect();
        if !files.is_empty() {
            self.intake_sender.dropped(files, DropTarget::Elsewhere);
        }
        embed::before_input(ctx, |out| self.app.frame_input(out));
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let prev_insets = self.safe_insets;
        self.run_pending_ime_cmds();
        let flush_flag = self.ipc_dir.join("flush_recovery.flag");
        if flush_flag.exists() {
            let _ = fs::remove_file(&flush_flag);
            self.app.session.flush_recovery_now();
            let _ = self.settings.lock().flush();
        }
        let woken = WAKE_DIRTY.swap(false, Ordering::AcqRel);
        if woken || self.last_inbox_poll.elapsed() >= Duration::from_millis(250) {
            drain_inbox(&self.inbox_dir, &self.intake_sender);
            self.safe_insets = read_safe_insets(&self.ipc_dir);
            self.last_inbox_poll = Instant::now();
        }
        self.update_responsive_layout(ctx, prev_insets);
        self.app.logic(ctx);
        self.publish_ime_surrounding();
        self.publish_cursor_icon(ctx);
        self.publish_back_overlay_flag(ctx);
        self.settings.lock().tick(Instant::now());
        if self.files.pick_pending() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        show_with_safe_area(ui, self.safe_insets, |ui| self.app.ui(ui));
        self.publish_ime_surrounding();
        // The page tool creates its tap request while drawing the UI.
        self.update_soft_keyboard(ui.ctx());
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.app.session.flush_recovery_now();
        if let Err(err) = self.settings.lock().flush() {
            log::warn!("preferences: {err}");
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.session.flush_recovery_now();
        self.app.session.finish_recovery();
        if let Err(err) = self.settings.lock().flush() {
            log::warn!("preferences: {err}");
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(android_app: winit::platform::android::activity::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info));

    let paths = AppPaths::from_roots(android_app.internal_data_path(), android_app.external_data_path());
    if let Some(dir) = &paths.settings_dir {
        let _ = fs::create_dir_all(dir);
        let _ = wordcraft_control_key::use_settings_dir(dir.clone());
    }
    let _ = fs::create_dir_all(&paths.ipc_dir);
    let _ = fs::create_dir_all(&paths.inbox_dir);
    let _ = fs::create_dir_all(&paths.docs_dir);
    if let Ok(tag) = fs::read_to_string(paths.ipc_dir.join("locale.txt")) {
        wordcraft_ui_egui::i18n::set_system_lang_hint(&tag);
    }
    if let Some(store_dir) = &paths.font_store_dir {
        wordcraft_engine::packs::use_font_store_in(store_dir.clone(), true);
    }

    if let Some(dir) = wordcraft_control_key::settings_dir() {
        let catalog = craft::font_manager::Catalog::global();
        catalog.set_app_dirs(vec![dir.join("fonts")]);
        catalog.scan_in_background();
    }
    prefs::load_user_fonts();
    let (settings, report) = prefs::open(paths.settings_dir.clone());
    if report.has_problems() {
        log::warn!("preferences: {report:?}");
    }

    let repaint: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
    let wake = {
        let repaint = repaint.clone();
        move || {
            if let Some(ctx) = repaint.get() {
                ctx.request_repaint();
            }
        }
    };

    let options = eframe::NativeOptions { android_app: Some(android_app), ..Default::default() };
    let result = eframe::run_native(
        "WordCraft",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let _ = repaint.set(ctx.clone());
            let _ = WAKE_CTX.set(ctx.clone());
            let frame_wake = {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            };

            let files = Arc::new(AndroidFiles::new(paths.ipc_dir.clone(), paths.docs_dir.clone(), Wake::new(frame_wake.clone())));
            let lang = wordcraft_ui_egui::i18n::Lang::from_pref(&settings.lock().get().language);
            let host = Arc::new(
                Host::builder(wordcraft_ui_egui::APP)
                    .i18n(wordcraft_ui_egui::i18n::catalogs())
                    .files(files.clone())
                    .settings(Arc::new(settings.clone()))
                    .lang(lang.craft_lang())
                    .build(),
            );

            let clipboard = Clipboard::new(AndroidClipboard::new(ClipboardBridge::new(paths.ipc_dir.clone())));
            let spec = InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(NoWindows))
                .app_id(wordcraft_ui_egui::os_window::APP_ID)
                .system(SystemReader::start(frame_wake.clone()))
                .clipboard(clipboard);
            if let Err(err) = embed::install(&ctx, spec, &wordcraft_ui_egui::ui_fonts(lang)) {
                log::error!("wordcraft-android: UI runtime did not install: {err:?}");
            }
            ctx.add_plugin(AndroidImeOutput);

            let (intake, intake_sender) = FileIntake::new(Wake::new(wake));
            drain_inbox(&paths.inbox_dir, &intake_sender);

            let region = wordcraft_ui_egui::i18n::system_region();
            let doc = wordcraft_engine::blank_document(&region);
            let mut session = Session::new(doc);
            session.system_region = region;
            prefs::load_user_dictionary(&mut session, &settings);

            let print_ipc = paths.ipc_dir.clone();
            let share_ipc = paths.ipc_dir.clone();
            let share_dir = paths.ipc_dir.parent().unwrap_or(&paths.ipc_dir).join("share");
            let services = Services {
                print: None,
                print_pdf: Some(Box::new(move |title, bytes| {
                    let seq = EXPORT_IPC_SEQ.fetch_add(1, Ordering::Relaxed);
                    let pdf_path = print_ipc.join(format!("print_{seq}.pdf"));
                    crate::android_files::atomic_write(&pdf_path, bytes).map_err(|e| e.to_string())?;
                    let req = serde_json::json!({ "pdfPath": pdf_path, "jobName": title });
                    crate::android_files::atomic_write(&print_ipc.join(format!("req_print_{seq}.json")), req.to_string().as_bytes())
                        .map_err(|e| e.to_string())
                })),
                share_file: Some(Box::new(move |name, mime, bytes| {
                    let seq = EXPORT_IPC_SEQ.fetch_add(1, Ordering::Relaxed);
                    let file_path = share_dir.join(sanitize_share_name(name));
                    crate::android_files::atomic_write(&file_path, bytes).map_err(|e| e.to_string())?;
                    let req = serde_json::json!({ "filePath": file_path, "mimeType": mime, "title": name });
                    crate::android_files::atomic_write(&share_ipc.join(format!("req_share_{seq}.json")), req.to_string().as_bytes())
                        .map_err(|e| e.to_string())
                })),
                templates_dir: paths.settings_dir.as_ref().map(|d| d.join("Templates")),
                intake: Some(intake),
                ..Default::default()
            };

            let mut app = WordApp::new(session, services).with_host(host).with_settings(settings.clone());
            app.ui.show_discord = false;
            if app.session.prefs.region.is_some() {
                let doc = app.session.blank_document();
                app.replace_startup_document(doc);
            }
            app.tell_about_font_downloads();
            if let Some(dir) = wordcraft_control_key::settings_dir() {
                let ctx_for_recovery = ctx.clone();
                if let Err(err) = app.session.enable_recovery(dir.join("recovery"), Arc::new(move || ctx_for_recovery.request_repaint())) {
                    log::warn!("local recovery unavailable: {err}");
                }
            }
            app.start_screen();

            let safe_insets = read_safe_insets(&paths.ipc_dir);
            Ok(Box::new(AndroidShell {
                app,
                files,
                settings,
                ipc_dir: paths.ipc_dir,
                inbox_dir: paths.inbox_dir,
                intake_sender,
                last_inbox_poll: Instant::now(),
                last_window_width: 0.0,
                auto_fit_applied: false,
                auto_collapsed_ribbon: false,
                safe_insets,
                pending_pastes: Vec::new(),
                pending_cmds: Vec::new(),
                pending_images: Vec::new(),
                touch_ui_scroll: TouchUiScrollState::Idle,
                active_fingers: HashMap::new(),
                pinch_prev: None,
                pinching: false,
                last_any_touch: true,
                prev_wants_kbd: false,
                prev_focus_id: None,
                soft_kbd_for_canvas: false,
                last_cursor_icon: "",
                prev_has_back_overlay: None,
                last_ime_key: (u64::MAX, wordcraft_doc::Pos::default(), wordcraft_doc::Pos::default()),
            }))
        }),
    );

    if let Err(err) = result {
        log::error!("wordcraft-android exited with error: {err:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_paths_fall_back_gracefully() {
        let paths = AppPaths::from_roots(Some(PathBuf::from("/data/user/0/app/files")), None);
        assert_eq!(paths.settings_dir.as_deref(), Some(Path::new("/data/user/0/app/files/settings")));
        assert_eq!(paths.docs_dir, Path::new("/data/user/0/app/files/Documents"));
        assert_eq!(paths.ipc_dir, Path::new("/data/user/0/app/files/ipc"));
    }

    #[test]
    fn drain_inbox_reads_ready_files_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path().join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        let payload = inbox.join("001_note");
        let marker = inbox.join("001_note.ready");
        fs::write(&payload, b"Hello Android").unwrap();
        fs::write(&marker, "note.txt").unwrap();

        let (intake, sender) = craft::platform::open::FileIntake::new(craft::host::Wake::none());
        drain_inbox(&inbox, &sender);
        let items = intake.take();
        assert_eq!(items.len(), 1);
        match &items[0] {
            craft::platform::open::Intake::Dropped { files, .. } => {
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].name, "note.txt");
                assert_eq!(files[0].bytes.as_deref(), Some(b"Hello Android".as_slice()));
            }
            other => panic!("unexpected intake item: {other:?}"),
        }
        assert!(!payload.exists());
        assert!(!marker.exists());
    }
}
