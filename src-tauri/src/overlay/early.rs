//! A short-lived native selector for a cold Windows area capture. The window thread owns
//! the mouse until the button comes up. The editor and the selector use the same frozen pixels.
use super::{AppState, Frame, MonitorInfo, focus_target, label_for, monitor_rect, on_ready, paint::Surface};
use crate::capture::{self, Bitmap, CaptureError};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GdiFlush, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[derive(Default)]
pub(super) struct Gate {
    pub ready: HashSet<String>,
    pub delivery_finished: bool,
    /// The editor is drawing the selected crop. Its first live region acknowledges the hand-off.
    adopting: Option<String>,
    pub(super) owns_gesture: bool,
    idle_presented: bool,
}

// A cancelled preview can outlive its capture by one GUI tick. Never let GDI freeze those old windows.
static VISIBLE: Mutex<()> = Mutex::new(());

pub(super) fn wait_for_previous() {
    if VISIBLE.try_lock().is_err() {
        drop(VISIBLE.lock().unwrap_or_else(|e| e.into_inner()));
        super::wait_for_screen_update();
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    capture_id: u64,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    end_x: i32,
    end_y: i32,
}

impl Selection {
    fn new(id: u64, r: RECT, end: POINT) -> Option<Self> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        (w >= 5 && h >= 5).then_some(Self { capture_id: id, x: r.left, y: r.top, w, h, end_x: end.x, end_y: end.y })
    }

    fn rect(&self) -> RECT {
        RECT { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }

    fn crop(&self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }
}

pub(super) fn freeze(
    app: &AppHandle,
    id: u64,
    monitors: &[MonitorInfo],
    cursor: Option<(f64, f64)>,
) -> Vec<Result<Frame, CaptureError>> {
    let mut displays = Vec::new();
    let mut complete = true;
    let frames = capture::capture_all(monitors, capture::capture_for_selector)
        .into_iter()
        .zip(monitors)
        .map(|(result, monitor)| {
            result.map(|(frame, bitmap)| {
                if let Some(bitmap) = bitmap {
                    displays.push((monitor.clone(), bitmap));
                } else {
                    complete = false;
                }
                frame
            })
        })
        .collect();
    if complete && !displays.is_empty() {
        start(app, id, displays, cursor);
    }
    frames
}

fn start(app: &AppHandle, id: u64, displays: Vec<(MonitorInfo, Bitmap)>, cursor: Option<(f64, f64)>) {
    let candidates: Vec<_> = displays.iter().map(|(m, _)| m).collect();
    let Some(focus) = focus_target(&candidates, cursor, monitor_rect) else { return };
    let state = app.state::<AppState>();
    {
        let mut ov = state.overlay.lock().unwrap();
        if !ov.is_current_capture(id) {
            return;
        }
        ov.early = Some(Gate::default());
    }
    let handle = app.clone();
    if let Err(err) = std::thread::Builder::new().name("area-selector".into()).spawn(move || {
        match run(&handle, id, displays, &focus) {
            Ok(()) => {}
            Err(err) => {
                log::warn!("native selector unavailable: {err}");
                show_editors(&handle, id, None);
            }
        }
    }) {
        log::warn!("could not start selector: {err}");
        show_editors(app, id, None);
    }
}

/// No gesture in progress. Resume ordinary WebView input, including slower monitors as they become ready.
fn show_editors(app: &AppHandle, id: u64, current: Option<String>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = handle.state::<AppState>();
        let (ready, focus) = {
            let mut ov = state.overlay.lock().unwrap();
            if !ov.is_current_capture(id) {
                return;
            }
            if ov.early.as_ref().is_some_and(|gate| gate.owns_gesture) {
                return;
            }
            // The native window is still visible until show_editor returns. Keep its ownership
            // record available for a click that wins the race against the actual presentation.
            let Some(gate) = ov.early.as_ref() else { return };
            let ready = gate.ready.clone();
            if current.is_some() {
                ov.focus = current.filter(|label| ready.contains(label)).or_else(|| ready.iter().next().cloned());
            } else {
                ov.early = None; // Native window creation failed, so no click can arrive.
            }
            (ready, ov.focus.clone())
        };
        #[cfg(all(feature = "bench", not(feature = "telemetry")))]
        if super::bench::drag_during_switch() {
            std::thread::sleep(Duration::from_millis(80));
        }
        if let Some(label) = focus.as_ref().filter(|label| ready.contains(*label)) {
            super::show_editor(&handle, label, id);
        }
        for label in ready {
            if Some(&label) != focus.as_ref() {
                super::show_editor(&handle, &label, id);
            }
        }
        let mut ov = state.overlay.lock().unwrap();
        if ov.is_current_capture(id)
            && let Some(gate) = &mut ov.early
        {
            gate.idle_presented = !gate.owns_gesture;
        }
    });
}

