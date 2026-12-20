//! Capture overlays: one borderless, always-on-top window per monitor, created hidden and reused.
//! Flow: hotkey -> capture every monitor -> each overlay receives its frozen frame -> `overlay_ready` -> show.
//! Frame hand-off: WebView2 shared memory on Windows (webview_win.rs), the `wsnap` protocol elsewhere.
//! Windows: once the area is chosen, the overlay is clipped to the snapshot and its controls and the rest of
//! the screen is live again (`set_region`, src/overlay/live.ts).
//! Overlays left unused for `IDLE_RELEASE_AFTER` are destroyed to free their webviews and rebuilt on the next
//! capture.

use crate::capture::{self, Frame, MonitorInfo};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

#[cfg(all(windows, feature = "bench", not(feature = "telemetry")))]
pub(crate) mod bench;
#[cfg(windows)]
mod early;
#[cfg(windows)]
mod paint;

const READY_TIMEOUT: Duration = Duration::from_millis(2500);
/// A freshly created overlay page needs a moment to load before it can receive a frame.
/// A cold WKWebView can still be starting its WebContent and GPU processes several seconds later.
#[cfg(target_os = "macos")]
const PAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(not(target_os = "macos"))]
const PAGE_LOAD_TIMEOUT: Duration = Duration::from_millis(3000);
/// Hidden overlays keep their webviews alive (about 230-290 MB with one 4K monitor, measured), so after this
/// long without a capture they are destroyed; the next capture creates them again, a cold start.
const IDLE_RELEASE_AFTER: Duration = Duration::from_secs(10 * 60);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// How long the release waits for destroyed windows to disappear before giving the overlays back.
const DESTROY_TIMEOUT: Duration = Duration::from_secs(2);

