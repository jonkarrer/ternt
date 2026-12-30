//! Debug-build-only test harness.
//!
//! `TERNT_TEST=path/to/script.js` runs the script inside the UI webview once
//! it has mounted. The script drives the app through the same commands the UI
//! uses (`window.__ternt`, see src/lib/debug.ts) plus the helpers here.

use std::process::Command;

use tauri::{AppHandle, LogicalSize, Manager};

use crate::browser::{MAIN_WINDOW, UI_WEBVIEW};

/// Called by the UI on mount; evaluates the test script if one was given.
#[tauri::command]
pub async fn debug_ready(app: AppHandle) -> Result<(), String> {
    let Ok(path) = std::env::var("TERNT_TEST") else {
        return Ok(());
    };
    let script = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    // Start from a clean slate: no command bar over the window.
    crate::palette::close(&app).map_err(|e| e.to_string())?;
    let ui = app.get_webview(UI_WEBVIEW).ok_or("no ui webview")?;
    ui.eval(format!(
        "(async () => {{ const t = window.__ternt; try {{ {script}\n }} catch (e) {{ await t.log('FAIL ' + (e?.message ?? e) + '\\n' + (e?.stack ?? '')); }} finally {{ await t.log('TEST DONE'); }} }})()"
    ))
    .map_err(|e| e.to_string())
}

/// Test settings can arrive as `--ternt-test-env=<file>` (lines of
/// `KEY=VALUE`) instead of the environment: relaunching after an update goes
/// through LaunchServices, which keeps arguments but not the environment.
pub fn load_env_from_args() {
    let Some(path) =
        std::env::args().find_map(|a| a.strip_prefix("--ternt-test-env=").map(String::from))
    else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
        // SAFETY: called first thing in `run`, before any other thread exists.
        unsafe { std::env::set_var(key.trim(), value.trim()) };
    }
}

/// Prints `[test] …`, and appends it to `$TERNT_TEST_LOG` if set (a relaunched
/// app's stdout goes nowhere).
#[tauri::command]
pub fn debug_log(message: String) {
    println!("[test] {message}");
    if let Some(path) = std::env::var_os("TERNT_TEST_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "[test] {message}");
        }
    }
}

/// Evaluate JS in another webview (palette, terminal, a tab).
#[tauri::command]
pub async fn debug_eval(app: AppHandle, label: String, js: String) -> Result<(), String> {
    app.get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?
        .eval(js)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn debug_resize(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
    app.get_window(MAIN_WINDOW)
        .ok_or("no window")?
        .set_size(LogicalSize::new(width, height))
        .map_err(|e| e.to_string())
}

/// Capture just one window (the main one unless `window` names another) to
/// `$TERNT_SHOTS/<name>.png`.
#[tauri::command]
pub async fn debug_screenshot(
    app: AppHandle,
    name: String,
    window: Option<String>,
) -> Result<String, String> {
    let window = app
        .get_window(window.as_deref().unwrap_or(MAIN_WINDOW))
        .ok_or("no window")?;
    let ns_window =
        window.ns_window().map_err(|e| e.to_string())? as *const objc2::runtime::AnyObject;
    let number: isize = unsafe { objc2::msg_send![&*ns_window, windowNumber] };
    let dir =
        std::env::var("TERNT_SHOTS").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    let path = format!("{dir}/{name}.png");
    let status = Command::new("screencapture")
        .args(["-x", "-o", "-l", &number.to_string(), &path])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("screencapture exited with {status}"));
    }
    Ok(path)
}

/// Let scripts open windows without a user gesture, so tests can exercise
/// the popup path (WebKit blocks gesture-less `window.open` by default).
#[tauri::command]
pub async fn debug_allow_popups(app: AppHandle, label: String) -> Result<(), String> {
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    webview
        .with_webview(|platform| unsafe {
            let view = &*(platform.inner() as *const objc2::runtime::AnyObject);
            let config: *mut objc2::runtime::AnyObject = objc2::msg_send![view, configuration];
            let prefs: *mut objc2::runtime::AnyObject = objc2::msg_send![&*config, preferences];
            let _: () = objc2::msg_send![&*prefs, setJavaScriptCanOpenWindowsAutomatically: true];
        })
        .map_err(|e| e.to_string())
}

