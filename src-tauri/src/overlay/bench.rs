//! Opt-in Windows release benchmark. Same handler, capture, frame transport and real windows
//! as the tray app. Only the ten-minute wait is skipped. Never persists or copies screenshots.

use super::*;
use std::sync::Mutex;
use std::thread::sleep;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsChild, PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

static SHOWN: Mutex<Option<(u64, Duration)>> = Mutex::new(None);
static FIRST: Mutex<Option<(u64, Instant, Duration)>> = Mutex::new(None);
static RELEASED: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
static TOOLBAR: Mutex<Option<(u64, Duration)>> = Mutex::new(None);
static MAX_CAPTURE: Mutex<f64> = Mutex::new(0.0);

pub fn frames_ready(max_capture_ms: f64) {
    *MAX_CAPTURE.lock().unwrap() = max_capture_ms;
}

pub fn delay_editor_for_test() {
    if enabled()
        && !preview()
        && std::env::var_os("WELLSNAP_TEST_CARD").is_some()
        && let Ok(ms) = std::env::var("WELLSNAP_SLOW_EDITOR_MS").unwrap_or_default().parse::<u64>()
    {
        sleep(Duration::from_millis(ms.min(10_000)));
    }
}

/// Exercise a press that arrives after the UI decided to show the editor but before it is on screen.
pub fn drag_during_switch() -> bool {
    !preview() && std::env::var("WELLSNAP_TEST_CARD").as_deref() == Ok("handoff")
}

/// Manual UI smoke with a synthetic frame. Never send the user's screen to a screenshot test.
pub fn test_card(m: &MonitorInfo) -> Option<Frame> {
    if preview() || !enabled() || std::env::var_os("WELLSNAP_TEST_CARD").is_none() {
        return None;
    }
    let (width, height) = (m.width, m.height);
    let mut rgba = vec![255; width as usize * height as usize * 4];
    for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        *p = match (x, y) {
            (240..960, 180..640) => [242, 247, 252, 255],
            _ => [26, 42, 60, 255],
        };
        if (280..920).contains(&x) && (240..580).contains(&y) {
            *p = if (x + y) / 80 % 2 == 0 { [0, 130, 120, 255] } else { [84, 187, 176, 255] };
        }
    }
    Some(Frame { width, height, rgba, capture_ms: 0.0 })
}

pub fn interactive(app: &AppHandle, id: u64, hwnd: HWND) {
    if preview() || !enabled() {
        return;
    }
    let state = app.state::<AppState>();
    let ov = state.overlay.lock().unwrap();
    let Some(started) = ov.started.filter(|_| ov.is_current_capture(id)) else { return };
    *FIRST.lock().unwrap() = Some((id, started, started.elapsed()));
    drop(ov);
    // Send only to this selector's window, on its own thread. Never move the real cursor.
    if std::env::var_os("WELLSNAP_DRAG_MS").is_some() && !drag_during_switch() {
        start_drag(hwnd);
    }
}

pub fn start_drag(hwnd: HWND) {
    let reverse = std::env::var_os("WELLSNAP_REVERSE").is_some();
    let start = if reverse { (640 << 16) | 960 } else { (180 << 16) | 240 };
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), LPARAM(start));
        let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(1), LPARAM((460 << 16) | 600));
    }
}

pub fn tick(id: u64, hwnd: HWND) {
    let Some((_, start, first)) = FIRST.lock().unwrap().filter(|(i, _, _)| *i == id) else { return };
    let Some(ms) = std::env::var("WELLSNAP_DRAG_MS").ok().and_then(|s| s.parse::<u64>().ok()) else { return };
    if start.elapsed() >= first + Duration::from_millis(ms) && !RELEASED.lock().unwrap().is_some_and(|(i, _)| i == id) {
        let reverse = std::env::var_os("WELLSNAP_REVERSE").is_some();
        let end = if reverse { (180 << 16) | 240 } else { (640 << 16) | 960 };
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(end));
        }
    }
}

pub fn released(id: u64) {
    *RELEASED.lock().unwrap() = Some((id, Instant::now()));
}

pub fn toolbar(id: u64) {
    if let Some((_, instant)) = RELEASED.lock().unwrap().filter(|(i, _)| *i == id) {
        TOOLBAR.lock().unwrap().get_or_insert((id, instant.elapsed()));
    }
}