// Windows starts showing the native selector while WebView2 windows are still being created.
// The selector can already be cancelled. Serialize only background workers, never the UI thread.
#[cfg(windows)]
static WINDOW_SETUP: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
static SCREEN_SETTINGS_OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Default)]
pub struct OverlayState {
    /// Monitors the current overlay windows were built for.
    pub monitors: Vec<MonitorInfo>,
    /// Frame receivers registered by each overlay page.
    loaded: HashMap<String, FrameReceivers>,
    pub capture_id: u64,
    pub frames: HashMap<String, Arc<Frame>>,
    /// True from the hotkey until the overlays are hidden again (also while idle overlays are destroyed).
    pub active: bool,
    pub shown: HashSet<String>,
    pub started: Option<Instant>,
    /// One timing per hotkey. A native selection may take arbitrarily long before the editor appears.
    reported_ready: bool,
    /// Monitor where the user last finished a snapshot; the strip and notices appear there.
    pub last_monitor: Option<MonitorInfo>,
    /// A finish for the current capture is running.
    pub finishing: bool,
    /// The overlay that takes keyboard focus in this capture: the one under the cursor.
    pub focus: Option<String>,
    /// When a capture last started or ended, or the overlays were created.
    pub last_used: Option<Instant>,
    /// Idle overlays are being destroyed; a capture requested meanwhile starts right after.
    pub releasing: bool,
    pub pending_capture: Option<CaptureMode>,
    /// Windows: the overlay whose area is chosen. The other overlays are hidden, and it is clipped to its
    /// snapshot except while the area is moved or resized.
    pub live: Option<String>,
    /// Only while the Win32 area selector owns the mouse and the editor loads behind it.
    #[cfg(windows)]
    early: Option<early::Gate>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum FrameTransport {
    /// Pixels arrive in a `sharedbufferreceived` event (WebView2).
    Shared,
    /// Pixels are fetched from `wsnap://.../frame_path`.
    Protocol,
}

#[derive(Default)]
struct FrameReceivers {
    shared: bool,
    protocol: bool,
}

impl FrameReceivers {
    fn accepts(&self, transport: FrameTransport) -> bool {
        match transport {
            FrameTransport::Shared => self.shared,
            FrameTransport::Protocol => self.protocol,
        }
    }
}

/// What a capture starts with: the user selects an area, or the whole monitor under the pointer is selected
/// already (the full screen hotkey).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Area,
    FullScreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusOnShow {
    Activate,
    Preserve,
    Default,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparePayload {
    pub capture_id: u64,
    pub label: String,
    pub monitor: MonitorInfo,
    pub transport: FrameTransport,
    /// Path for the custom protocol (`wsnap`), see protocol.rs. Also valid as a fallback with Shared.
    pub frame_path: String,
    pub width: u32,
    pub height: u32,
    /// Letter the next snapshot gets if it joins the set; None when there is no set yet.
    pub set_letter: Option<char>,
    pub set_count: usize,
    pub set_full: bool,
    pub capture_ms: f64,
    /// The editor opens with this whole monitor selected (the full screen hotkey, monitor under the pointer).
    pub select_all: bool,
}

/// Part of an overlay window that stays on screen: physical px from its top-left corner, corner radius.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct RegionRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub r: i32,
}

pub fn label_for(m: &MonitorInfo) -> String {
    format!("overlay-{}", m.id)
}

pub fn is_overlay_label(label: &str) -> bool {
    label.starts_with("overlay-")
}

/// Creates or rebuilds overlay windows so there is exactly one per monitor with matching geometry.
pub fn ensure_windows(app: &AppHandle, monitors: &[MonitorInfo]) {
    ensure_windows_first(app, monitors, None);
}

fn ensure_windows_first(app: &AppHandle, monitors: &[MonitorInfo], first: Option<&str>) {
    let state = app.state::<AppState>();
    let unchanged = state.overlay.lock().unwrap().monitors == monitors;
    if unchanged && monitors.iter().all(|m| app.get_webview_window(&label_for(m)).is_some()) {
        return;
    }
    // Recorded first: a window destroyed below reports Destroyed later, and must not look like a live overlay.
    state.overlay.lock().unwrap().monitors = monitors.to_vec();
    for (label, win) in app.webview_windows() {
        if is_overlay_label(&label) && !monitors.iter().any(|m| label_for(m) == label) {
            state.overlay.lock().unwrap().loaded.remove(&label);
            let _ = win.destroy();
        }
    }
    // Keep the stored monitor layout in OS order. Give the pointer's display the first WebView.
    let order = monitors.iter().filter(|m| first == Some(m.id.as_str()))
        .chain(monitors.iter().filter(|m| first != Some(m.id.as_str())));
    for m in order {
        let label = label_for(m);
        let win = match app.get_webview_window(&label) {
            Some(win) => win,
            None => {
                // A new page must report loading again, whatever happened to the previous window.
                {
                    let mut ov = state.overlay.lock().unwrap();
                    ov.loaded.remove(&label);
                    ov.last_used = Some(Instant::now());
                }
                match WebviewWindowBuilder::new(app, &label, WebviewUrl::App("overlay.html".into()))
                    .title("WellSnap")
                    .decorations(false)
                    .resizable(false)
                    .always_on_top(true)
                    .skip_taskbar(true)
                    .shadow(false)
                    .visible(false)
                    .focused(false)
                    .build()
                {
                    Ok(win) => {
                        #[cfg(target_os = "macos")]
                        crate::macos::configure_overlay(&win);
                        win
                    }
                    Err(err) => {
                        log::error!("could not create overlay {label}: {err}");
                        continue;
                    }
                }
            }
        };
        place(&win, m);
    }
}

fn place(win: &tauri::WebviewWindow, m: &MonitorInfo) {
    // macOS: tao divides physical values by the scale of the screen the window is on now, which is wrong for
    // a window moving to a screen with another scale; global points do not depend on it.
    #[cfg(target_os = "macos")]
    {
        let [x, y, width, height] = capture::monitor_points(m);
        let _ = win.set_position(tauri::LogicalPosition::new(x, y));
        let _ = win.set_size(tauri::LogicalSize::new(width, height));
    }
    // Position first: moving onto a monitor with another DPI rescales the window, so size goes second.
    #[cfg(not(target_os = "macos"))]
    {
        let _ = win.set_position(tauri::PhysicalPosition::new(m.x, m.y));
        let _ = win.set_size(tauri::PhysicalSize::new(m.width, m.height));
    }
}

pub fn on_page_loaded(app: &AppHandle, label: &str, shared: bool, protocol: bool) {
    app.state::<AppState>().overlay.lock().unwrap().register_receivers(label, shared, protocol);
}

/// Entry point for the hotkey, tray and "new snapshot" buttons.
pub fn begin_capture(app: &AppHandle) {
    begin(app, CaptureMode::Area);
}

/// The full screen hotkey: the editor opens with the monitor under the pointer selected.
pub fn begin_full_screen(app: &AppHandle) {
    begin(app, CaptureMode::FullScreen);
}

fn begin(app: &AppHandle, mode: CaptureMode) {
    let state = app.state::<AppState>();
    let capture_id = state.overlay.lock().unwrap().request_capture(mode);
    let Some(capture_id) = capture_id else {
        focus_live(app);
        return;
    };
    crate::telemetry::count("captures_started");
    let notice_hidden = crate::notice::hide_for_capture(app);
    let app = app.clone();
    std::thread::spawn(move || run_capture(&app, capture_id, notice_hidden, mode));
}

fn run_capture(app: &AppHandle, capture_id: u64, notice_hidden: bool, mode: CaptureMode) {
    let state = app.state::<AppState>();
    if !capture::has_permission() {
        crate::telemetry::count("capture_permission_denied");
        capture::request_permission();
        {
            let mut ov = state.overlay.lock().unwrap();
            if !ov.is_current_capture(capture_id) {
                return;
            }
            ov.active = false;
        }
        crate::windows_ui::open_onboarding(app);
        return;
    }
    if notice_hidden {
        wait_for_screen_update();
    }
    #[cfg(windows)]
    early::wait_for_previous();
    let monitors = capture::monitors(app);
    crate::telemetry::monitors_seen(&monitors);
    // On Windows a cold WebView2 can take longer to start than GDI needs to freeze the desktop.
    // The editor windows stay hidden until the frames are ready, so those operations can overlap.
    #[cfg(windows)]
    let (results, cursor) = {
        let _setup = WINDOW_SETUP.lock().unwrap_or_else(|e| e.into_inner());
        if !state.overlay.lock().unwrap().is_current_capture(capture_id) {
            return;
        }
        let cursor = cursor_point(app);
        let cold = {
            let ov = state.overlay.lock().unwrap();
            ov.monitors != monitors || monitors.iter().any(|m| !ov.loaded.contains_key(&label_for(m)))
        } || monitors.iter().any(|m| app.get_webview_window(&label_for(m)).is_none());
        let results = std::thread::scope(|scope| {
            if cold {
                scope.spawn(|| {
                    #[cfg(all(feature = "bench", not(feature = "telemetry")))]
                    bench::delay_editor_for_test();
                    if !state.overlay.lock().unwrap().is_current_capture(capture_id) {
                        return;
                    }
                    let first = cursor.and_then(|(x, y)| monitors.iter().find(|m| {
                        let [left, top, w, h] = monitor_rect(m);
                        x >= left && x < left + w && y >= top && y < top + h
                    }));
                    ensure_windows_first(app, &monitors, first.map(|m| m.id.as_str()));
                });
            }
            if cold && mode == CaptureMode::Area {
                early::freeze(app, capture_id, &monitors, cursor)
            } else {
                capture::capture_all(&monitors, capture::capture_for_editor)
            }
        });
        (results, cursor)
    };
    #[cfg(not(windows))]
    let results = capture::capture_all(&monitors, capture::capture_for_editor);
    if !state.overlay.lock().unwrap().is_current_capture(capture_id) {
        return;
    }
    #[cfg(not(windows))]
    let cursor = cursor_point(app);
    #[cfg(not(windows))]
    ensure_windows(app, &monitors);

    let (set_letter, set_count, set_full) = {
        let session = state.session.lock().unwrap();
        match session.as_ref() {
            Some(s) if !s.is_empty() => (s.next_letter(), s.snapshots.len(), s.next_letter().is_none()),
            _ => (None, 0, false),
        }
    };

    let transport = if cfg!(windows) { FrameTransport::Shared } else { FrameTransport::Protocol };
    // macOS preflight can say yes after the grant was revoked; only the capture itself tells.
    let denied = results.iter().any(|r| matches!(r, Err(capture::CaptureError::PermissionDenied)));
    let mut prepared = Vec::new();
    {
        let mut ov = state.overlay.lock().unwrap();
        if !ov.is_current_capture(capture_id) {
            return;
        }
        ov.frames.clear();
        ov.shown.clear();
        ov.finishing = false;
        for (m, result) in monitors.iter().zip(results) {
            match result {
                Ok(frame) => {
                    let label = label_for(m);
                    prepared.push(PreparePayload {
                        capture_id,
                        label: label.clone(),
                        monitor: m.clone(),
                        transport,
                        frame_path: format!("frame/{capture_id}/{label}"),
                        width: frame.width,
                        height: frame.height,
                        set_letter,
                        set_count,
                        set_full,
                        capture_ms: frame.capture_ms,
                        select_all: false,
                    });
                    ov.frames.insert(label, Arc::new(frame));
                }
                Err(err) => log::error!("capture of monitor {} failed: {err}", m.name),
            }
        }
        let candidates: Vec<&MonitorInfo> =
            monitors.iter().filter(|m| prepared.iter().any(|p| p.label == label_for(m))).collect();
        ov.focus = focus_target(&candidates, cursor, monitor_rect);
        #[cfg(windows)]
        prepared.sort_by_key(|p| Some(&p.label) != ov.focus.as_ref());
        if mode == CaptureMode::FullScreen {
            // The overlay that takes the keyboard is the one under the pointer: that monitor is "the screen".
            for p in prepared.iter_mut() {
                p.select_all = ov.focus.as_deref() == Some(p.label.as_str());
            }
        }
    }

    if prepared.is_empty() {
        let ui_app = app.clone();
        let _ = app.run_on_main_thread(move || report_capture_failure(&ui_app, capture_id, denied));
        return;
    }
    #[cfg(all(windows, feature = "bench", not(feature = "telemetry")))]
    bench::frames_ready(prepared.iter().map(|p| p.capture_ms).fold(0.0, f64::max));
    let page_deadline = Instant::now() + PAGE_LOAD_TIMEOUT;
    let Some(delivered) = deliver_to_loaded_pages(app, capture_id, prepared, page_deadline) else { return };
    // Time spent starting a webview is separate from the time allowed to draw a delivered frame.
    if delivered {
        std::thread::sleep(READY_TIMEOUT);
    }

    // Check on the UI thread, where overlay_ready and overlay_cancel are handled.
    let ui_app = app.clone();
    let _ = app.run_on_main_thread(move || cancel_if_no_overlay_ready(&ui_app, capture_id, delivered));
}

fn report_capture_failure(app: &AppHandle, capture_id: u64, denied: bool) {
    let state = app.state::<AppState>();
    if !state.overlay.lock().unwrap().is_current_capture(capture_id) {
        return;
    }
    hide_all(app);
    let lang = state.lang();
    if denied {
        crate::telemetry::count("capture_permission_denied");
        let hint = crate::i18n::tr(lang, "toast.screenPermissionHint");
        crate::notice::toast_error(app, crate::i18n::tr(lang, "toast.screenPermissionOff"), Some(hint));
        // Once per run: repeated hotkey presses must not keep pulling System Settings to the front.
        #[cfg(target_os = "macos")]
        if !SCREEN_SETTINGS_OPENED.swap(true, std::sync::atomic::Ordering::Relaxed)
            && let Err(err) = crate::macos::open_privacy_settings("screen")
        {
            log::error!("could not open the Screen Recording settings: {err}");
        }
    } else {
        crate::telemetry::count("capture_failed");
        crate::notice::toast_error(app, crate::i18n::tr(lang, "toast.captureFailed"), None);
    }
}

/// One full screen save at a time, so a held key does not write a file per auto-repeat.
static SAVING_FULL_SCREEN: AtomicBool = AtomicBool::new(false);

/// The tray item: the menu is still fading out when its event arrives, and it must not end up in the file.
/// The editor needs no wait: the user sees the frozen frame and can redo it.
pub fn save_full_screen_after_menu(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        save_full_screen(&app);
    });
}