/// Give a page WebKit's fake camera and microphone (no macOS prompt, no
/// devices needed), on http too. Reload the page after.
#[tauri::command]
pub async fn debug_mock_media(app: AppHandle, label: String) -> Result<(), String> {
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    webview
        .with_webview(|platform| unsafe {
            let view = &*(platform.inner() as *const objc2::runtime::AnyObject);
            let config: *mut objc2::runtime::AnyObject = objc2::msg_send![view, configuration];
            let prefs: *mut objc2::runtime::AnyObject = objc2::msg_send![&*config, preferences];
            let _: () = objc2::msg_send![&*prefs, _setMockCaptureDevicesEnabled: true];
            let _: () = objc2::msg_send![&*prefs, _setMediaCaptureRequiresSecureConnection: false];
        })
        .map_err(|e| e.to_string())
}

/// Labels of all open windows (popups, Settings, Little Ternt).
#[tauri::command]
pub fn debug_windows(app: AppHandle) -> Vec<String> {
    // Windows holding several webviews (main, Little Ternt) aren't
    // webview windows.
    app.windows().into_keys().collect()
}

/// See `browser::bench_snapshot`.
#[tauri::command]
pub async fn debug_bench_snapshot(app: AppHandle, n: u32) -> (f64, f64, usize) {
    crate::browser::bench_snapshot(&app, n)
}

#[tauri::command]
pub fn debug_quit(app: AppHandle) {
    app.exit(0);
}

/// Scratch values other webviews hand back to the test script (it can only
/// eval into them, not read results).
static VALUES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

#[tauri::command]
pub fn debug_set(key: String, value: String) {
    let mut values = VALUES.lock().unwrap();
    values.retain(|(k, _)| *k != key);
    values.push((key, value));
}