/// Called on the main thread. The region belongs to the new selection and can be applied immediately
/// after show. Dropping the other frames also rejects late ready messages on those monitors.
pub(super) fn reveal_selection(app: &AppHandle, label: &str, id: u64) {
    let state = app.state::<AppState>();
    let mut ov = state.overlay.lock().unwrap();
    if !ov.is_current_capture(id) || ov.early.as_ref().and_then(|g| g.adopting.as_deref()) != Some(label) {
        return;
    }
    ov.early = None;
    ov.focus = Some(label.to_owned());
    ov.frames.retain(|name, _| name == label);
    drop(ov);
    on_ready(app, label, id);
}

fn cancel(app: &AppHandle, id: u64) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = handle.state::<AppState>();
        let ov = state.overlay.lock().unwrap();
        if ov.is_current_capture(id) && !ov.finishing {
            drop(ov);
            crate::telemetry::count("captures_cancelled");
            super::hide_all(&handle);
        }
    });
}

fn failed(app: &AppHandle, id: u64, reason: &'static str) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        log::error!("selector hand-off failed: {reason}");
        super::fail_editor(&handle, id);
    });
}

fn signed_point(l: LPARAM) -> POINT {
    POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 }
}

/// Same clamp, square and normalization rules as Editor.updateDrag. Screen origins may be negative.
fn bounds(a: POINT, end: POINT, shift: bool, w: i32, h: i32) -> RECT {
    let (mut x, mut y) = (end.x.clamp(0, w), end.y.clamp(0, h));
    if shift {
        let side = (x - a.x).abs().max((y - a.y).abs());
        x = (a.x + if x < a.x { -side } else { side }).clamp(0, w);
        y = (a.y + if y < a.y { -side } else { side }).clamp(0, h);
    }
    RECT { left: a.x.min(x), top: a.y.min(y), right: a.x.max(x), bottom: a.y.max(y) }
}

struct Pane {
    hwnd: HWND,
    label: String,
    surface: Surface,
    width: i32,
    height: i32,
}

impl Drop for Pane {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

const CLASS: windows::core::PCWSTR = w!("WellSnapAreaSelector");

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE | WM_DISPLAYCHANGE => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn register() -> Result<HINSTANCE, String> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: CLASS,
            lpfnWndProc: Some(window_proc),
            hCursor: LoadCursorW(None, IDC_CROSS).map_err(|e| e.to_string())?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread().to_string());
        }
        Ok(instance)
    }
}