pub fn preview() -> bool {
    cfg!(feature = "capture-preview") && std::env::var_os("WELLSNAP_COMPARE").is_none()
}

pub fn enabled() -> bool {
    preview() || std::env::var_os("WELLSNAP_COMPARE").is_some()
}

pub fn shown(app: &AppHandle, id: u64) {
    if !enabled() {
        return;
    }
    let state = app.state::<AppState>();
    let ov = state.overlay.lock().unwrap();
    if let Some(started) = ov.started.filter(|_| ov.is_current_capture(id)) {
        *SHOWN.lock().unwrap() = Some((id, started.elapsed()));
    }
}

fn check_focus(app: &AppHandle, id: u64) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = handle.state::<AppState>();
        let label = state.overlay.lock().unwrap().focus.clone();
        let Some(win) = label.and_then(|s| handle.get_webview_window(&s)) else { return };
        let Ok(hwnd) = win.hwnd() else { return };
        let keyboard = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        log::info!("[benchtest] id={id} {} foreground={} webview={}", win.label(),
            unsafe { GetForegroundWindow() == hwnd },
            unsafe { IsChild(hwnd, keyboard).as_bool() });
        if std::env::var_os("WELLSNAP_TEST_CARD").is_some() {
            let _ = win.eval(r#"window.__TAURI_INTERNALS__.invoke("log_metric",{name:"editorFocused", value:Number(document.hasFocus())})"#);
        }
    });
}