/// The full screen save hotkey: the monitor under the pointer goes straight into a PNG file in the save
/// folder, without the editor. Ignored while a capture is open (its overlay would be in the picture).
pub fn save_full_screen(app: &AppHandle) {
    if app.state::<AppState>().overlay.lock().unwrap().active {
        focus_live(app);
        return;
    }
    if SAVING_FULL_SCREEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let notice_hidden = crate::notice::hide_for_capture(app);
    let app = app.clone();
    std::thread::spawn(move || {
        let result = save_full_screen_now(&app, notice_hidden);
        SAVING_FULL_SCREEN.store(false, Ordering::SeqCst);
        let state = app.state::<AppState>();
        let lang = state.lang();
        match result {
            Ok(Some(path)) => {
                log::info!("full screen saved to {}", path.display());
                crate::notice::toast_with_detail(&app, crate::i18n::tr(lang, "toast.saved"), &path.to_string_lossy());
            }
            // Screen permission was requested; onboarding explains it.
            Ok(None) => {}
            Err(FullScreenError::PermissionDenied) => {
                crate::telemetry::count("capture_permission_denied");
                let hint = crate::i18n::tr(lang, "toast.screenPermissionHint");
                crate::notice::toast_error(&app, crate::i18n::tr(lang, "toast.screenPermissionOff"), Some(hint));
            }
            Err(FullScreenError::Capture(err)) => {
                log::error!("full screen capture failed: {err}");
                crate::telemetry::count("capture_failed");
                crate::notice::toast_error(&app, crate::i18n::tr(lang, "toast.captureFailed"), None);
            }
            Err(FullScreenError::Save(err)) => {
                log::error!("full screen save failed: {err}");
                crate::notice::toast_error(&app, crate::i18n::tr(lang, "toast.saveFailed"), Some(&err));
            }
        }
    });
}

enum FullScreenError {
    PermissionDenied,
    Capture(String),
    Save(String),
}

/// The saved file, or None when screen permission had to be requested first.
fn save_full_screen_now(app: &AppHandle, notice_hidden: bool) -> Result<Option<std::path::PathBuf>, FullScreenError> {
    if !capture::has_permission() {
        crate::telemetry::count("capture_permission_denied");
        capture::request_permission();
        crate::windows_ui::open_onboarding(app);
        return Ok(None);
    }
    if notice_hidden {
        wait_for_screen_update();
    }
    #[cfg(windows)]
    early::wait_for_previous();
    let monitor = monitor_under_cursor(app).ok_or_else(|| FullScreenError::Capture("no monitor".into()))?;
    let frame = capture::capture_monitor(&monitor).map_err(|err| match err {
        capture::CaptureError::PermissionDenied => FullScreenError::PermissionDenied,
        err => FullScreenError::Capture(err.to_string()),
    })?;
    // The "Saved" notice appears on the monitor that was saved.
    app.state::<AppState>().overlay.lock().unwrap().last_monitor = Some(monitor);
    let png = encode_png(&frame).map_err(FullScreenError::Save)?;
    let dir = crate::actions::save_dir(app);
    let stem = crate::export::timestamp_stem(chrono::Local::now());
    crate::export::save_unique(&dir, &stem, "png", &png).map(Some).map_err(|e| FullScreenError::Save(e.to_string()))
}

/// Frames are opaque RGBA (capture/mod.rs). PNG whatever the format setting: JPEG is encoded by the editor's
/// webview, which this path does not open.
fn encode_png(frame: &Frame) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&frame.rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// A notice was just hidden: let the compositor present that before the screen is copied, or the toast ends
/// up in the frozen frame. Costs nothing when no notice was visible.
fn wait_for_screen_update() {
    #[cfg(windows)]
    if let Err(err) = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() } {
        log::warn!("DwmFlush: {err}");
    }
    #[cfg(not(windows))]
    std::thread::sleep(Duration::from_millis(16));
}

/// The cursor in the coordinate space of `monitor_rect`.
fn cursor_point(app: &AppHandle) -> Option<(f64, f64)> {
    let p = app.cursor_position().ok()?;
    // macOS: tao returns points times the primary monitor's scale.
    #[cfg(target_os = "macos")]
    {
        let scale = app
            .primary_monitor()
            .ok()
            .flatten()
            .map(|m| m.scale_factor())
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        Some((p.x / scale, p.y / scale))
    }
    #[cfg(not(target_os = "macos"))]
    Some((p.x, p.y))
}

/// The monitor under the cursor, else the first one (pins.rs).
pub fn monitor_under_cursor(app: &AppHandle) -> Option<MonitorInfo> {
    let monitors = capture::monitors(app);
    let cursor = cursor_point(app);
    let under = cursor.and_then(|(cx, cy)| {
        monitors.iter().position(|m| {
            let [x, y, w, h] = monitor_rect(m);
            cx >= x && cx < x + w && cy >= y && cy < y + h
        })
    });
    let index = under.unwrap_or(0);
    monitors.into_iter().nth(index)
}