impl Pane {
    fn new(instance: HINSTANCE, m: &MonitorInfo, bitmap: Bitmap) -> Result<Self, String> {
        let surface = Surface::new(bitmap, m)?;
        let (width, height) = (m.width as i32, m.height as i32);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS,
                w!("WellSnap"),
                WS_POPUP,
                m.x,
                m.y,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(Self { hwnd, surface, label: label_for(m), width, height })
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn paint(&self, crop: Option<RECT>, pointer: Option<POINT>, loupe: bool) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut ps);
            if !dc.is_invalid() {
                self.surface.paint(dc, crop, pointer, loupe);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Shortcut {
    capture_id: u64,
    code: String,
    ctrl_key: bool,
    shift_key: bool,
    point: Option<(i32, i32)>,
    expected_crop: Option<[i32; 4]>,
}

/// One early command is useful (e.g. Enter just after a quick drag). Replaying a sequence is
/// dangerous: a second gesture, possibly a blur, could have landed before the editor was shown.
#[derive(Default)]
struct PendingKey {
    key: Option<(String, Shortcut)>,
    interrupted: bool,
}

impl PendingKey {
    fn prepare_select_all(&mut self, key: &Shortcut) -> bool {
        if key.code != "KeyA" || !key.ctrl_key || key.shift_key {
            return false;
        }
        // Never replay an earlier finish after Ctrl+A, even during the hand-off.
        self.key = None;
        true
    }

    fn push(&mut self, mut key: Shortcut, label: &str, selection: Option<&Selection>) {
        let before_selection = !key.shift_key
            && if key.ctrl_key {
                key.code == "KeyA"
            } else {
                key.code == "F1" || (key.code == "KeyC" && key.point.is_some())
            };
        if self.interrupted || self.key.is_some() || (selection.is_none() && !before_selection) {
            return;
        }
        key.expected_crop = selection.map(Selection::crop);
        self.key = Some((label.to_owned(), key));
    }

    fn for_editor(self, label: &str, selection: Option<&Selection>) -> Option<Shortcut> {
        let (target, key) = self.key?;
        // Pixel coordinates belong to exactly one monitor. A later Ctrl+A can also replace a crop.
        (target == label && key.expected_crop == selection.map(Selection::crop)).then_some(key)
    }

    fn second_gesture(&mut self) {
        self.interrupted = true;
        // A pending tool choice is safe. Never finish, pin, copy or save an unconfirmed crop.
        self.key = self.key.take().filter(|(_, k)| {
            !k.ctrl_key
                && !k.shift_key
                && matches!(k.code.as_str(), "KeyB" | "KeyA" | "KeyP" | "KeyR" | "KeyN" | "KeyT" | "KeyM" | "KeyH")
        });
    }
}

fn modifier(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0 as i32) < 0 }
}

// Only forward editor shortcuts pressed in our own foreground window, once, to this capture.
fn shortcut(id: u64, vk: usize, down: impl Fn(VIRTUAL_KEY) -> bool) -> Option<Shortcut> {
    // The editor never treats AltGr (Ctrl+Alt) or a Windows chord as a plain Ctrl command.
    if down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN) {
        return None;
    }
    let ctrl_key = down(VK_CONTROL);
    let shift_key = down(VK_SHIFT);
    let code = match vk {
        0x0d => "Enter".to_owned(),
        0x70 => "F1".to_owned(),
        0x72 => "F3".to_owned(),
        0x44 | 0x59 if ctrl_key && !shift_key => format!("Key{}", vk as u8 as char), // Ctrl+D, Ctrl+Y
        0x41..=0x5a if b"ABCEHLMNPRSTVXZ".contains(&(vk as u8)) => format!("Key{}", vk as u8 as char),
        _ => return None,
    };
    Some(Shortcut { capture_id: id, code, ctrl_key, shift_key, point: None, expected_crop: None })
}