/// Verify two independent ways of reading the same known image from the selected physical monitor.
/// The pixels never leave this function. Do not log or persist the screen contents.
fn verify_card(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    let monitor = {
        let ov = state.overlay.lock().unwrap();
        let Some(m) = ov.monitors.iter().find(|m| ov.live.as_ref() == Some(&label_for(m))) else { return false };
        m.clone()
    };
    let Some(card) = test_card(&monitor) else { return false };
    let matches = |bytes: &[u8]| {
        let mut hits = 0;
        for y in [260, 340, 420, 500] {
            for x in [325, 405, 485, 565, 645, 725, 805] {
                let i = (y * monitor.width as usize + x) * 4;
                if let (Some(a), Some(b)) = (bytes.get(i..i + 4), card.rgba.get(i..i + 4))
                    && a.iter().zip(b).all(|(v, w)| v.abs_diff(*w) <= 2)
                {
                    hits += 1;
                }
            }
        }
        hits >= 26
    };
    let gdi = capture::read_screen_for_test(&monitor).is_some_and(|f| matches(&f.rgba));
    let dxgi = capture::dxgi::try_capture(&monitor).is_some_and(|(_, _, rgba)| matches(&rgba));
    log::info!("[benchtest] Display {} test pattern GDI={gdi} DXGI={dxgi}", monitor.id);
    gdi && dxgi
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if preview() {
            // Launch a second time for a warm capture. Keep pins and the set available until closed.
            begin_capture(&app);
            let state = app.state::<AppState>();
            loop {
                sleep(Duration::from_millis(500));
                let idle = {
                    let ov = state.overlay.lock().unwrap();
                    !ov.active && ov.last_used.is_some_and(|t| t.elapsed() >= Duration::from_secs(30))
                };
                if idle && app.webview_windows().values().all(|w| !w.is_visible().unwrap_or(false)) {
                    app.exit(0);
                    return;
                }
            }
        }
        let cycles = std::env::var("WELLSNAP_COMPARE").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
        let monitors = capture::monitors(&app);
        for m in &monitors {
            log::info!("[compare] display {} {}x{} scale {}", m.id, m.width, m.height, m.scale);
        }
        let state = app.state::<AppState>();
        log::info!("[compare] begin cycles={cycles}");
        for cycle in 1..=cycles {
            for mode in ["cold", "warm"] {
                sleep(Duration::from_millis(if mode == "cold" { 2400 } else { 550 }));
                *SHOWN.lock().unwrap() = None;
                *FIRST.lock().unwrap() = None;
                *TOOLBAR.lock().unwrap() = None;
                let full_screen = std::env::var("WELLSNAP_TEST_CARD").as_deref() == Ok("fullscreen");
                if full_screen {
                    begin_full_screen(&app);
                } else {
                    begin_capture(&app);
                }
                let id = state.overlay.lock().unwrap().capture_id;
                let fixture = std::env::var_os("WELLSNAP_TEST_CARD").is_some();
                let deadline = Instant::now() + Duration::from_secs(if fixture { 30 } else { 8 });
                let visible = loop {
                    if let Some((_, _, elapsed)) = FIRST.lock().unwrap().filter(|(i, _, _)| *i == id) {
                        break elapsed;
                    }
                    if let Some((_, elapsed)) = SHOWN.lock().unwrap().filter(|(current, _)| *current == id) {
                        break elapsed;
                    }
                    if Instant::now() >= deadline {
                        log::error!("[compare] timed out id={id}");
                        app.exit(1);
                        return;
                    }
                    sleep(Duration::from_millis(2));
                };
                wait_for_screen_update();
                let present = state.overlay.lock().unwrap().started.unwrap().elapsed().as_secs_f64() * 1000.0;
                let dragged = mode == "cold" && std::env::var_os("WELLSNAP_DRAG_MS").is_some();
                let editor = loop {
                    if let Some((_, e)) = SHOWN.lock().unwrap().filter(|(i, _)| *i == id)
                        && (!dragged || TOOLBAR.lock().unwrap().is_some())
                    {
                        break e;
                    }
                    if Instant::now() >= deadline {
                        log::error!("[compare] editor or toolbar timed out id={id}");
                        app.exit(1);
                        return;
                    }
                    sleep(Duration::from_millis(3));
                };
                let capture = *MAX_CAPTURE.lock().unwrap();
                let panel = TOOLBAR.lock().unwrap().map_or(-1.0, |(_, t)| t.as_secs_f64() * 1000.0);
                log::info!(
                    "[compare] {cycle},{mode},{capture:.2},{:.2},{present:.2},{:.2},{panel:.2}",
                    visible.as_secs_f64() * 1000.0,
                    editor.as_secs_f64() * 1000.0
                );
                if dragged {
                    early::wait_for_previous();
                    wait_for_screen_update();
                    if let Some((_, release)) = RELEASED.lock().unwrap().filter(|(i, _)| *i == id) {
                        log::info!(
                            "[benchtest] release to editor after compositor {:.2} ms",
                            release.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                }
                sleep(Duration::from_millis(100));
                check_focus(&app, id);
                if matches!(std::env::var("WELLSNAP_TEST_CARD").as_deref(), Ok("verify" | "fullscreen" | "handoff")) {
                    sleep(Duration::from_millis(850));
                    let live = state.overlay.lock().unwrap().live.clone();
                    let visible = app
                        .webview_windows()
                        .into_iter()
                        .filter(|(label, win)| is_overlay_label(label) && win.is_visible().unwrap_or(false))
                        .map(|(label, _)| label)
                        .collect::<Vec<_>>();
                    let one = visible.len() == 1 && live.as_ref() == visible.first();
                    log::info!("[benchtest] fullscreen={full_screen} exactly one selected editor={one}");
                    app.exit(if one && verify_card(&app) { 0 } else { 1 });
                    return;
                }
                if std::env::var_os("WELLSNAP_TEST_CARD").is_some() {
                    for _ in 0..450 {
                        if !state.overlay.lock().unwrap().active {
                            break;
                        }
                        sleep(Duration::from_millis(100));
                    }
                    app.exit(0);
                    return;
                }
                sleep(Duration::from_millis(50));
                let (tx, rx) = mpsc::channel();
                let ui = app.clone();
                app.run_on_main_thread(move || {
                    hide_all(&ui);
                    let _ = tx.send(());
                })
                .unwrap();
                rx.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            sleep(Duration::from_millis(350));
            state.overlay.lock().unwrap().last_used = Instant::now().checked_sub(IDLE_RELEASE_AFTER);
            release_if_idle(&app);
            if app.webview_windows().keys().any(|label| is_overlay_label(label)) {
                log::error!("[compare] overlay did not unload");
                app.exit(1);
                return;
            }
        }
        sleep(Duration::from_millis(1500));
        log::info!("[compare] done");
        app.exit(0);
    });
}