/// Monitor rect in the space the cursor and window placement use: global points on macOS, where each
/// monitor's physical rect has its own scale, and physical pixels elsewhere.
fn monitor_rect(m: &MonitorInfo) -> [f64; 4] {
    #[cfg(target_os = "macos")]
    return capture::monitor_points(m);
    #[cfg(not(target_os = "macos"))]
    [f64::from(m.x), f64::from(m.y), f64::from(m.width), f64::from(m.height)]
}

/// Exactly one overlay takes focus: the first monitor containing the cursor, else the first monitor (no
/// cursor position, a gap between displays), so keyboard shortcuts always work.
fn focus_target(
    monitors: &[&MonitorInfo],
    cursor: Option<(f64, f64)>,
    rect: impl Fn(&MonitorInfo) -> [f64; 4],
) -> Option<String> {
    let under_cursor = cursor.and_then(|(cx, cy)| {
        monitors.iter().find(|m| {
            let [x, y, w, h] = rect(m);
            cx >= x && cx < x + w && cy >= y && cy < y + h
        })
    });
    under_cursor.or(monitors.first()).map(|m| label_for(m))
}

/// Starts each hand-off as soon as its page has a receiver, without holding up the other monitors.
/// An unregistered page cannot receive prepare, so keep its payload until it loads or the deadline expires.
fn deliver_to_loaded_pages(
    app: &AppHandle,
    capture_id: u64,
    mut pending: Vec<PreparePayload>,
    page_deadline: Instant,
) -> Option<bool> {
    let state = app.state::<AppState>();
    let (shared_pending, shared_done) = mpsc::channel();
    let mut delivered = false;
    loop {
        let ready = state.overlay.lock().unwrap().take_loaded_frames(capture_id, &mut pending)?;
        for payload in ready {
            deliver(app, payload, page_deadline, &shared_pending);
            delivered = true;
        }
        if pending.is_empty() {
            // Each outstanding shared delivery holds a sender until it posts or finishes its fallback.
            drop(shared_pending);
            let _ = shared_done.recv_timeout(page_deadline.saturating_duration_since(Instant::now()));
            return Some(delivered);
        }
        if Instant::now() >= page_deadline {
            let labels: Vec<_> = pending.iter().map(|payload| payload.label.as_str()).collect();
            log::warn!("overlay frame receivers did not register within {PAGE_LOAD_TIMEOUT:?}: {}", labels.join(", "));
            return Some(delivered);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn cancel_if_no_overlay_ready(app: &AppHandle, capture_id: u64, delivered: bool) {
    let state = app.state::<AppState>();
    #[cfg(windows)]
    {
        let missing = state.overlay.lock().unwrap().take_unresponsive(capture_id);
        for label in missing {
            // Only refresh the unresponsive, hidden page. A different monitor may already
            // be accepting input. Its current capture and all of its annotations must survive.
            if let Some(win) = app.get_webview_window(&label) {
                log::warn!("reloading unresponsive {label}");
                if let Err(err) = win.reload() {
                    log::warn!("could not reload {label}: {err}");
                }
            }
        }
    }
    let stuck = state.overlay.lock().unwrap().editor_timed_out(capture_id);
    if stuck {
        if delivered {
            log::error!("no overlay became ready after waiting for page loading and {READY_TIMEOUT:?} for frame readiness, cancelling capture");
        } else {
            log::error!("no overlay page loaded within {PAGE_LOAD_TIMEOUT:?}, cancelling capture");
        }
        fail_editor(app, capture_id);
    }
}

/// Main thread. A broken receiver must not poison future captures. Give this capture up before
/// dropping the editor windows, and only rebuild if no newer hotkey has taken ownership.
fn fail_editor(app: &AppHandle, id: u64) {
    let state = app.state::<AppState>();
    let ov = state.overlay.lock().unwrap();
    if !ov.is_current_capture(id) || ov.finishing {
        return;
    }
    drop(ov);
    crate::telemetry::count("overlay_not_ready");
    hide_all(app);
    crate::notice::toast_error(app, crate::i18n::tr(state.lang(), "toast.captureFailed"), None);
    #[cfg(windows)]
    {
        let handle = app.clone();
        std::thread::spawn(move || release_windows(&handle, Some(id)));
    }
}

fn deliver(app: &AppHandle, payload: PreparePayload, page_deadline: Instant, shared_pending: &mpsc::Sender<()>) {
    let state = app.state::<AppState>();
    {
        let ov = state.overlay.lock().unwrap();
        let receiver = ov.loaded.get(&payload.label);
        if !ov.is_current_capture(payload.capture_id) || !receiver.is_some_and(|r| r.accepts(payload.transport)) {
            return;
        }
    }
    #[cfg(windows)]
    if payload.transport == FrameTransport::Shared {
        let Some(win) = app.get_webview_window(&payload.label) else { return };
        let Some(frame) = frame(app, payload.capture_id, &payload.label) else { return };
        let json = serde_json::to_string(&payload).unwrap_or_default();
        let fallback_app = app.clone();
        let shared_pending = shared_pending.clone();
        let retry_via_protocol = move |err: String| {
            log::warn!("shared buffer hand-off failed ({err}), falling back to the protocol");
            let mut payload = payload;
            payload.transport = FrameTransport::Protocol;
            std::thread::spawn(move || {
                deliver_to_loaded_pages(&fallback_app, payload.capture_id, vec![payload], page_deadline);
                drop(shared_pending);
            });
        };
        if let Err(err) = crate::webview_win::post_frame(&win, frame, json, retry_via_protocol.clone()) {
            retry_via_protocol(err.to_string());
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = (page_deadline, shared_pending);
    if let Err(err) = app.emit_to(payload.label.as_str(), "overlay:prepare", &payload) {
        log::error!("could not notify {}: {err}", payload.label);
    }
}

/// Called by an overlay after its frozen frame is drawn, so the window never appears empty or stale.
pub fn on_ready(app: &AppHandle, label: &str, capture_id: u64) {
    #[cfg(windows)]
    {
        let state = app.state::<AppState>();
        let mut ov = state.overlay.lock().unwrap();
        if ov.is_current_capture(capture_id) && ov.frames.contains_key(label)
            && let Some(gate) = &mut ov.early
        {
            gate.ready.insert(label.to_string());
            #[cfg(feature = "bench")]
            if let Some(t) = ov.started {
                log::info!("[capture] {label} editor ready {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
            }
            return;
        }
    }
    show_editor(app, label, capture_id);
}

/// A native button-down can arrive even while the UI thread is placing or showing an idle editor.
/// Check ownership on both sides of the window calls without holding the state lock across them.
fn show_editor(app: &AppHandle, label: &str, capture_id: u64) {
    let state = app.state::<AppState>();
    let (elapsed, monitor, focus) = {
        let ov = state.overlay.lock().unwrap();
        // A monitor that was slow to get ready stays hidden once the area is chosen on another one.
        if !ov.may_show(label, capture_id) || ov.shown.contains(label) {
            return;
        }
        let monitor = ov.monitors.iter().find(|m| label_for(m) == label).cloned();
        (ov.started.map(|t| t.elapsed()), monitor, ov.focus_on_show(label))
    };
    let Some(win) = app.get_webview_window(label) else { return };
    if let Some(m) = monitor {
        place(&win, &m);
    }
    #[cfg(windows)]
    let show = crate::webview_win::show_overlay(&win, focus == FocusOnShow::Preserve);
    #[cfg(not(windows))]
    let show = win.show();
    if let Err(err) = show {
        log::warn!("could not show overlay {label}: {err}");
        return;
    }
    {
        let mut ov = state.overlay.lock().unwrap();
        if !ov.may_show(label, capture_id) {
            drop(ov);
            let _ = win.hide();
            return;
        }
        ov.shown.insert(label.to_string());
    }
    #[cfg(all(windows, feature = "bench", not(feature = "telemetry")))]
    if focus == FocusOnShow::Activate {
        bench::shown(app, capture_id);
    }
    // On macOS tao's always-on-top is the floating level, below the menu bar and the Dock.
    #[cfg(target_os = "macos")]
    crate::macos::overlay_shown(&win);
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = win.set_always_on_top(true);
    if focus == FocusOnShow::Activate {
        let _ = win.set_focus();
    }
    if let Some(elapsed) = elapsed {
        log::info!("overlay {label} visible {:.0} ms after hotkey", elapsed.as_secs_f64() * 1000.0);
        // Once per capture: the overlay that takes focus is the one under the cursor.
        if focus == FocusOnShow::Activate {
            record_first_ready(app, capture_id, label, elapsed);
            #[cfg(windows)]
            {
                let layout = state.overlay.lock().unwrap().monitors.clone();
                capture::dxgi::prewarm(&layout);
            }
        }
    }
}

fn record_first_ready(app: &AppHandle, id: u64, label: &str, elapsed: Duration) {
    let state = app.state::<AppState>();
    let mut ov = state.overlay.lock().unwrap();
    if ov.is_current_capture(id) && !ov.reported_ready {
        ov.reported_ready = true;
        drop(ov);
        crate::telemetry::metric(label, "hotkeyToVisibleMs", elapsed.as_secs_f64() * 1000.0);
    }
}

pub fn hide_all(app: &AppHandle) {
    let state = app.state::<AppState>();
    let capture_id = state.overlay.lock().unwrap().capture_id;
    for (label, win) in app.webview_windows() {
        if is_overlay_label(&label) {
            // Reset frees the frame. Both calls are queued and the script runs asynchronously, so this order
            // does not guarantee a repaint before the hide; whether a hidden WKWebView flashes the previous
            // screenshot on the next show is still to be checked on a Mac.
            let _ = app.emit_to(label.as_str(), "overlay:reset", capture_id);
            let _ = win.hide();
        }
    }
    #[cfg(windows)]
    crate::webview_win::release_all(app);
    // Give keyboard focus back to the app the user was in (the chat to paste into).
    #[cfg(target_os = "macos")]
    crate::macos::overlays_hidden(app);
    let clipped = {
        let mut ov = state.overlay.lock().unwrap();
        ov.active = false;
        ov.finishing = false;
        #[cfg(windows)]
        { ov.early = None; }
        ov.frames.clear();
        ov.shown.clear();
        ov.last_used = Some(Instant::now());
        ov.live.take()
    };
    // Queued after the hide: the whole frame back on a visible window would flash.
    #[cfg(windows)]
    if let Some(win) = clipped.and_then(|label| app.get_webview_window(&label)) {
        let _ = app.run_on_main_thread(move || apply_region(&win, None));
    }
    #[cfg(not(windows))]
    let _ = clipped;
}

/// Windows: clips the overlay to `rects` once its area is chosen, so the rest of the screen is the live desktop
/// again, and hides the overlays of the other monitors; None gives it the whole frozen frame back while the area
/// is moved or resized. Other systems keep the frozen screen until the capture ends. Main thread only.
pub fn set_region(app: &AppHandle, win: &tauri::WebviewWindow, capture_id: u64, rects: Option<Vec<RegionRect>>) {
    #[cfg(windows)]
    {
        if rects.as_ref().is_some_and(|r| !r.is_empty()) {
            early::reveal_selection(app, win.label(), capture_id);
        }
        let others =
            app.state::<AppState>().overlay.lock().unwrap().region_changed(win.label(), capture_id, rects.is_some());
        let Some(others) = others else { return };
        apply_region(win, rects.as_deref());
        #[cfg(all(feature = "bench", not(feature = "telemetry")))]
        if rects.as_ref().is_some_and(|r| r.len() > 1) {
            bench::toolbar(capture_id);
        }
        for label in others {
            if let Some(other) = app.get_webview_window(&label) {
                let _ = other.hide();
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (app, win, capture_id, rects);
}

/// Sets the window region, or removes it with None. On the main thread: the change reaches the window as messages.
#[cfg(windows)]
fn apply_region(win: &tauri::WebviewWindow, rects: Option<&[RegionRect]>) {
    use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_OR, SetWindowRgn};
    let Ok(hwnd) = win.hwnd() else { return };
    unsafe {
        let region = rects.map(|rects| {
            let region = CreateRectRgn(0, 0, 0, 0);
            for r in rects {
                // CreateRoundRectRgn leaves out the right and bottom edges, a pixel more than CreateRectRgn.
                let part = if r.r > 0 {
                    CreateRoundRectRgn(r.x, r.y, r.x + r.w + 1, r.y + r.h + 1, 2 * r.r, 2 * r.r)
                } else {
                    CreateRectRgn(r.x, r.y, r.x + r.w, r.y + r.h)
                };
                CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
                let _ = DeleteObject(part.into());
            }
            region
        });
        // A region the window accepted belongs to the system.
        if SetWindowRgn(hwnd, region, true) == 0 {
            log::warn!("could not set the region of {}", win.label());
            if let Some(region) = region {
                let _ = DeleteObject(region.into());
            }
        }
    }
}

/// The capture key while a snapshot is open on a live screen: the user may have clicked into another window
/// since, so the snapshot takes the keyboard again.
fn focus_live(app: &AppHandle) {
    let live = app.state::<AppState>().overlay.lock().unwrap().live.clone();
    if let Some(win) = live.and_then(|label| app.get_webview_window(&label)) {
        let _ = win.set_focus();
    }
}

/// Overlay windows are closed by the OS too (Alt+F4 in a comment field, a crashed webview). A close request
/// counts as cancel and keeps the window; a destroyed window must not leave the capture stuck in `active` or
/// its page counted as loaded.
pub fn on_window_event(app: &AppHandle, label: &str, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let state = app.state::<AppState>();
            let cancel = {
                let ov = state.overlay.lock().unwrap();
                ov.active && !ov.finishing
            };
            if cancel {
                hide_all(app);
            }
        }
        tauri::WindowEvent::Destroyed => {
            let state = app.state::<AppState>();
            let in_capture = state.overlay.lock().unwrap().forget_page(label);
            if in_capture {
                log::warn!("overlay {label} was destroyed during a capture");
                hide_all(app);
            }
        }
        _ => {}
    }
}

/// macOS ended the WebContent process of overlay `label`, and its page loads again without the frame: Esc does
/// nothing there, the capture stays active so the hotkey does nothing either, and the window covers the menu bar.
/// A capture it belongs to ends, as when an overlay window is destroyed.
#[cfg(target_os = "macos")]
pub fn page_lost(app: &AppHandle, label: &str) {
    let state = app.state::<AppState>();
    let in_capture = state.overlay.lock().unwrap().forget_page(label);
    if in_capture {
        log::warn!("overlay {label} lost its page during a capture");
        hide_all(app);
        crate::notice::toast_error(app, crate::i18n::tr(state.lang(), "toast.captureFailed"), None);
    }
}

/// Every `IDLE_CHECK_INTERVAL`: destroys overlays unused for `IDLE_RELEASE_AFTER`, and the notice and strip
/// windows if they are hidden. Settings and onboarding are the user's windows and stay.
pub fn start_idle_release(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(IDLE_CHECK_INTERVAL);
            release_if_idle(&app);
        }
    });
}

fn release_if_idle(app: &AppHandle) {
    release_windows(app, None);
}

fn release_windows(app: &AppHandle, failed_capture: Option<u64>) {
    #[cfg(windows)]
    let _setup = WINDOW_SETUP.lock().unwrap_or_else(|e| e.into_inner());
    let state = app.state::<AppState>();
    let has_overlays = app.webview_windows().keys().any(|label| is_overlay_label(label));
    {
        let mut ov = state.overlay.lock().unwrap();
        let release = match failed_capture {
            Some(id) => ov.capture_id == id,
            None => is_idle(ov.last_used, Instant::now()),
        };
        if ov.active || !release {
            return;
        }
        if has_overlays {
            // Claimed like a capture, so none can start while the windows go away.
            ov.active = true;
            ov.releasing = true;
            ov.monitors.clear();
            ov.loaded.clear();
        }
    }
    #[cfg(windows)]
    capture::dxgi::release();
    let overlays = has_overlays;
    let mut pending = None;
    if overlays {
        let windows: Vec<_> = app.webview_windows().into_iter().filter(|(label, _)| is_overlay_label(label)).collect();
        for (label, win) in &windows {
            if let Err(err) = win.destroy() {
                log::warn!("could not destroy {label}: {err}");
            }
        }
        let deadline = Instant::now() + DESTROY_TIMEOUT;
        while windows.iter().any(|(label, _)| app.get_webview_window(label).is_some()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut ov = state.overlay.lock().unwrap();
        ov.loaded.clear();
        ov.active = false;
        ov.releasing = false;
        pending = std::mem::take(&mut ov.pending_capture);
    }
    let notice = crate::notice::release_if_hidden(app);
    let strip = crate::windows_ui::release_strip_if_hidden(app);
    if overlays || notice || strip {
        let reason = if failed_capture.is_some() { "failed" } else { "idle" };
        log::info!("released {reason} overlays (overlays: {overlays}, notice: {notice}, strip: {strip})");
    }
    if let Some(mode) = pending {
        begin(app, mode);
    }
}

fn is_idle(last_used: Option<Instant>, now: Instant) -> bool {
    last_used.is_some_and(|t| now.saturating_duration_since(t) >= IDLE_RELEASE_AFTER)
}

impl OverlayState {
    fn may_show(&self, label: &str, capture_id: u64) -> bool {
        #[cfg(windows)]
        if self.early.as_ref().is_some_and(|gate| gate.owns_gesture) {
            return false;
        }
        self.is_current_capture(capture_id) && self.frames.contains_key(label) && self.live.is_none()
    }

    /// A page can register successfully and then stop answering. Discard its old receiver and
    /// frame so a late reply cannot cover the screen after another monitor has taken over.
    #[cfg(windows)]
    fn take_unresponsive(&mut self, capture_id: u64) -> Vec<String> {
        if !self.is_current_capture(capture_id) || self.live.is_some() || self.finishing {
            return Vec::new();
        }
        let ready = self.early.as_ref().map_or(&self.shown, |g| &g.ready);
        if ready.is_empty() {
            return Vec::new(); // No surviving editor. The watchdog rebuilds every window.
        }
        let missing: Vec<_> = self.frames.keys().filter(|l| !ready.contains(*l)).cloned().collect();
        for label in &missing {
            self.loaded.remove(label);
            self.frames.remove(label);
        }
        missing
    }

    /// Only the page-load and frame-delivery watchdog knows when the editor has had time to load.
    /// A drag that outlasts it can still finish on any monitor whose editor acknowledged its frame.
    fn editor_timed_out(&mut self, capture_id: u64) -> bool {
        if !self.is_current_capture(capture_id) || !self.shown.is_empty() {
            return false;
        }
        #[cfg(windows)]
        if let Some(gate) = &mut self.early {
            gate.delivery_finished = true;
            return gate.ready.is_empty();
        }
        true
    }

    fn is_current_capture(&self, capture_id: u64) -> bool {
        self.active && !self.releasing && self.capture_id == capture_id
    }

    fn register_receivers(&mut self, label: &str, shared: bool, protocol: bool) {
        let receivers = self.loaded.entry(label.to_string()).or_default();
        receivers.shared |= shared;
        receivers.protocol |= protocol;
    }

    fn focus_on_show(&self, label: &str) -> FocusOnShow {
        if self.focus.as_deref() == Some(label) {
            FocusOnShow::Activate
        } else if !self.shown.is_empty() {
            FocusOnShow::Preserve
        } else {
            FocusOnShow::Default
        }
    }

    fn take_loaded_frames(&self, capture_id: u64, pending: &mut Vec<PreparePayload>) -> Option<Vec<PreparePayload>> {
        if !self.is_current_capture(capture_id) {
            return None;
        }
        Some(
            pending
                .extract_if(.., |payload| {
                    let Some(receivers) = self.loaded.get(&payload.label) else { return false };
                    if payload.transport == FrameTransport::Shared && !receivers.shared && receivers.protocol {
                        payload.transport = FrameTransport::Protocol;
                    }
                    receivers.accepts(payload.transport)
                })
                .collect(),
        )
    }

    fn forget_page(&mut self, label: &str) -> bool {
        self.loaded.remove(label);
        self.in_capture(label)
    }

    /// Claim the ID before the worker starts so a cancelled worker cannot publish frames for a later hotkey.
    /// While the idle release or an update holds the overlays, the request waits in `pending_capture`.
    fn request_capture(&mut self, mode: CaptureMode) -> Option<u64> {
        if self.active {
            if self.releasing {
                self.pending_capture = Some(mode);
            }
            return None;
        }
        self.active = true;
        self.capture_id += 1;
        self.reported_ready = false;
        self.started = Some(Instant::now());
        self.last_used = self.started;
        Some(self.capture_id)
    }

    /// Claimed like the idle release: no capture starts, and a hotkey press is kept in `pending_capture`.
    fn claim_for_update(&mut self) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        self.releasing = true;
        true
    }

    /// Returns the capture requested meanwhile, if any.
    fn end_update_claim(&mut self) -> Option<CaptureMode> {
        self.active = false;
        self.releasing = false;
        std::mem::take(&mut self.pending_capture)
    }

    /// Overlay `label` belongs to the running capture, not to the idle release or an update holding the overlays.
    fn in_capture(&self, label: &str) -> bool {
        self.active && !self.releasing && self.monitors.iter().any(|m| label_for(m) == label)
    }

    /// Overlay `label` of capture `capture_id` was clipped to its snapshot, or given its whole frame back.
    /// None: a late message from an ended capture or from a hidden overlay, to ignore. Otherwise the overlays to
    /// hide: the other monitors, the first time the area is chosen.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn region_changed(&mut self, label: &str, capture_id: u64, clipped: bool) -> Option<Vec<String>> {
        if !self.active || self.capture_id != capture_id || !self.shown.contains(label) {
            return None;
        }
        match self.live.as_deref() {
            Some(live) if live != label => None,
            Some(_) => Some(Vec::new()),
            None if !clipped => Some(Vec::new()),
            None => {
                self.live = Some(label.to_string());
                Some(self.shown.iter().filter(|other| other.as_str() != label).cloned().collect())
            }
        }
    }
}

/// The updater is about to replace the app: no capture may start until it exits or the install fails.
pub fn try_claim_for_update(app: &AppHandle) -> bool {
    app.state::<AppState>().overlay.lock().unwrap().claim_for_update()
}

/// The install failed: give the overlays back and run a capture requested meanwhile.
pub fn release_update_claim(app: &AppHandle) {
    let pending = app.state::<AppState>().overlay.lock().unwrap().end_update_claim();
    if let Some(mode) = pending {
        begin(app, mode);
    }
}

pub fn frame(app: &AppHandle, capture_id: u64, label: &str) -> Option<Arc<Frame>> {
    let state = app.state::<AppState>();
    let ov = state.overlay.lock().unwrap();
    ov.is_current_capture(capture_id).then(|| ov.frames.get(label).cloned()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: &str, x: i32, y: i32, width: u32, height: u32, scale: f64) -> MonitorInfo {
        MonitorInfo { id: id.into(), name: id.into(), x, y, width, height, scale }
    }

    fn physical(m: &MonitorInfo) -> [f64; 4] {
        [f64::from(m.x), f64::from(m.y), f64::from(m.width), f64::from(m.height)]
    }

    fn prepare(ov: &mut OverlayState, id: &str) -> PreparePayload {
        let monitor = monitor(id, 0, 0, 1, 1, 1.0);
        let label = label_for(&monitor);
        ov.frames.insert(label.clone(), Arc::new(Frame { width: 1, height: 1, rgba: vec![0; 4], capture_ms: 0.0 }));
        PreparePayload {
            capture_id: ov.capture_id,
            frame_path: format!("frame/{}/{}", ov.capture_id, label),
            label,
            monitor,
            transport: FrameTransport::Protocol,
            width: 1,
            height: 1,
            set_letter: None,
            set_count: 0,
            set_full: false,
            capture_ms: 0.0,
            select_all: false,
        }
    }

    #[test]
    #[cfg(windows)]
    fn a_slow_webview_gets_its_full_budget_and_a_long_gesture_is_not_a_timeout() {
        let mut ov = OverlayState::default();
        let id = ov.request_capture(CaptureMode::Area).unwrap();
        ov.early = Some(early::Gate::default());
        assert!(!ov.editor_timed_out(id - 1));
        assert!(!ov.early.as_ref().unwrap().delivery_finished);
        ov.early.as_mut().unwrap().ready.insert("overlay-1".into());
        assert!(!ov.editor_timed_out(id));
        assert!(ov.early.as_ref().unwrap().delivery_finished);
        ov.early = Some(early::Gate::default());
        assert!(ov.editor_timed_out(id));
    }

    #[test]
    #[cfg(windows)]
    fn a_stalled_display_does_not_invalidate_the_other_editor_or_revive_a_stale_frame() {
        let mut ov = OverlayState::default();
        let id = ov.request_capture(CaptureMode::Area).unwrap();
        for index in ["0", "1"] {
            let p = prepare(&mut ov, index);
            ov.register_receivers(&p.label, true, true);
        }
        ov.shown.insert("overlay-0".into());
        assert!(ov.take_unresponsive(id - 1).is_empty());
        assert_eq!(ov.take_unresponsive(id), ["overlay-1"]);
        assert!(!ov.may_show("overlay-1", id));
        assert!(!ov.loaded.contains_key("overlay-1"));
        assert!(ov.loaded.contains_key("overlay-0"));
        assert!(ov.frames.contains_key("overlay-0"));
        assert!(!ov.editor_timed_out(id));
        ov.live = Some("overlay-0".into());
        let other = prepare(&mut ov, "1");
        ov.register_receivers(&other.label, true, true);
        assert!(ov.take_unresponsive(id).is_empty(), "intentionally hidden after selecting an area");
    }

    #[test]
    fn a_slow_overlay_gets_its_frame_only_after_registering() {
        let mut ov = OverlayState { active: true, capture_id: 7, ..Default::default() };
        let mut pending = vec![prepare(&mut ov, "0"), prepare(&mut ov, "1")];
        ov.register_receivers("overlay-0", false, true);

        let ready = ov.take_loaded_frames(7, &mut pending).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].label, "overlay-0", "an already loaded monitor does not wait");
        assert!(ov.take_loaded_frames(7, &mut pending).unwrap().is_empty());
        assert_eq!(pending.len(), 1, "the slow page keeps its frame while it loads");

        ov.register_receivers("overlay-1", false, true);
        let ready = ov.take_loaded_frames(7, &mut pending).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].frame_path, "frame/7/overlay-1");
        assert!(pending.is_empty(), "one delivery per overlay");
    }

    #[test]
    fn shared_delivery_and_its_fallback_wait_for_their_own_receivers() {
        let mut ov = OverlayState { active: true, capture_id: 7, ..Default::default() };
        let mut payload = prepare(&mut ov, "0");
        payload.transport = FrameTransport::Shared;
        let mut pending = vec![payload];
        ov.register_receivers("overlay-0", true, false);

        let mut ready = ov.take_loaded_frames(7, &mut pending).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].transport, FrameTransport::Shared);
        assert!(pending.is_empty());

        ready[0].transport = FrameTransport::Protocol;
        assert!(ov.take_loaded_frames(7, &mut ready).unwrap().is_empty());
        ov.register_receivers("overlay-0", true, true);
        ov.register_receivers("overlay-0", true, false);
        let fallback = ov.take_loaded_frames(7, &mut ready).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].transport, FrameTransport::Protocol);
        assert!(ready.is_empty());
    }

    #[test]
    fn a_page_without_a_shared_buffer_bridge_receives_the_protocol_frame() {
        let mut ov = OverlayState { active: true, capture_id: 7, ..Default::default() };
        let mut payload = prepare(&mut ov, "0");
        payload.transport = FrameTransport::Shared;
        let mut pending = vec![payload];
        ov.register_receivers("overlay-0", false, true);

        let ready = ov.take_loaded_frames(7, &mut pending).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].transport, FrameTransport::Protocol);
    }

    #[test]
    fn a_reloaded_page_cannot_take_a_cancelled_capture_or_reuse_its_old_registration() {
        let mut ov = OverlayState { active: true, capture_id: 7, ..Default::default() };
        let mut old = vec![prepare(&mut ov, "0")];
        ov.register_receivers("overlay-0", true, true);
        ov.forget_page("overlay-0");
        assert!(ov.take_loaded_frames(7, &mut old).unwrap().is_empty(), "old registration was cleared");

        ov.active = false;
        ov.frames.clear();
        assert_eq!(ov.request_capture(CaptureMode::Area), Some(8));
        assert!(!ov.is_current_capture(7), "the cancelled worker cannot publish frames");
        assert!(ov.take_loaded_frames(7, &mut old).is_none());

        let mut current = vec![prepare(&mut ov, "0")];
        ov.register_receivers("overlay-0", true, true);
        assert!(ov.take_loaded_frames(7, &mut old).is_none());
        let ready = ov.take_loaded_frames(8, &mut current).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].frame_path, "frame/8/overlay-0");
    }

    #[test]
    fn focus_goes_to_exactly_one_overlay_on_mixed_scale_macs() {
        // 2x MacBook primary and a 1x external to its right at 1512 pt; the cursor is in points.
        let primary = monitor("0", 0, 0, 3024, 1964, 2.0);
        let external = monitor("1", 1512, 0, 1920, 1080, 1.0);
        let list = [&primary, &external];
        let target = |x: f64, y: f64| focus_target(&list, Some((x, y)), capture::monitor_points);
        assert_eq!(target(1000.0, 500.0).as_deref(), Some("overlay-0"));
        assert_eq!(target(1600.0, 500.0).as_deref(), Some("overlay-1"));
        assert_eq!(target(1511.9, 981.0).as_deref(), Some("overlay-0"));
        // Below the shorter screen's bottom edge, in no monitor: the first one still takes focus.
        assert_eq!(target(3000.0, 1200.0).as_deref(), Some("overlay-0"));
    }

    #[test]
    fn focus_in_physical_pixels_and_fallbacks() {
        let left = monitor("0", -1920, 0, 1920, 1080, 1.0);
        let main = monitor("1", 0, 0, 3840, 2160, 1.5);
        let list = [&left, &main];
        assert_eq!(focus_target(&list, Some((-10.0, 10.0)), physical).as_deref(), Some("overlay-0"));
        assert_eq!(focus_target(&list, Some((0.0, 0.0)), physical).as_deref(), Some("overlay-1"));
        assert_eq!(focus_target(&list, None, physical).as_deref(), Some("overlay-0"));
        assert_eq!(focus_target(&[], Some((0.0, 0.0)), physical), None);
    }

    #[test]
    fn update_claim_keeps_a_hotkey_press_for_later() {
        let mut ov = OverlayState { active: true, ..Default::default() };
        assert!(!ov.claim_for_update(), "a capture is running");
        ov.active = false;
        assert!(ov.claim_for_update());
        assert!(ov.active && ov.releasing);
        assert!(!ov.claim_for_update());
        assert_eq!(ov.request_capture(CaptureMode::FullScreen), None, "a hotkey press while claimed waits");
        assert_eq!(ov.end_update_claim(), Some(CaptureMode::FullScreen), "and keeps its mode");
        assert!(!ov.active && !ov.releasing && ov.pending_capture.is_none());
        assert!(ov.claim_for_update());
        assert_eq!(ov.end_update_claim(), None);
    }

    #[test]
    fn a_capture_request_starts_one_capture() {
        let mut ov = OverlayState::default();
        assert_eq!(ov.request_capture(CaptureMode::Area), Some(1));
        assert!(ov.active && ov.started.is_some() && ov.last_used == ov.started);
        assert_eq!(ov.request_capture(CaptureMode::Area), None, "one capture at a time");
        assert_eq!(ov.request_capture(CaptureMode::FullScreen), None, "whatever the mode");
        assert!(ov.pending_capture.is_none(), "a second press during a capture is dropped");
    }

    #[test]
    fn a_late_secondary_overlay_preserves_focus() {
        let mut ov = OverlayState { focus: Some("overlay-0".into()), ..Default::default() };
        assert_eq!(ov.focus_on_show("overlay-1"), FocusOnShow::Default, "the first visible overlay is usable");
        ov.shown.insert("overlay-1".into());
        assert_eq!(
            ov.focus_on_show("overlay-0"),
            FocusOnShow::Activate,
            "the monitor under the pointer takes focus even if it loads second"
        );

        ov.shown.insert("overlay-0".into());
        assert_eq!(ov.focus_on_show("overlay-2"), FocusOnShow::Preserve, "a late overlay keeps the current focus");
    }

    #[test]
    fn choosing_the_area_hides_the_other_monitors_once() {
        let mut ov = OverlayState { active: true, capture_id: 7, ..Default::default() };
        ov.shown.extend(["overlay-0".to_string(), "overlay-1".to_string()]);
        assert_eq!(ov.region_changed("overlay-0", 7, false), Some(vec![]), "still choosing: whole frame");
        assert_eq!(ov.live, None);
        assert_eq!(ov.region_changed("overlay-0", 7, true), Some(vec!["overlay-1".to_string()]));
        assert_eq!(ov.live.as_deref(), Some("overlay-0"));
        assert_eq!(ov.region_changed("overlay-0", 7, false), Some(vec![]), "the area is being resized");
        assert_eq!(ov.region_changed("overlay-0", 7, true), Some(vec![]));
        assert_eq!(ov.live.as_deref(), Some("overlay-0"), "kept while the area is resized");
        assert_eq!(ov.region_changed("overlay-1", 7, false), None, "a hidden monitor");
    }

    #[test]
    fn a_region_from_another_capture_is_ignored() {
        let mut ov = OverlayState { active: true, capture_id: 8, ..Default::default() };
        ov.shown.insert("overlay-0".into());
        assert_eq!(ov.region_changed("overlay-0", 7, true), None, "the previous capture");
        assert_eq!(ov.region_changed("overlay-1", 8, true), None, "not shown in this capture");
        ov.active = false;
        assert_eq!(ov.region_changed("overlay-0", 8, true), None, "the capture ended");
        assert_eq!(ov.live, None);
    }

    #[test]
    fn only_a_running_capture_ends_with_a_lost_overlay() {
        let m = monitor("0", 0, 0, 3024, 1964, 2.0);
        let mut ov = OverlayState { monitors: vec![m.clone()], ..Default::default() };
        assert!(!ov.in_capture("overlay-0"), "hidden between captures: reloading the page is enough");
        assert_eq!(ov.request_capture(CaptureMode::Area), Some(1));
        assert!(ov.in_capture("overlay-0"));
        assert!(!ov.in_capture("overlay-1"), "built for a monitor that is gone");
        ov.finishing = true;
        assert!(ov.in_capture("overlay-0"), "a finish that fails would leave the overlay with nothing to show");

        let mut held = OverlayState { monitors: vec![m], ..Default::default() };
        assert!(held.claim_for_update());
        assert!(!held.in_capture("overlay-0"), "the overlays are held by an update or the idle release");
    }

    #[test]
    fn idle_after_ten_minutes_only() {
        let now = Instant::now();
        assert!(!is_idle(None, now), "never used: nothing to release");
        assert!(!is_idle(Some(now), now));
        let earlier = now.checked_sub(IDLE_RELEASE_AFTER).unwrap();
        assert!(is_idle(Some(earlier), now));
        assert!(!is_idle(Some(earlier + Duration::from_secs(1)), now));
    }
}