#[tauri::command]
pub fn debug_get(key: String) -> Option<String> {
    VALUES
        .lock()
        .unwrap()
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

/// The clipboard's text, to verify Copy URL / Copy Link.
#[tauri::command]
pub fn debug_clipboard() -> Result<String, String> {
    let out = Command::new("pbpaste")
        .output()
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Which webview has keyboard focus (holds the window's first responder),
/// independent of whether the app is frontmost.
#[tauri::command]
pub async fn debug_focused(app: AppHandle) -> Option<String> {
    let window = app.get_window(MAIN_WINDOW)?;
    let ns_window = window.ns_window().ok()? as usize;
    let (tx, rx) = std::sync::mpsc::channel();
    let webviews: Vec<(String, usize)> = app
        .webviews()
        .into_iter()
        .filter_map(|(label, webview)| {
            let (vtx, vrx) = std::sync::mpsc::channel();
            webview
                .with_webview(move |p| vtx.send(p.inner() as usize).unwrap())
                .ok()?;
            Some((label, vrx.recv().ok()?))
        })
        .collect();
    window
        .run_on_main_thread(move || unsafe {
            use objc2::runtime::AnyObject;
            let ns_window = &*(ns_window as *const AnyObject);
            let responder: *mut AnyObject = objc2::msg_send![ns_window, firstResponder];
            if responder.is_null() {
                let _ = tx.send(None);
                return;
            }
            let found = webviews.into_iter().find(|(_, view)| {
                let view = *view as *const AnyObject;
                let is_view: bool =
                    objc2::msg_send![&*responder, isKindOfClass: objc2::class!(NSView)];
                is_view && objc2::msg_send![&*responder, isDescendantOf: &*view]
            });
            let _ = tx.send(found.map(|(label, _)| label));
        })
        .ok()?;
    rx.recv().ok().flatten()
}

/// A webview's frame (logical px, window coordinates), whether it's
/// hidden, and its place in the stack of views (0 at the bottom), to check
/// split view layouts and what's drawn over what.
#[derive(serde::Serialize)]
pub struct ViewFrame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    hidden: bool,
    stack: usize,
    /// Whether it can be inspected (Inspect Element), and whether the Web
    /// Inspector is open on it.
    inspectable: bool,
    devtools: bool,
}

#[tauri::command]
pub async fn debug_view(app: AppHandle, label: String) -> Result<ViewFrame, String> {
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    webview
        .with_webview(move |p| unsafe {
            let view = &*(p.inner() as *const objc2::runtime::AnyObject);
            let hidden: bool = objc2::msg_send![view, isHidden];
            let frame: objc2_foundation::NSRect = objc2::msg_send![view, frame];
            let ns_view = &*(p.inner() as *const objc2_app_kit::NSView);
            let stack = ns_view.superview().map_or(0, |parent| {
                parent
                    .subviews()
                    .iter()
                    .position(|v| std::ptr::eq(&*v, ns_view))
                    .unwrap_or(0)
            });
            let inspectable: bool = objc2::msg_send![view, isInspectable];
            let _ = tx.send((frame, hidden, stack, inspectable));
        })
        .map_err(|e| e.to_string())?;
    let (frame, hidden, stack, inspectable) = rx.recv().map_err(|e| e.to_string())?;
    Ok(ViewFrame {
        x: frame.origin.x,
        y: frame.origin.y,
        width: frame.size.width,
        height: frame.size.height,
        hidden,
        stack,
        inspectable,
        devtools: webview.is_devtools_open(),
    })
}

/// Give a webview the keyboard, as a click into it would.
#[tauri::command]
pub async fn debug_focus(app: AppHandle, label: String) -> Result<(), String> {
    app.get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?
        .set_focus()
        .map_err(|e| e.to_string())
}

/// Open a link the way macOS hands one over from another app.
#[tauri::command]
pub async fn debug_open_external(app: AppHandle, url: String) -> Result<(), String> {
    let url = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
    crate::little::open_external(&app, url).map_err(|e| e.to_string())
}

/// Whether a test script is running (`TERNT_TEST`).
pub fn testing() -> bool {
    std::env::var_os("TERNT_TEST").is_some()
}

/// Links handed to other apps; tests record them instead of launching apps.
static OTHER_APP_LINKS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// Finished downloads: (path, success).
static DOWNLOADS: std::sync::Mutex<Vec<(String, bool)>> = std::sync::Mutex::new(Vec::new());

pub fn record_other_app_link(url: &tauri::Url) {
    OTHER_APP_LINKS.lock().unwrap().push(url.to_string());
}

/// Tests save downloads under `$TERNT_SHOTS/downloads`, not ~/Downloads.
pub fn redirect_download(destination: &mut std::path::PathBuf) {
    let (Some(out), Some(name)) = (std::env::var_os("TERNT_SHOTS"), destination.file_name()) else {
        return;
    };
    let dir = std::path::Path::new(&out).join("downloads");
    let _ = std::fs::create_dir_all(&dir);
    *destination = dir.join(name);
}

/// Downloads opened (or shown in Finder, with "reveal:") from the sidebar.
static OPENED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn record_opened(path: &std::path::Path, reveal: bool) {
    let kind = if reveal { "reveal" } else { "open" };
    OPENED
        .lock()
        .unwrap()
        .push(format!("{kind}:{}", path.display()));
}

#[tauri::command]
pub fn debug_opened() -> Vec<String> {
    OPENED.lock().unwrap().clone()
}

pub fn record_download(path: &std::path::Path, success: bool) {
    DOWNLOADS
        .lock()
        .unwrap()
        .push((path.display().to_string(), success));
}

#[tauri::command]
pub fn debug_other_app_links() -> Vec<String> {
    OTHER_APP_LINKS.lock().unwrap().clone()
}

/// Finished downloads, with each file's contents (empty if it failed).
#[tauri::command]
pub fn debug_downloads() -> Vec<(String, bool, String)> {
    DOWNLOADS
        .lock()
        .unwrap()
        .iter()
        .map(|(path, ok)| {
            (
                path.clone(),
                *ok,
                std::fs::read_to_string(path).unwrap_or_default(),
            )
        })
        .collect()
}

/// Click at (x, y) in a webview (CSS px from its top left) with real mouse
/// events, so pages see a user gesture (a scripted `.click()` isn't one).
/// With `to`, drag there instead (selecting text); `keys` are held
/// ("alt", "cmd", "shift").
#[tauri::command]
pub async fn debug_click(
    app: AppHandle,
    label: String,
    x: f64,
    y: f64,
    to: Option<(f64, f64)>,
    keys: Option<Vec<String>>,
) -> Result<(), String> {
    // NSEventModifierFlagShift, Option, Command
    let modifiers: usize = [("shift", 1 << 17), ("alt", 1 << 19), ("cmd", 1 << 20)]
        .iter()
        .filter(|(key, _)| keys.iter().flatten().any(|k| k == key))
        .map(|(_, flag)| flag)
        .sum();
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    webview
        .with_webview(move |p| unsafe {
            use objc2::runtime::AnyObject;
            use objc2_foundation::NSPoint;
            let view = &*(p.inner() as *const AnyObject);
            let window: *mut AnyObject = objc2::msg_send![view, window];
            let flipped: bool = objc2::msg_send![view, isFlipped];
            let bounds: objc2_foundation::NSRect = objc2::msg_send![view, bounds];
            let in_window = |x: f64, y: f64| -> NSPoint {
                let local = NSPoint::new(x, if flipped { y } else { bounds.size.height - y });
                objc2::msg_send![view, convertPoint: local, toView: std::ptr::null::<AnyObject>()]
            };
            let number: isize = objc2::msg_send![&*window, windowNumber];
            let info: *mut AnyObject = objc2::msg_send![objc2::class!(NSProcessInfo), processInfo];
            let now: f64 = objc2::msg_send![&*info, systemUptime];
            // NSEventTypeLeftMouseDown, LeftMouseDragged, LeftMouseUp
            let (end_x, end_y) = to.unwrap_or((x, y));
            let mut events = vec![(1usize, x, y)];
            if to.is_some() {
                events.extend((1..=10).map(|i| {
                    let f = i as f64 / 10.0;
                    (6, x + (end_x - x) * f, y + (end_y - y) * f)
                }));
            }
            events.push((2, end_x, end_y));
            // The window's hit view gets the events (sending them through the
            // window would be swallowed while the app is in the background),
            // and becomes first responder on mouse down as AppKit does.
            let content: *mut AnyObject = objc2::msg_send![&*window, contentView];
            let superview: *mut AnyObject = objc2::msg_send![&*content, superview];
            let start = in_window(x, y);
            let start: NSPoint = objc2::msg_send![&*superview, convertPoint: start, fromView: std::ptr::null::<AnyObject>()];
            let target: *mut AnyObject = objc2::msg_send![&*content, hitTest: start];
            let target = if target.is_null() { view as *const _ as *mut AnyObject } else { target };
            for (i, (kind, x, y)) in events.into_iter().enumerate() {
                let event: *mut AnyObject = objc2::msg_send![
                    objc2::class!(NSEvent),
                    mouseEventWithType: kind,
                    location: in_window(x, y),
                    modifierFlags: modifiers,
                    timestamp: now + i as f64 * 0.01,
                    windowNumber: number,
                    context: std::ptr::null::<AnyObject>(),
                    eventNumber: 0isize,
                    clickCount: 1isize,
                    pressure: 1f32
                ];
                match kind {
                    1 => {
                        let _: bool = objc2::msg_send![&*window, makeFirstResponder: target];
                        let _: () = objc2::msg_send![&*target, mouseDown: event];
                    }
                    6 => {
                        let _: () = objc2::msg_send![&*target, mouseDragged: event];
                    }
                    _ => {
                        let _: () = objc2::msg_send![&*target, mouseUp: event];
                    }
                }
            }
            let _ = tx.send(());
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}

/// The menu item `debug_menu` is to choose, and whether a menu had it.
static MENU_CHOICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static MENU_CHOSEN: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

/// `willOpenMenu:withEvent:` on page views: choose `MENU_CHOICE` and close
/// the menu before it shows (an open menu holds up the main thread).
unsafe extern "C-unwind" fn choose_from_menu(
    _this: &objc2::runtime::AnyObject,
    _cmd: objc2::runtime::Sel,
    menu: &objc2::runtime::AnyObject,
    _event: *mut objc2::runtime::AnyObject,
) {
    use objc2::runtime::AnyObject;
    let Some(choice) = MENU_CHOICE.lock().unwrap().take() else {
        return;
    };
    unsafe {
        let count: isize = objc2::msg_send![menu, numberOfItems];
        let mut found = false;
        for i in 0..count {
            let item: *mut AnyObject = objc2::msg_send![menu, itemAtIndex: i];
            let id: *mut objc2_foundation::NSString = objc2::msg_send![&*item, identifier];
            if id.as_ref().is_some_and(|id| id.to_string() == choice) {
                let _: () = objc2::msg_send![menu, performActionForItemAtIndex: i];
                found = true;
                break;
            }
        }
        *MENU_CHOSEN.lock().unwrap() = Some(found);
        let _: () = objc2::msg_send![menu, removeAllItems];
        let _: () = objc2::msg_send![menu, cancelTrackingWithoutAnimation];
    }
}

/// Right-click at (x, y) in a page view and choose the menu item with
/// WebKit's identifier `item`. `debug_menu_chosen` says whether it was there.
#[tauri::command]
pub async fn debug_menu(
    app: AppHandle,
    label: String,
    x: f64,
    y: f64,
    item: String,
) -> Result<(), String> {
    *MENU_CHOSEN.lock().unwrap() = None;
    *MENU_CHOICE.lock().unwrap() = Some(item);
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    webview
        .with_webview(move |p| unsafe {
            use objc2::runtime::AnyObject;
            use objc2_foundation::NSPoint;
            let view = &*(p.inner() as *const AnyObject);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                type WillOpen = unsafe extern "C-unwind" fn(
                    &AnyObject,
                    objc2::runtime::Sel,
                    &AnyObject,
                    *mut AnyObject,
                );
                objc2::ffi::class_replaceMethod(
                    view.class() as *const _ as *mut objc2::runtime::AnyClass,
                    objc2::sel!(willOpenMenu:withEvent:),
                    std::mem::transmute::<WillOpen, objc2::runtime::Imp>(choose_from_menu),
                    c"v@:@@".as_ptr(),
                );
            });
            let window: *mut AnyObject = objc2::msg_send![view, window];
            let flipped: bool = objc2::msg_send![view, isFlipped];
            let bounds: objc2_foundation::NSRect = objc2::msg_send![view, bounds];
            let local = NSPoint::new(x, if flipped { y } else { bounds.size.height - y });
            let at: NSPoint =
                objc2::msg_send![view, convertPoint: local, toView: std::ptr::null::<AnyObject>()];
            let number: isize = objc2::msg_send![&*window, windowNumber];
            let info: *mut AnyObject = objc2::msg_send![objc2::class!(NSProcessInfo), processInfo];
            let now: f64 = objc2::msg_send![&*info, systemUptime];
            // NSEventTypeRightMouseDown, RightMouseUp
            for (i, kind) in [3usize, 4].into_iter().enumerate() {
                let event: *mut AnyObject = objc2::msg_send![
                    objc2::class!(NSEvent),
                    mouseEventWithType: kind,
                    location: at,
                    modifierFlags: 0usize,
                    timestamp: now + i as f64 * 0.01,
                    windowNumber: number,
                    context: std::ptr::null::<AnyObject>(),
                    eventNumber: 0isize,
                    clickCount: 1isize,
                    pressure: 1f32
                ];
                if kind == 3 {
                    let _: () = objc2::msg_send![view, rightMouseDown: event];
                } else {
                    let _: () = objc2::msg_send![view, rightMouseUp: event];
                }
            }
        })
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn debug_menu_chosen() -> Option<bool> {
    *MENU_CHOSEN.lock().unwrap()
}

/// Whether `label`'s view would take a mouse move at window point
/// (`x`, `y`) from the top left (see `native::guard_mouse_moves`): through
/// the first responder path and through each of its tracking areas, all of
/// which must agree.
#[tauri::command]
pub async fn debug_takes_mouse(
    app: AppHandle,
    label: String,
    x: f64,
    y: f64,
) -> Result<Option<bool>, String> {
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    webview
        .with_webview(move |p| unsafe {
            use objc2::runtime::AnyObject;
            let view = &*(p.inner() as *const AnyObject);
            let window: *mut AnyObject = objc2::msg_send![view, window];
            let content: *mut AnyObject = objc2::msg_send![&*window, contentView];
            let frame: objc2_foundation::NSRect = objc2::msg_send![&*content, frame];
            let number: isize = objc2::msg_send![&*window, windowNumber];
            let event: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSEvent),
                mouseEventWithType: 5usize,
                location: objc2_foundation::NSPoint::new(x, frame.size.height - y),
                modifierFlags: 0usize,
                timestamp: 0f64,
                windowNumber: number,
                context: std::ptr::null::<AnyObject>(),
                eventNumber: 0isize,
                clickCount: 0isize,
                pressure: 0f32
            ];
            let mut takes = vec![crate::native::shows_at(view, &*event)];
            let areas: *mut AnyObject = objc2::msg_send![view, trackingAreas];
            let count: usize = objc2::msg_send![&*areas, count];
            for i in 0..count {
                let area: *mut AnyObject = objc2::msg_send![&*areas, objectAtIndex: i];
                let owner: *mut AnyObject = objc2::msg_send![&*area, owner];
                if !std::ptr::eq(owner, view) {
                    takes.push(crate::native::observer_shows_at(&*owner, &*event));
                }
            }
            // Only the view itself, or no tracking areas: not what's tested.
            let answer = if takes.len() < 2 || takes.iter().any(|&t| t != takes[0]) {
                None
            } else {
                Some(takes[0])
            };
            let _ = tx.send(answer);
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}

/// Send each of `label`'s tracking observers `selector` (`mouseMoved:`,
/// `mouseEntered:` or `mouseExited:`) with an event of `kind` (5 moved,
/// 8 entered, 9 exited) at (`x`, `y`): the Objective-C exceptions raised,
/// as text, whether the guards in `native` stopped them or not.
#[tauri::command]
pub async fn debug_observer_event(
    app: AppHandle,
    label: String,
    selector: String,
    kind: usize,
    x: f64,
    y: f64,
) -> Result<Vec<String>, String> {
    let webview = app
        .get_webview(&label)
        .ok_or_else(|| format!("no webview {label}"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    webview
        .with_webview(move |p| unsafe {
            use objc2::runtime::AnyObject;
            let view = &*(p.inner() as *const AnyObject);
            let window: *mut AnyObject = objc2::msg_send![view, window];
            let content: *mut AnyObject = objc2::msg_send![&*window, contentView];
            let frame: objc2_foundation::NSRect = objc2::msg_send![&*content, frame];
            let number: isize = objc2::msg_send![&*window, windowNumber];
            let location = objc2_foundation::NSPoint::new(x, frame.size.height - y);
            let null = std::ptr::null::<AnyObject>();
            let event: *mut AnyObject = if kind == 5 {
                objc2::msg_send![
                    objc2::class!(NSEvent),
                    mouseEventWithType: kind,
                    location: location,
                    modifierFlags: 0usize,
                    timestamp: 0f64,
                    windowNumber: number,
                    context: null,
                    eventNumber: 0isize,
                    clickCount: 0isize,
                    pressure: 0f32
                ]
            } else {
                objc2::msg_send![
                    objc2::class!(NSEvent),
                    enterExitEventWithType: kind,
                    location: location,
                    modifierFlags: 0usize,
                    timestamp: 0f64,
                    windowNumber: number,
                    context: null,
                    eventNumber: 0isize,
                    trackingNumber: 0isize,
                    userData: std::ptr::null_mut::<std::ffi::c_void>()
                ]
            };
            let selector = objc2::runtime::Sel::register(
                &std::ffi::CString::new(selector).unwrap_or_default(),
            );
            let mut raised = Vec::new();
            let stopped = || crate::native::RAISED.load(std::sync::atomic::Ordering::Relaxed);
            let before = stopped();
            let areas: *mut AnyObject = objc2::msg_send![view, trackingAreas];
            let count: usize = objc2::msg_send![&*areas, count];
            for i in 0..count {
                let area: *mut AnyObject = objc2::msg_send![&*areas, objectAtIndex: i];
                let owner: *mut AnyObject = objc2::msg_send![&*area, owner];
                if std::ptr::eq(owner, view) {
                    continue;
                }
                let owner = &*owner;
                let send = std::panic::AssertUnwindSafe(|| {
                    let _: () =
                        objc2::msg_send![owner, performSelector: selector, withObject: &*event];
                });
                if let Err(exception) = objc2::exception::catch(send) {
                    raised.push(format!("{exception:?}"));
                }
            }
            raised.extend((before..stopped()).map(|_| "stopped by a guard".to_string()));
            let _ = tx.send(raised);
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}

/// Whether WebKit's Screen Time observer stops through the guard in
/// `native` (its exceptions can't be triggered on purpose).
#[tauri::command]
pub fn debug_screen_time_guarded() -> bool {
    crate::native::screen_time_guarded()
}

/// Press ⌃ (or ⌘, with `command`) + `key` as the keyboard would: a key-down event posted to the
/// app's queue, so menu shortcuts see it as a key press.
#[tauri::command]
pub async fn debug_ctrl_key(
    app: AppHandle,
    key: String,
    command: Option<bool>,
) -> Result<(), String> {
    let window = app.get_window(MAIN_WINDOW).ok_or("no window")?;
    let ns_window = window.ns_window().map_err(|e| e.to_string())? as usize;
    window
        .run_on_main_thread(move || unsafe {
            use objc2::runtime::AnyObject;
            use objc2_foundation::NSString;
            let ns_window = &*(ns_window as *const AnyObject);
            let number: isize = objc2::msg_send![ns_window, windowNumber];
            let chars = NSString::from_str(&key);
            // ⌃ (NSEventModifierFlagControl) and the control character
            // itself, or ⌘ (with ⇧ for +) and the key.
            let (flags, typed) = match command {
                Some(true) if key == "+" => (1usize << 20 | 1 << 17, key.clone()),
                Some(true) => (1 << 20, key.clone()),
                _ => (1 << 18, ((key.as_bytes()[0] & 0x1f) as char).to_string()),
            };
            let typed = NSString::from_str(&typed);
            let event: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSEvent),
                keyEventWithType: 10usize,
                location: objc2_foundation::NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: 0f64,
                windowNumber: number,
                context: std::ptr::null::<AnyObject>(),
                characters: &*typed,
                charactersIgnoringModifiers: &*chars,
                isARepeat: false,
                keyCode: 3u16
            ];
            let app: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
            let _: () = objc2::msg_send![app, postEvent: event, atStart: false];
        })
        .map_err(|e| e.to_string())
}

/// Answer the JavaScript dialog sheet on the main window: type `text` into
/// a prompt's field (if given), then press OK or Cancel (Allow or Don't
/// Allow on a camera and microphone sheet). Returns the
/// dialog's texts (title, message), or `None` if no dialog is showing.
#[tauri::command]
pub async fn debug_answer_dialog(
    app: AppHandle,
    text: Option<String>,
    ok: bool,
) -> Result<Option<Vec<String>>, String> {
    let window = app.get_window(MAIN_WINDOW).ok_or("no window")?;
    let ns_window = window.ns_window().map_err(|e| e.to_string())? as usize;
    let (tx, rx) = std::sync::mpsc::channel();
    window
        .run_on_main_thread(move || unsafe {
            use objc2::runtime::AnyObject;
            use objc2_foundation::NSString;
            let ns_window = &*(ns_window as *const AnyObject);
            let sheet: *mut AnyObject = objc2::msg_send![ns_window, attachedSheet];
            let Some(sheet) = sheet.as_ref() else {
                let _ = tx.send(None);
                return;
            };
            let mut views = vec![];
            let content: *mut AnyObject = objc2::msg_send![sheet, contentView];
            fn walk(view: &AnyObject, out: &mut Vec<*mut AnyObject>) {
                unsafe {
                    let subviews: *mut AnyObject = objc2::msg_send![view, subviews];
                    let count: usize = objc2::msg_send![&*subviews, count];
                    for i in 0..count {
                        let sub: *mut AnyObject = objc2::msg_send![&*subviews, objectAtIndex: i];
                        out.push(sub);
                        walk(&*sub, out);
                    }
                }
            }
            walk(&*content, &mut views);
            let mut texts = vec![];
            let wanted = if ok {
                ["OK", "Allow"]
            } else {
                ["Cancel", "Don\u{2019}t Allow"]
            };
            let mut button = None;
            for &view in &views {
                let view = &*view;
                let is_button: bool =
                    objc2::msg_send![view, isKindOfClass: objc2::class!(NSButton)];
                let is_field: bool =
                    objc2::msg_send![view, isKindOfClass: objc2::class!(NSTextField)];
                if is_button {
                    let title: *mut NSString = objc2::msg_send![view, title];
                    if wanted.contains(&(*title).to_string().as_str()) {
                        button = Some(view);
                    }
                } else if is_field {
                    let editable: bool = objc2::msg_send![view, isEditable];
                    if editable {
                        if let Some(text) = &text {
                            let _: () =
                                objc2::msg_send![view, setStringValue: &*NSString::from_str(text)];
                        }
                    } else {
                        let value: *mut NSString = objc2::msg_send![view, stringValue];
                        let value = (*value).to_string();
                        if !value.is_empty() {
                            texts.push(value);
                        }
                    }
                }
            }
            if let Some(button) = button {
                let _: () = objc2::msg_send![button, performClick: std::ptr::null::<AnyObject>()];
            }
            let _ = tx.send(Some(texts));
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}

/// Send an action (`copy:`, `paste:`…) to the main window's first responder
/// and up its responder chain, as the Edit menu's items do.
#[tauri::command]
pub async fn debug_send_action(app: AppHandle, action: String) -> Result<bool, String> {
    let window = app.get_window(MAIN_WINDOW).ok_or("no window")?;
    let ns_window = window.ns_window().map_err(|e| e.to_string())? as usize;
    let (tx, rx) = std::sync::mpsc::channel();
    window
        .run_on_main_thread(move || unsafe {
            use objc2::runtime::{AnyObject, Sel};
            let ns_window = &*(ns_window as *const AnyObject);
            let responder: *mut AnyObject = objc2::msg_send![ns_window, firstResponder];
            let action = Sel::register(&std::ffi::CString::new(action).unwrap());
            let sent = responder.as_ref().is_some_and(|responder| {
                objc2::msg_send![responder, tryToPerform: action, with: std::ptr::null::<AnyObject>()]
            });
            let _ = tx.send(sent);
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}