fn run(app: &AppHandle, id: u64, displays: Vec<(MonitorInfo, Bitmap)>, focus: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let instance = register()?;
    // Declared before the panes so all HWNDs are destroyed before another capture can proceed.
    let _visible = VISIBLE.lock().unwrap_or_else(|e| e.into_inner());
    let mut panes = Vec::new();
    for (m, bitmap) in displays {
        panes.push(Pane::new(instance, &m, bitmap)?);
    }
    let mut current = panes.iter().position(|p| p.label == focus).unwrap_or(0);
    let mut loupe = state.settings().show_loupe;
    let mut drag: Option<POINT> = None;
    let mut pointer: Option<POINT> = None;
    let mut selection: Option<Selection> = None;
    let mut pending = PendingKey::default();
    let mut switching: Option<Instant> = None;
    if !state.overlay.lock().unwrap().is_current_capture(id) {
        return Ok(());
    }
    // WM_TIMER wakes the loop even if the pointer is stationary. Nothing is repainted on a timer.
    if unsafe { SetTimer(Some(panes[current].hwnd), 1, 12, None) } == 0 {
        return Err("selector timer unavailable".into());
    }
    for pane in &panes {
        unsafe {
            let _ = ShowWindow(pane.hwnd, SW_SHOWNOACTIVATE);
        }
        pane.invalidate();
        pane.paint(None, None, false);
    }
    unsafe {
        let _ = GdiFlush();
        let _ = SetForegroundWindow(panes[current].hwnd);
    }
    let elapsed = state.overlay.lock().unwrap().started.map(|t| t.elapsed());
    #[cfg(all(feature = "bench", not(feature = "telemetry")))]
    {
        let target =
            if std::env::var_os("WELLSNAP_OTHER_MONITOR").is_some() { (current + 1) % panes.len() } else { current };
        super::bench::interactive(app, id, panes[target].hwnd);
    }
    if let Some(t) = elapsed {
        log::info!("native selector interactive {:.1} ms after hotkey", t.as_secs_f64() * 1000.0);
        super::record_first_ready(app, id, focus, t);
    }
    let mut msg = MSG::default();
    loop {
        if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
            cancel(app, id);
            return Ok(());
        }
        let index = panes.iter().position(|p| p.hwnd == msg.hwnd);
        if drag.is_some() && unsafe { GetCapture() } != panes[current].hwnd {
            drag = None;
            panes[current].invalidate();
        }
        match msg.message {
            WM_PAINT if index.is_some() => {
                let i = index.unwrap();
                let pane = &panes[i];
                let crop = selection
                    .as_ref()
                    .map(Selection::rect)
                    .or_else(|| Some(bounds(drag?, pointer?, modifier(VK_SHIFT), pane.width, pane.height)));
                if i == current {
                    pane.paint(crop, pointer, loupe && selection.is_none());
                } else {
                    pane.paint(None, None, false);
                }
            }
            WM_LBUTTONDOWN if selection.is_some() => pending.second_gesture(),
            WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP if index.is_some() && selection.is_none() => {
                let i = index.unwrap();
                if drag.is_none() && i != current {
                    panes[current].invalidate();
                    current = i;
                }
                let pane = &panes[current];
                let p = signed_point(msg.lParam);
                pointer = Some(p);
                if msg.message == WM_LBUTTONDOWN && drag.is_none() {
                    // A mouse press can overtake a queued switch to the idle editor.
                    let mut ov = state.overlay.lock().unwrap();
                    if !ov.is_current_capture(id) {
                        return Ok(());
                    }
                    let Some(gate) = &mut ov.early else { return Ok(()) };
                    gate.owns_gesture = true;
                    gate.idle_presented = false;
                    let shown = std::mem::take(&mut ov.shown);
                    drop(ov);
                    switching = None;
                    drag = Some(POINT { x: p.x.clamp(0, pane.width), y: p.y.clamp(0, pane.height) });
                    unsafe {
                        SetCapture(pane.hwnd);
                    }
                    for label in shown {
                        if let Some(win) = app.get_webview_window(&label) {
                            let _ = win.hide();
                        }
                    }
                } else if msg.message == WM_LBUTTONUP
                    && let Some(a) = drag.take()
                {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let rect = bounds(a, p, msg.wParam.0 & 4 != 0, pane.width, pane.height);
                    selection = Selection::new(id, rect, p);
                    #[cfg(all(feature = "bench", not(feature = "telemetry")))]
                    super::bench::released(id);
                }
                pane.invalidate();
            }
            WM_KEYDOWN | WM_KEYUP => {
                if msg.wParam.0 == VK_SHIFT.0 as usize {
                    panes[current].invalidate();
                } else if msg.message == WM_KEYDOWN && msg.lParam.0 & (1 << 30) == 0 {
                    if msg.wParam.0 == VK_ESCAPE.0 as usize {
                        if drag.take().is_none() {
                            cancel(app, id);
                            return Ok(());
                        }
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        panes[current].invalidate();
                    } else if let Some(mut key) = shortcut(id, msg.wParam.0, modifier) {
                        let select_all = drag.is_none() && pending.prepare_select_all(&key);
                        if select_all && switching.is_none() {
                            let pane = &panes[current];
                            let end = POINT { x: pane.width, y: pane.height };
                            selection = Selection::new(id, bounds(POINT::default(), end, false, end.x, end.y), end);
                            pane.invalidate();
                        } else if key.code == "KeyZ" && !key.ctrl_key && !key.shift_key && selection.is_none() {
                            loupe = !loupe;
                            panes[current].invalidate();
                            let settings = state.update_settings(|s| s.show_loupe = loupe);
                            let _ = app.emit("settings:changed", settings);
                        } else if drag.is_none() {
                            if !key.ctrl_key && key.code == "KeyC" {
                                key.point = pointer.map(|p| (p.x, p.y));
                            }
                            pending.push(key, &panes[current].label, selection.as_ref());
                        }
                    }
                }
            }
            WM_TIMER =>
            {
                #[cfg(all(feature = "bench", not(feature = "telemetry")))]
                if !super::bench::drag_during_switch() || drag.is_some() {
                    super::bench::tick(id, panes[current].hwnd);
                }
            }
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }

        let label = &panes[current].label;
        let mut ov = state.overlay.lock().unwrap();
        if !ov.is_current_capture(id) {
            return Ok(());
        }
        if let Some(since) = switching {
            if ov.focus.as_ref().is_some_and(|target| ov.shown.contains(target))
                && ov.early.as_ref().is_none_or(|gate| gate.idle_presented)
            {
                ov.early = None;
                let target = ov.focus.clone();
                drop(ov);
                if let Some(target) = target
                    && let Some(key) = pending.for_editor(&target, selection.as_ref())
                {
                    let _ = app.emit_to(target.as_str(), "overlay:shortcut", &key);
                }
                return Ok(());
            }
            if since.elapsed() > Duration::from_secs(2) {
                drop(ov);
                failed(app, id, "editor did not show");
                return Ok(());
            }
            continue;
        }
        let Some(gate) = &mut ov.early else { return Ok(()) };
        gate.owns_gesture = drag.is_some() || selection.is_some();
        if gate.delivery_finished && selection.is_some() && !gate.ready.contains(label) {
            drop(ov);
            failed(app, id, "editor did not load");
            return Ok(());
        }
        if drag.is_some() {
            continue;
        }
        if let Some(area) = &selection {
            if gate.ready.contains(label) {
                gate.adopting = Some(label.clone());
                drop(ov);
                switching = Some(Instant::now());
                if app.emit_to(label.as_str(), "overlay:selection", area).is_err() {
                    failed(app, id, "could not send selection");
                    return Ok(());
                }
            }
        } else if gate.ready.len() == panes.len() || gate.delivery_finished {
            drop(ov);
            switching = Some(Instant::now());
            show_editors(app, id, Some(label.clone()));
            #[cfg(all(feature = "bench", not(feature = "telemetry")))]
            if super::bench::drag_during_switch() {
                super::bench::start_drag(panes[current].hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u8, ctrl: bool) -> Shortcut {
        shortcut(1, vk as usize, |k| ctrl && k == VK_CONTROL).unwrap()
    }

    fn crop() -> Selection {
        Selection::new(1, RECT { left: 10, top: 20, right: 70, bottom: 60 }, POINT::default()).unwrap()
    }

    #[test]
    fn early_copy_must_be_the_first_action_after_an_uninterrupted_selection() {
        let area = crop();
        let mut pending = PendingKey::default();
        pending.push(key(b'C', true), "a", None);
        assert!(pending.key.is_none());
        pending.push(key(b'C', true), "a", Some(&area));
        assert!(pending.key.is_some());
        pending.second_gesture();
        pending.push(key(0x0d, false), "a", Some(&area));
        assert!(pending.key.is_none());
        let mut pending = PendingKey::default();
        pending.push(key(b'B', false), "a", Some(&area));
        pending.second_gesture();
        pending.push(key(b'C', true), "a", Some(&area));
        assert_eq!(pending.for_editor("a", Some(&area)).unwrap().code, "KeyB");
    }

    #[test]
    fn idle_handoff_accepts_select_all_but_no_unbounded_finish() {
        let mut pending = PendingKey::default();
        pending.push(key(b'C', true), "a", None);
        pending.push(key(0x0d, false), "a", None);
        pending.push(key(b'A', true), "a", None);
        let action = pending.for_editor("a", None).unwrap();
        assert_eq!(action.code, "KeyA");
        assert!(action.ctrl_key);
        assert_eq!(action.expected_crop, None);
    }

    #[test]
    fn select_all_discards_a_pending_finish_but_allows_a_new_copy() {
        let area = crop();
        let full = Selection::new(1, RECT { left: 0, top: 0, right: 800, bottom: 600 }, POINT::default()).unwrap();
        let add = shortcut(1, 0x0d, |k| k == VK_SHIFT).unwrap();
        for finish in [
            key(b'C', true),
            key(b'S', true),
            key(b'P', true),
            key(b'D', true),
            key(0x0d, false),
            key(0x72, false),
            add,
        ] {
            let mut pending = PendingKey::default();
            pending.push(finish, "a", Some(&area));
            assert!(pending.key.is_some());
            assert!(pending.prepare_select_all(&key(b'A', true)));
            assert!(pending.key.is_none());
            pending.push(key(b'C', true), "a", Some(&full));
            let copy = pending.for_editor("a", Some(&full)).unwrap();
            assert_eq!(copy.expected_crop, Some([0, 0, 800, 600]));
        }
    }

    #[test]
    fn shortcut_is_bound_to_the_original_monitor_and_physical_crop() {
        let area = crop();
        let queued = || {
            let mut pending = PendingKey::default();
            pending.push(key(b'C', true), "a", Some(&area));
            pending
        };
        let copy = queued().for_editor("a", Some(&area)).unwrap();
        assert_eq!(serde_json::to_value(copy).unwrap()["expectedCrop"], serde_json::json!([10, 20, 60, 40]));
        let moved = Selection { x: 11, ..area.clone() };
        assert!(queued().for_editor("a", Some(&moved)).is_none());
        assert!(queued().for_editor("b", Some(&area)).is_none());

        let color = || {
            let mut pending = PendingKey::default();
            let mut pick = key(b'C', false);
            pick.point = Some((25, 30));
            pending.push(pick, "a", None);
            pending
        };
        assert_eq!(color().for_editor("a", None).unwrap().point, Some((25, 30)));
        assert!(color().for_editor("b", None).is_none());
        assert!(color().for_editor("a", Some(&area)).is_none());
    }

    #[test]
    fn extra_modifiers_do_not_turn_into_editor_shortcuts() {
        for extra in [VK_MENU, VK_LWIN, VK_RWIN] {
            for vk in [b'A', b'C', b'D', b'S', b'Y', 0x0d] {
                assert!(shortcut(1, vk as usize, |k| k == extra || k == VK_CONTROL).is_none());
                assert!(shortcut(1, vk as usize, |k| k == extra).is_none());
            }
        }
        assert_eq!(key(b'D', true).code, "KeyD");
        assert_eq!(key(b'Y', true).code, "KeyY");
        for vk in *b"DY" {
            assert!(shortcut(1, vk as usize, |_| false).is_none());
            assert!(shortcut(1, vk as usize, |k| k == VK_CONTROL || k == VK_SHIFT).is_none());
        }
    }

    #[test]
    fn drag_direction_and_final_mouse_position() {
        let start = POINT { x: 700, y: 450 };
        let end = signed_point(LPARAM((100 << 16) | 0xfff0));
        assert_eq!(end.x, -16);
        let r = bounds(start, end, false, 800, 600);
        assert_eq!(r, RECT { left: 0, top: 100, right: 700, bottom: 450 });
        let s = Selection::new(9, r, end).unwrap();
        assert_eq!((s.capture_id, s.w, s.h, s.end_x), (9, 700, 350, -16));
        assert!(Selection::new(1, bounds(start, POINT { x: 704, y: 590 }, false, 800, 600), end).is_none());
        assert_eq!(
            bounds(start, POINT { x: 770, y: 425 }, true, 800, 600),
            RECT { left: 700, top: 380, right: 770, bottom: 450 }
        );
        assert_eq!(bounds(start, POINT { x: 750, y: 250 }, true, 800, 600).right, 800);
    }
}
