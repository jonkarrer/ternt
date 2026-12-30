//! Window layout, webviews, and the commands that change tabs and spaces.
//!
//! One window holds a transparent UI webview (the sidebar, full-window, at the
//! bottom) plus native child webviews stacked over the content area: one per
//! loaded web tab, and one shared webview that renders every terminal tab.
//! Rust owns the layout so content never waits on the UI to resize. The data
//! model (spaces, zones, folders, ordering) lives in `model.rs`.
//!
//! Web tabs load lazily: a tab's webview is created the first time it's
//! shown, so restoring a large session costs about as much as one tab, and
//! unloading (closing a favorite or pinned tab) frees the page but keeps it.
//!
//! Locking rule: never hold `Browser::state` across a webview call. Webview
//! calls block on the main thread, and main-thread callbacks (navigation
//! state changes) take the lock, so holding it would deadlock.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, EventTarget, LogicalPosition, LogicalSize, Manager, Rect, Url, Webview,
    WebviewUrl, WebviewWindowBuilder, Window,
    webview::{DownloadEvent, NewWindowFeatures, NewWindowResponse, WebviewBuilder},
    window::WindowBuilder,
};

pub use crate::model::{TabKind, Zone};
use crate::{
    group::{self, Place},
    model::{SPACE_COLORS, Saved, ScreenFrame, Snapshot, State},
    panes::Direction,
    session,
};

pub const MAIN_WINDOW: &str = "main";
pub const UI_WEBVIEW: &str = "ui";
/// The sidebar shown over the page while it's collapsed (`index.html`
/// again, rendering only the sidebar).
pub const PEEK_WEBVIEW: &str = "peek";
pub const TERM_WEBVIEW: &str = "term";

/// Gap between the content card and the window edges, in logical px.
/// Mirrored in `src/theme.css`.
const INSET: f64 = 8.0;
const CONTENT_RADIUS: f64 = 10.0;
const MIN_SIDEBAR_WIDTH: f64 = 180.0;
const MAX_SIDEBAR_WIDTH: f64 = 480.0;

/// WKWebView's default UA omits the Safari version token, which makes some
/// sites (Google, notably) serve degraded pages.
#[cfg(target_os = "macos")]
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

/// Navigation state read from a native webview.
pub struct NativeState {
    pub url: Option<String>,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

#[derive(Default)]
pub struct Browser {
    state: Mutex<State>,
    emit_pending: AtomicBool,
    /// Set while exploring tabs (⌃F).
    explore: Mutex<Option<Explore>>,
    /// Labels of the content views on screen: the active tab's, or its
    /// group's.
    shown: Mutex<Vec<String>>,
}

/// Where explore mode started, to return there on cancel.
struct Explore {
    origin: Option<u32>,
    origin_space: u32,
    /// The sidebar was collapsed and opened for exploring.
    reopened_sidebar: bool,
}

impl Browser {
    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }
}

fn with<T>(app: &AppHandle, f: impl FnOnce(&mut State) -> T) -> T {
    app.state::<Browser>().with(f)
}

fn tab_label(id: u32) -> String {
    format!("tab-{id}")
}

pub fn main_window(app: &AppHandle) -> tauri::Result<Window> {
    app.get_window(MAIN_WINDOW)
        .ok_or(tauri::Error::WindowNotFound)
}

/// The webview that displays a tab: its own for web tabs, the shared
/// terminal webview for terminals.
fn view_for(app: &AppHandle, id: u32) -> Option<Webview> {
    match with(app, |s| s.tab(id).map(|t| t.kind))? {
        TabKind::Web => app.get_webview(&tab_label(id)),
        TabKind::Terminal => app.get_webview(TERM_WEBVIEW),
    }
}

/// The active tab's view, of either kind (for focus).
pub fn active_view(app: &AppHandle) -> Option<Webview> {
    view_for(app, with(app, |s| s.active)?)
}

/// The active tab's webview if it's a loaded web page (for navigation).
pub fn active_webview(app: &AppHandle) -> Option<Webview> {
    app.get_webview(&tab_label(with(app, |s| s.active)?))
}

/// The active space's profile (for its history).
pub fn active_profile(app: &AppHandle) -> Option<String> {
    with(app, |s| s.profile_of(s.active_space).map(String::from))
}

/// The active space's profile and name (Little Ternt windows sign in with
/// it, and "Open in Ternt" moves the page there).
pub fn active_space_profile(app: &AppHandle) -> (Option<String>, String) {
    with(app, |s| {
        let space = s.space(s.active_space);
        (
            space.and_then(|x| x.profile.clone()),
            space.map(|x| x.name.clone()).unwrap_or_default(),
        )
    })
}

/// Set once the saved session is back (or there was none).
static RESTORED: AtomicBool = AtomicBool::new(false);

pub fn mark_restored() {
    RESTORED.store(true, Ordering::Release);
}

/// Block until the session is restored, so a tab opened at launch (a link
/// from another app) lands after it. Gives up after a few seconds.
pub fn wait_until_restored() {
    for _ in 0..100 {
        if RESTORED.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Bring the main window forward (after opening a tab from elsewhere).
pub fn focus_main_window(app: &AppHandle) -> tauri::Result<()> {
    let window = main_window(app)?;
    window.unminimize()?;
    window.set_focus()
}

/// The active web tab's URL; `None` for terminals or no tab.
pub fn active_tab_url(app: &AppHandle) -> Option<String> {
    with(app, |s| {
        let tab = s.tab(s.active?)?;
        (tab.kind == TabKind::Web).then(|| tab.url.clone())
    })
}

pub fn is_terminal_tab(app: &AppHandle, id: u32) -> bool {
    with(app, |s| {
        s.tab(id).is_some_and(|t| t.kind == TabKind::Terminal)
    })
}

/// What the tab context menu needs to know.
pub struct TabMenuInfo {
    pub kind: TabKind,
    pub zone: Zone,
    pub url: String,
    pub folder: Option<u32>,
    /// Folders of the active space: `(id, name)`.
    pub folders: Vec<(u32, String)>,
    /// It's in a group.
    pub split: bool,
    /// It can be shown beside the active tab (joining its group).
    pub can_split: bool,
}

pub fn tab_menu_info(app: &AppHandle, id: u32) -> Option<TabMenuInfo> {
    with(app, |s| {
        let tab = s.tab(id)?;
        Some(TabMenuInfo {
            kind: tab.kind,
            zone: tab.zone,
            url: tab.url.clone(),
            folder: tab.folder,
            folders: s
                .folders
                .iter()
                .filter(|f| f.space == s.active_space)
                .map(|f| (f.id, f.name.clone()))
                .collect(),
            split: s.group_of(id).is_some(),
            can_split: s.active.is_some_and(|active| {
                [Place::Right, Place::Bottom]
                    .into_iter()
                    .any(|place| s.can_place(id, active, place))
            }),
        })
    })
}

/// What the space context menu needs to know.
pub struct SpaceMenuInfo {
    pub color: String,
    pub profile: Option<String>,
    pub deletable: bool,
    /// The profiles it could use.
    pub groups: Vec<crate::model::ProfileGroup>,
}

pub fn space_menu_info(app: &AppHandle, id: u32) -> Option<SpaceMenuInfo> {
    with(app, |s| {
        let space = s.space(id)?;
        Some(SpaceMenuInfo {
            color: space.color.clone(),
            profile: space.profile.clone(),
            deletable: s.spaces.len() > 1,
            groups: s.profile_groups(),
        })
    })
}

/// Push the full state to the app webviews. Used directly after user actions
/// so the sidebar reacts in the same frame.
/// The state for the webviews, with where the tabs on screen are.
fn snapshot(app: &AppHandle) -> Snapshot {
    let mut snapshot: Snapshot = with(app, |s| s.snapshot());
    snapshot.screen = screen_frames(app)
        .unwrap_or_default()
        .into_iter()
        .map(|(tab, (x, y, width, height))| ScreenFrame {
            tab,
            x,
            y,
            width,
            height,
        })
        .collect();
    snapshot
}

/// Benchmarks: build and serialize the state `n` times, as an emit does.
/// Returns (ms per build, ms per serialization, bytes).
#[cfg(debug_assertions)]
pub fn bench_snapshot(app: &AppHandle, n: u32) -> (f64, f64, usize) {
    let (mut build, mut ser, mut bytes) = (0.0, 0.0, 0);
    for _ in 0..n {
        let t = std::time::Instant::now();
        let s = snapshot(app);
        build += t.elapsed().as_secs_f64();
        let t = std::time::Instant::now();
        bytes = serde_json::to_vec(&s).map(|v| v.len()).unwrap_or(0);
        ser += t.elapsed().as_secs_f64();
    }
    (build * 1000.0 / n as f64, ser * 1000.0 / n as f64, bytes)
}

/// Set while a batch of changes runs (see `clear_today`): one emit at the end
/// instead of one full state per change.
static EMITS_HELD: AtomicBool = AtomicBool::new(false);

fn emit_state(app: &AppHandle) {
    if EMITS_HELD.load(Ordering::Acquire) {
        return;
    }
    // Serialized once for all the webviews that show it.
    let Ok(snapshot) = serde_json::value::to_raw_value(&snapshot(app)) else {
        return;
    };
    for label in [
        UI_WEBVIEW,
        PEEK_WEBVIEW,
        TERM_WEBVIEW,
        crate::settings::SETTINGS_WINDOW,
    ] {
        let _ = app.emit_to(EventTarget::webview(label), "browser:state", &snapshot);
    }
    session::schedule_save(app);
}

/// Coalesce bursts of page-driven changes (a navigation fires URL, title,
/// loading and history updates back to back) into one emit per frame.
fn schedule_emit(app: &AppHandle) {
    if app
        .state::<Browser>()
        .emit_pending
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(16));
        app.state::<Browser>()
            .emit_pending
            .store(false, Ordering::Release);
        emit_state(&app);
    });
}

/// Called on the main thread whenever a tab's native navigation state changes.
pub fn on_native_change(app: &AppHandle, id: u32, native: NativeState) {
    let changed = with(app, |s| {
        let profile = s.profile_for(s.tab(id)?);
        let tab = s.tab_mut(id)?;
        let (was_loading, old_url) = (tab.loading, tab.url.clone());
        if let Some(url) = native.url {
            tab.url = url;
        }
        // Another site's icon would be wrong until the new page's is read.
        if origin(&tab.url) != origin(&old_url) {
            tab.favicon = None;
        }
        tab.title = native.title;
        tab.loading = native.loading;
        tab.set_page_back(native.can_go_back);
        tab.can_go_forward = native.can_go_forward;
        // A finished load is a visit (history ignores repeats of the same URL).
        let visit = (!tab.loading).then(|| (tab.url.clone(), tab.title.clone()));
        // A page that finished loading (or a single-page app that moved on)
        // may name a new icon.
        let read_icon = !tab.loading && (was_loading || tab.url != old_url);
        Some((profile, visit, read_icon))
    });
    let Some((profile, visit, read_icon)) = changed else {
        return;
    };
    if let Some((url, title)) = visit {
        crate::history::record(app, id, profile.as_deref(), &url, &title);
    }
    if read_icon {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { read_favicon(&app, id).await });
    }
    schedule_emit(app);
}

fn origin(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// Read the icon a tab's page names into the tab.
async fn read_favicon(app: &AppHandle, id: u32) {
    let Some(url) = with(app, |s| s.tab(id).map(|t| t.url.clone())) else {
        return;
    };
    let Some(links) = page_icon_links(app, id).await else {
        return;
    };
    let icon = crate::icons::favicon_from_links(&links);
    let changed = with(app, |s| {
        let tab = s
            .tab_mut(id)
            .filter(|t| t.url == url && t.favicon != icon)?;
        tab.favicon = icon;
        Some(())
    });
    if changed.is_some() {
        schedule_emit(app);
    }
}

/// Left edge of the content pane, in logical px (overlays center on it).
pub fn content_left(app: &AppHandle) -> f64 {
    with(app, |s| s.effective_sidebar_width()).max(INSET)
}

fn content_bounds(app: &AppHandle) -> tauri::Result<Rect> {
    let window = main_window(app)?;
    let size = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);
    let left = content_left(app);
    Ok(Rect {
        position: LogicalPosition::new(left, INSET).into(),
        size: LogicalSize::new(
            (size.width - left - INSET).max(0.0),
            (size.height - INSET * 2.0).max(0.0),
        )
        .into(),
    })
}

/// Logical `(x, y, width, height)` of a rect.
fn frame_of(rect: Rect) -> group::Frame {
    let (p, z) = (
        rect.position.to_logical::<f64>(1.0),
        rect.size.to_logical::<f64>(1.0),
    );
    (p.x, p.y, z.width, z.height)
}

fn rect_of((x, y, width, height): group::Frame) -> Rect {
    Rect {
        position: LogicalPosition::new(x, y).into(),
        size: LogicalSize::new(width, height).into(),
    }
}

/// The tabs on screen and their frames: the shown group's panes (an
/// inset apart), else the active tab in the whole content area.
fn screen_frames(app: &AppHandle) -> tauri::Result<Vec<(u32, group::Frame)>> {
    let area = frame_of(content_bounds(app)?);
    Ok(with(app, |s| match s.shown_group() {
        Some(group) => group.frames(area, INSET),
        None => s.active.map(|id| (id, area)).into_iter().collect(),
    }))
}

/// The terminal view's frame: around the terminals on screen (it draws
/// each in its pane), else the whole content area.
fn terminal_frame(app: &AppHandle, frames: &[(u32, group::Frame)]) -> tauri::Result<group::Frame> {
    let terminals: Vec<group::Frame> = frames
        .iter()
        .filter(|(id, _)| is_terminal_tab(app, *id))
        .map(|&(_, f)| f)
        .collect();
    if terminals.is_empty() {
        return Ok(frame_of(content_bounds(app)?));
    }
    let left = terminals.iter().map(|f| f.0).fold(f64::MAX, f64::min);
    let top = terminals.iter().map(|f| f.1).fold(f64::MAX, f64::min);
    let right = terminals.iter().map(|f| f.0 + f.2).fold(f64::MIN, f64::max);
    let bottom = terminals.iter().map(|f| f.1 + f.3).fold(f64::MIN, f64::max);
    Ok((left, top, right - left, bottom - top))
}

/// Put a content view at `frame` (`whole`: the full content area, which
/// AppKit resizes with the window; a pane scales with it until the next
/// exact layout).
fn place(webview: &Webview, frame: group::Frame, whole: bool) -> tauri::Result<()> {
    webview.set_bounds(rect_of(frame))?;
    #[cfg(target_os = "macos")]
    crate::native::set_pane(webview, whole);
    #[cfg(not(target_os = "macos"))]
    let _ = whole;
    Ok(())
}

/// Apply the current layout to every content view (hidden ones too, so
/// switching tabs never shows a stale size): the tabs on screen in their
/// frames, everything else in the whole content area.
fn layout_tabs(app: &AppHandle) -> tauri::Result<()> {
    layout_views(app, true)
}

/// While a divider or the sidebar edge is dragged: the views on screen now,
/// the hidden ones once the drag pauses (each placement is a trip to the
/// main thread, and there can be dozens of loaded tabs).
fn layout_while_dragging(app: &AppHandle) -> tauri::Result<()> {
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    layout_views(app, false)?;
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        if GENERATION.load(Ordering::Acquire) == generation {
            let _ = layout_tabs(&app);
        }
    });
    Ok(())
}

fn layout_views(app: &AppHandle, hidden_too: bool) -> tauri::Result<()> {
    let frames = screen_frames(app)?;
    let whole = frame_of(content_bounds(app)?);
    let grouped = frames.len() > 1;
    let ids = if hidden_too {
        with(app, |s| s.tabs.iter().map(|t| t.id).collect::<Vec<_>>())
    } else {
        frames.iter().map(|&(id, _)| id).collect()
    };
    for id in ids {
        if let Some(webview) = app.get_webview(&tab_label(id)) {
            let frame = frames.iter().find(|(t, _)| *t == id).map_or(whole, |f| f.1);
            place(&webview, frame, !grouped)?;
        }
    }
    if let Some(webview) = app.get_webview(TERM_WEBVIEW) {
        let frame = terminal_frame(app, &frames)?;
        place(&webview, frame, frame == whole)?;
    }
    if exploring(app) {
        update_dim(app)?;
    }
    Ok(())
}

pub fn create_main_window(app: &AppHandle) -> tauri::Result<()> {
    let builder = WindowBuilder::new(app, MAIN_WINDOW)
        .title("Ternt")
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 400.0);

    #[cfg(target_os = "macos")]
    let builder = {
        use tauri::window::{Effect, EffectState, EffectsBuilder};
        builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .transparent(true)
            .effects(
                EffectsBuilder::new()
                    .effect(Effect::Sidebar)
                    .state(EffectState::FollowsWindowActiveState)
                    .build(),
            )
    };

    let window = builder.build()?;
    let size = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);

    let ui =
        WebviewBuilder::new(UI_WEBVIEW, WebviewUrl::App("index.html".into())).transparent(true);
    #[cfg(not(target_os = "macos"))]
    let ui = ui.auto_resize();
    let _ui = window.add_child(ui, LogicalPosition::new(0.0, 0.0), size)?;

    #[cfg(target_os = "macos")]
    {
        crate::native::track_window_size(&_ui);
        crate::native::guard_mouse_moves(&_ui);
        crate::native::guard_screen_time();
    }

    crate::palette::create(&window)?;

    // Made up front (hidden), so the sidebar peeks out without a load.
    let peek = WebviewBuilder::new(PEEK_WEBVIEW, WebviewUrl::App("index.html".into()))
        .transparent(true)
        .focused(false);
    let peek = window.add_child(
        peek,
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(0.0, 0.0),
    )?;
    peek.hide()?;
    #[cfg(target_os = "macos")]
    crate::native::track_window_height(&peek);

    // macOS resizes content webviews natively (see `native::style_content`),
    // which keeps a group's panes about right while the window resizes;
    // lay them out exactly after each step.
    {
        let app = app.clone();
        window.on_window_event(move |event| match event {
            tauri::WindowEvent::Resized(_)
                if cfg!(not(target_os = "macos")) || with(&app, |s| s.shown_group().is_some()) =>
            {
                let app = app.clone();
                std::thread::spawn(move || {
                    let _ = layout_tabs(&app);
                    emit_state(&app);
                });
            }
            tauri::WindowEvent::Focused(true) => crate::updater::on_focus(&app),
            _ => {}
        });
    }
    #[cfg(target_os = "macos")]
    crate::native::watch_focus(&window, app.clone());

    Ok(())
}

/// Handle `window.open()` / `target=_blank`. Scripted popups that ask for a
/// size (OAuth sign-in, payment flows) get a real window that shares the
/// opener's configuration, so `window.opener` messaging works. Everything
/// else opens as a tab; from a tab (`opener`), Back returns to it. (On macOS
/// a tab's own new windows mostly don't come here: see `adopt_new_window`.)
pub fn on_new_window(
    app: &AppHandle,
    url: Url,
    features: NewWindowFeatures,
    label: &str,
) -> NewWindowResponse<tauri::Wry> {
    let opener = label.strip_prefix("tab-").and_then(|id| id.parse().ok());
    if !is_web_link(&url) {
        open_in_other_app(app, label, &url);
        return NewWindowResponse::Deny;
    }
    if !page_may_open(label, &url) {
        return NewWindowResponse::Deny;
    }
    if features.size().is_some() {
        match open_popup(app, &url, features) {
            Ok(window) => return NewWindowResponse::Create { window },
            Err(err) => eprintln!("failed to open popup for {url}: {err}"),
        }
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = open_tab_from(&app, url, opener);
    });
    NewWindowResponse::Deny
}

/// A page closed itself (`window.close()`; WebKit allows it only for pages
/// opened by script): its popup window, Little Ternt window or tab goes.
/// Must not be called from the main thread.
pub fn on_page_closed(app: &AppHandle, label: &str) {
    if let Some(id) = label.strip_prefix("tab-").and_then(|id| id.parse().ok()) {
        // Only a tab a link opened, as a browser would.
        if with(app, |s| s.tab(id).and_then(|t| t.opener)).is_some() {
            let _ = close_tab_by_id(app, id);
        }
    } else if label.starts_with(crate::little::PREFIX) {
        crate::little::close_page(app, label);
    } else if let Some(window) = app.get_window(label) {
        let _ = window.close();
    }
}

/// Whether a page can show `url` (rather than another app: mailto:, tel:,
/// zoommtg:, slack:…). Ternt's own pages (the welcome page) count.
fn is_web_link(url: &Url) -> bool {
    matches!(
        url.scheme(),
        "http" | "https" | "about" | "data" | "blob" | "file" | "javascript"
    ) || url.scheme() == crate::welcome::SCHEME
}

/// Whether a page may have Ternt open `url` in a new tab or window
/// (`window.open()`, `target=_blank`, a ⌘-click), given the scheme of the
/// page asking. Narrower than `is_web_link`: Ternt loads the new tab itself,
/// which skips WebKit's own refusal to let a web page reach `file:`,
/// `javascript:` and `data:` at the top level. A local file may still open
/// another (docs on disk).
fn may_open(from: Option<&str>, url: &Url) -> bool {
    match url.scheme() {
        "http" | "https" | "blob" => true,
        "about" => url.path() == "blank",
        "file" => from == Some("file"),
        scheme => scheme == crate::welcome::SCHEME,
    }
}

/// `may_open` for the page in view `label`. On the main thread.
fn page_may_open(label: &str, url: &Url) -> bool {
    #[cfg(target_os = "macos")]
    let from = crate::native::page_url(label);
    #[cfg(not(target_os = "macos"))]
    let from: Option<Url> = None;
    may_open(from.as_ref().map(|u| u.scheme()), url)
}

/// A page in view `label` follows a link for another app (Mail for mailto:,
/// Zoom for zoommtg:…). WebKit alone would drop it (a dead click); it goes
/// to macOS once you allow it (`native::ask_other_app`). On the main thread.
fn open_in_other_app(app: &AppHandle, label: &str, url: &Url) {
    #[cfg(all(debug_assertions, target_os = "macos"))]
    if crate::debug::testing() {
        return crate::debug::record_other_app_link(url);
    }
    #[cfg(target_os = "macos")]
    crate::native::ask_other_app(app, label, url.clone());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = label;
        launch_other_app(app, url);
    }
}

/// Hand `url` to macOS, for whichever app opens its kind of link.
pub fn launch_other_app(app: &AppHandle, url: &Url) {
    use tauri_plugin_opener::OpenerExt;
    if let Err(err) = app.opener().open_url(url.as_str(), None::<&str>) {
        eprintln!("no app opens {url}: {err}");
    }
}

/// Navigation hook for every page view (tabs, popups, Little Ternt).
pub fn on_navigation(app: &AppHandle, label: &str, url: &Url) -> bool {
    if is_web_link(url) {
        return true;
    }
    open_in_other_app(app, label, url);
    false
}

/// Download hook for every page view: files go to ~/Downloads (named as the
/// site suggests, numbered rather than overwriting), listed in the sidebar's
/// Downloads box (src/downloads.rs). Without it WebKit cancels downloads:
/// another dead click.
pub fn on_download(webview: &Webview, event: DownloadEvent<'_>) -> bool {
    match event {
        DownloadEvent::Requested { url, destination } => {
            #[cfg(all(debug_assertions, target_os = "macos"))]
            crate::debug::redirect_download(destination);
            crate::downloads::started(webview, &url, destination);
        }
        DownloadEvent::Finished { url, success, .. } => {
            crate::downloads::finished(webview.app_handle(), &url, success);
        }
        _ => {}
    }
    true
}

fn open_popup(
    app: &AppHandle,
    url: &Url,
    features: NewWindowFeatures,
) -> tauri::Result<tauri::WebviewWindow> {
    static NEXT_POPUP: AtomicU32 = AtomicU32::new(1);
    let label = format!("popup-{}", NEXT_POPUP.fetch_add(1, Ordering::Relaxed));
    let popup_app = app.clone();
    let nav_app = app.clone();
    let (nav_label, popup_label) = (label.clone(), label.clone());
    let builder = WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::External("about:blank".parse().unwrap()),
    )
    .window_features(features)
    .on_navigation(move |url| on_navigation(&nav_app, &nav_label, url))
    .on_download(|webview, event| on_download(&webview, event))
    .devtools(true)
    .title(url.host_str().unwrap_or("Ternt"))
    .on_document_title_changed(|window, title| {
        let _ = window.set_title(&title);
    })
    .on_new_window(move |url, features| on_new_window(&popup_app, url, features, &popup_label));
    #[cfg(target_os = "macos")]
    let builder = builder.user_agent(USER_AGENT);
    let window = builder.build()?;
    #[cfg(target_os = "macos")]
    window.with_webview(crate::native::prepare_page(app, window.label()))?;
    Ok(window)
}

// --- Profiles (separate cookie jars per space) ----------------------------

/// A random 128-bit store id, as hex.
fn new_profile_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    (0..2u64)
        .map(|i| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(i);
            hasher.write_u128(nanos);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

pub fn profile_bytes(hex: &str) -> Option<[u8; 16]> {
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Profiles being deleted, kept on disk until WebKit has let go of each:
/// one that couldn't be removed this run is removed at the next launch
/// (`finish_removing_profiles`), rather than leaving its cookies and
/// sign-ins on disk with no space to show for them.
fn edit_removals(app: &AppHandle, change: impl FnOnce(&mut Vec<String>)) -> Vec<String> {
    static EDITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _editing = EDITING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = crate::session::data_dir(app).map(|d| d.join("profiles-to-remove.json"))
    else {
        return Vec::new();
    };
    let mut list: Vec<String> = match crate::persist::load(&path) {
        crate::persist::Loaded::Read(list) => list,
        _ => Vec::new(),
    };
    let before = list.clone();
    change(&mut list);
    if list != before {
        let result = serde_json::to_vec(&list)
            .map_err(std::io::Error::from)
            .and_then(|data| crate::persist::write(&path, &data, false));
        if let Err(err) = result {
            eprintln!("failed to note the profiles to remove: {err}");
        }
    }
    list
}

/// Try to delete a profile's store now. Returns whether it's gone.
fn remove_store(app: &AppHandle, profile: &str) -> bool {
    let Some(bytes) = profile_bytes(profile) else {
        return true;
    };
    match tauri::async_runtime::block_on(app.remove_data_store(bytes)) {
        Ok(()) => true,
        // Not there (never used, or removed already) is gone too.
        Err(_) => tauri::async_runtime::block_on(app.fetch_data_store_identifiers())
            .is_ok_and(|stores| !stores.contains(&bytes)),
    }
}

/// Delete a profile's cookies and storage. WebKit refuses while a webview
/// still uses the store: callers close their tabs first, the Little Ternt
/// windows on it close here, and a popup still open on it is waited for.
fn remove_profile(app: &AppHandle, profile: String) {
    crate::history::clear(app, Some(&profile));
    crate::little::close_with_profile(app, &profile);
    edit_removals(app, |list| {
        if !list.contains(&profile) {
            list.push(profile.clone());
        }
    });
    let app = app.clone();
    std::thread::spawn(move || {
        // Let the webview closes queued before this land first; then give
        // whatever else holds the store time to close.
        for wait in [250, 1_000, 5_000, 30_000, 120_000] {
            std::thread::sleep(Duration::from_millis(wait));
            if remove_store(&app, &profile) {
                edit_removals(&app, |list| list.retain(|p| *p != profile));
                return;
            }
        }
        eprintln!("profile {profile} is still in use: it will be removed at the next launch");
    });
}

/// Delete the profiles an earlier run couldn't (see `remove_profile`). Must
/// not be called from the main thread.
pub fn finish_removing_profiles(app: &AppHandle) {
    for profile in edit_removals(app, |_| {}) {
        // Never one a space uses.
        if with(app, |s| s.profile_in_use(&profile)) || remove_store(app, &profile) {
            edit_removals(app, |list| list.retain(|p| *p != profile));
        }
    }
}

// --- Tabs -------------------------------------------------------------------

/// A web page's view, as tabs and Little Ternt windows make it: inspectable,
/// links and downloads handled here, popups opened, signed in with
/// `profile`.
pub fn page_builder(
    app: &AppHandle,
    label: String,
    url: Url,
    profile: Option<&str>,
) -> WebviewBuilder<tauri::Wry> {
    let popup_app = app.clone();
    let nav_app = app.clone();
    let (nav_label, popup_label) = (label.clone(), label.clone());
    let builder = WebviewBuilder::new(label, WebviewUrl::External(url))
        .zoom_hotkeys_enabled(true)
        // Web pages can be inspected in every build (⌥⌘I, Inspect Element).
        .devtools(true)
        .on_navigation(move |url| on_navigation(&nav_app, &nav_label, url))
        .on_download(|webview, event| on_download(&webview, event))
        .on_new_window(move |url, features| on_new_window(&popup_app, url, features, &popup_label));
    #[cfg(target_os = "macos")]
    let builder = {
        let builder = builder.user_agent(USER_AGENT);
        match profile.and_then(profile_bytes) {
            Some(store) => builder.data_store_identifier(store),
            None => builder,
        }
    };
    #[cfg(not(target_os = "macos"))]
    let _ = profile;
    builder
}

/// Create the webview for a web tab at its current URL. Must not be called
/// from the main thread (it blocks on it), unless it's on it.
fn load_tab(app: &AppHandle, id: u32) -> tauri::Result<Webview> {
    load_tab_with(app, id, None)
}

/// `load_tab`, or with WebKit's `configuration` for a view a page opened,
/// left blank for WebKit to load the page's request in.
fn load_tab_with(
    app: &AppHandle,
    id: u32,
    #[cfg(target_os = "macos")] configuration: Option<
        objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>,
    >,
    #[cfg(not(target_os = "macos"))] configuration: Option<()>,
) -> tauri::Result<Webview> {
    let (url, profile) = with(app, |s| {
        let tab = s.tab(id)?;
        Some((tab.url.clone(), s.profile_for(tab)))
    })
    .unwrap_or_default();
    let url = match configuration {
        Some(_) => "about:blank".parse().unwrap(),
        None => Url::parse(&url).unwrap_or_else(|_| "about:blank".parse().unwrap()),
    };

    let builder = page_builder(app, tab_label(id), url, profile.as_deref());
    #[cfg(target_os = "macos")]
    let builder = match configuration {
        Some(configuration) => builder.with_webview_configuration(configuration),
        None => builder,
    };

    // macOS reads navigation state via KVO (see `native::observe`); elsewhere
    // fall back to load/title callbacks.
    #[cfg(not(target_os = "macos"))]
    let builder = builder
        .on_page_load(move |webview, payload| {
            let loading = matches!(payload.event(), tauri::webview::PageLoadEvent::Started);
            let url = payload.url().to_string();
            let app = webview.app_handle();
            let updated = with(app, |s| {
                s.tab_mut(id).map(|t| {
                    t.url = url;
                    t.loading = loading;
                })
            });
            if updated.is_some() {
                schedule_emit(app);
            }
        })
        .on_document_title_changed(move |webview, title| {
            let app = webview.app_handle();
            if with(app, |s| s.tab_mut(id).map(|t| t.title = title)).is_some() {
                schedule_emit(app);
            }
        });

    let bounds = content_bounds(app)?;
    let webview = main_window(app)?.add_child(builder, bounds.position, bounds.size)?;
    #[cfg(target_os = "macos")]
    webview.with_webview(crate::native::prepare_page(app, &tab_label(id)))?;
    with(app, |s| {
        if let Some(tab) = s.tab_mut(id) {
            tab.loaded = true;
            tab.loading = true;
        }
    });

    #[cfg(target_os = "macos")]
    {
        crate::native::style_content(&webview, CONTENT_RADIUS, true);
        crate::native::observe(&webview, id, app.clone());
    }
    Ok(webview)
}

fn close_webview(app: &AppHandle, id: u32) -> tauri::Result<()> {
    if let Some(webview) = app.get_webview(&tab_label(id)) {
        #[cfg(target_os = "macos")]
        {
            crate::native::unobserve(&webview, id);
            crate::native::page_closing(&webview);
        }
        webview.close()?;
    }
    crate::history::forget_tab(app, id);
    Ok(())
}

/// Loaded web tabs that aren't on screen (candidates for unloading).
pub fn background_pages(app: &AppHandle) -> Vec<u32> {
    let shown = app.state::<Browser>().shown.lock().unwrap().clone();
    with(app, |s| {
        s.tabs
            .iter()
            .filter(|t| t.kind == TabKind::Web && t.loaded && Some(t.id) != s.active)
            .filter(|t| !shown.contains(&tab_label(t.id)))
            .map(|t| t.id)
            .collect()
    })
}

/// Whether tab `id`'s page is playing audio or using the camera or
/// microphone (so it shouldn't be unloaded).
pub fn page_in_use(app: &AppHandle, id: u32) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(webview) = app.get_webview(&tab_label(id)) {
        return crate::native::page_in_use(&webview);
    }
    let _ = (app, id);
    false
}

/// Unload background tab `id` (see `unload`), unless it came on screen
/// meanwhile. Returns whether it did; the caller emits the state.
pub fn unload_background_tab(app: &AppHandle, id: u32) -> tauri::Result<bool> {
    if !background_pages(app).contains(&id) {
        return Ok(false);
    }
    unload_tab(app, id)?;
    Ok(true)
}

/// Tell the webviews the state changed.
pub fn state_changed(app: &AppHandle) {
    emit_state(app);
}

/// Destroy a web tab's webview but keep the tab (it reloads when shown).
fn unload_tab(app: &AppHandle, id: u32) -> tauri::Result<()> {
    close_webview(app, id)?;
    with(app, |s| {
        if let Some(tab) = s.tab_mut(id) {
            tab.loaded = false;
            tab.loading = false;
        }
    });
    Ok(())
}

/// Open a web tab at the top of Today and show it. Must not be called from
/// the main thread (it blocks on it).
pub fn open_tab(app: &AppHandle, url: Url) -> tauri::Result<u32> {
    open_tab_from(app, url, None)
}

/// The view for a new tab that tab `opener`'s page opened without a size
/// (`target=_blank`, `window.open()`), made with WebKit's `configuration`
/// for WebKit to load the request in (see `native::create_web_view`). The
/// page gets a real window: one it can point somewhere after opening it
/// blank, post a form into, or reach through `window.opener`. Opening the
/// URL in a tab of our own lost all three. On the main thread. `None` leaves
/// it to `on_new_window`.
#[cfg(target_os = "macos")]
pub fn adopt_new_window(
    app: &AppHandle,
    opener: u32,
    url: Url,
    configuration: objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>,
) -> Option<Webview> {
    if !page_may_open(&tab_label(opener), &url) {
        return None;
    }
    let id = with(app, |s| {
        let profile = s.profile_for(s.tab(opener)?);
        let id = s.add_tab(TabKind::Web, url.to_string(), String::new());
        // The configuration holds the opener's cookies: only for a tab
        // signed in the same way.
        if s.tab(id).map(|t| s.profile_for(t)) != Some(profile) {
            s.tabs.retain(|t| t.id != id);
            return None;
        }
        let tab = s.tab_mut(id)?;
        tab.opener = Some(opener);
        tab.set_page_back(false);
        Some(id)
    })?;
    match load_tab_with(app, id, Some(configuration)) {
        Ok(view) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = activate(&app, id);
            });
            Some(view)
        }
        Err(err) => {
            eprintln!("failed to open {url} in a new tab: {err}");
            with(app, |s| s.tabs.retain(|t| t.id != id));
            emit_state(app);
            None
        }
    }
}

/// A link ⌘-clicked or middle-clicked in page view `label`: a new tab,
/// loaded behind the one you're on, or shown with `front` (⇧). On the main
/// thread. Returns whether it opened (`false` for a link to another app).
pub fn open_link_in_new_tab(app: &AppHandle, label: Option<&str>, url: Url, front: bool) -> bool {
    if !label.is_some_and(|label| page_may_open(label, &url)) {
        return false;
    }
    let opener = label.and_then(|l| l.strip_prefix("tab-")?.parse().ok());
    let app = app.clone();
    if front {
        std::thread::spawn(move || {
            let _ = open_tab_from(&app, url, opener);
        });
        return true;
    }
    let id = with(&app, |s| {
        let id = s.add_tab(TabKind::Web, url.to_string(), String::new());
        if let Some(tab) = s.tab_mut(id) {
            tab.opener = opener;
            tab.set_page_back(false);
        }
        id
    });
    // Made and hidden in one go on the main thread: it never shows.
    match load_tab(&app, id).and_then(|view| view.hide()) {
        Ok(()) => emit_state(&app),
        Err(err) => {
            eprintln!("failed to open {url} in a new tab: {err}");
            with(&app, |s| s.tabs.retain(|t| t.id != id));
            emit_state(&app);
        }
    }
    true
}

/// Another page's link or form loads in tab `label` (one it opened earlier
/// and named, `target="results"`): show that tab, as a browser brings the
/// window forward. On the main thread.
pub fn on_link_into(app: &AppHandle, label: &str) {
    let Some(id) = label
        .strip_prefix("tab-")
        .and_then(|id| id.parse::<u32>().ok())
    else {
        return;
    };
    if with(app, |s| s.active) == Some(id) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = activate(&app, id);
    });
}

/// A new tab for a link clicked in tab `opener`.
fn open_tab_from(app: &AppHandle, url: Url, opener: Option<u32>) -> tauri::Result<u32> {
    let id = with(app, |s| {
        let id = s.add_tab(TabKind::Web, url.to_string(), String::new());
        if let Some(tab) = s.tab_mut(id) {
            tab.opener = opener;
            tab.set_page_back(false);
        }
        id
    });
    if let Err(err) = activate(app, id) {
        with(app, |s| s.tabs.retain(|t| t.id != id));
        emit_state(app);
        return Err(err);
    }
    Ok(id)
}

/// Must not be called from the main thread (it blocks on it).
pub fn open_terminal(app: &AppHandle) -> tauri::Result<u32> {
    open_terminal_running(app, None)
}

/// A new terminal, optionally running `command` once its shell starts.
/// Must not be called from the main thread.
pub fn open_terminal_running(app: &AppHandle, command: Option<String>) -> tauri::Result<u32> {
    let title = command.clone().unwrap_or_else(|| "Terminal".into());
    let id = with(app, |s| s.add_tab(TabKind::Terminal, String::new(), title));
    if let Some(command) = command {
        crate::pty::queue_startup_input(id, format!("{command}\n"));
    }
    // The terminal webview starts the shell when it first shows the tab.
    activate(app, id)?;
    Ok(id)
}

/// The terminal webview is created on first use: no cost until then.
fn ensure_term_webview(app: &AppHandle) -> tauri::Result<Webview> {
    if let Some(webview) = app.get_webview(TERM_WEBVIEW) {
        return Ok(webview);
    }
    let bounds = content_bounds(app)?;
    let builder = WebviewBuilder::new(TERM_WEBVIEW, WebviewUrl::App("term.html".into()))
        .focused(false)
        // Transparent between a group's terminals (see term.css).
        .transparent(true);
    let webview = main_window(app)?.add_child(builder, bounds.position, bounds.size)?;
    #[cfg(target_os = "macos")]
    {
        crate::native::style_content(&webview, CONTENT_RADIUS, false);
        crate::native::register_terminal_view(&webview);
    }
    Ok(webview)
}

/// The view that shows a tab, created if needed: web tabs load lazily, the
/// terminal view is created on first use.
fn ensure_view(app: &AppHandle, id: u32) -> tauri::Result<Option<Webview>> {
    let Some((kind, loaded)) = with(app, |s| s.tab(id).map(|t| (t.kind, t.loaded))) else {
        return Ok(None);
    };
    Ok(Some(match kind {
        TabKind::Web if !loaded => load_tab(app, id)?,
        TabKind::Web => app
            .get_webview(&tab_label(id))
            .map_or_else(|| load_tab(app, id), Ok)?,
        TabKind::Terminal => ensure_term_webview(app)?,
    }))
}

/// Make `views` the content views on screen, hiding the ones that were.
/// Called after the new ones are shown, so there's no empty frame.
fn set_shown(app: &AppHandle, views: &[&Webview]) -> tauri::Result<()> {
    let labels: Vec<String> = views.iter().map(|v| v.label().to_string()).collect();
    let before = std::mem::replace(
        &mut *app.state::<Browser>().shown.lock().unwrap(),
        labels.clone(),
    );
    let tabs = |labels: &[String]| -> Vec<u32> {
        labels
            .iter()
            .filter_map(|l| l.strip_prefix("tab-")?.parse().ok())
            .collect()
    };
    crate::unload::on_shown(app, &tabs(&before), &tabs(&labels));
    for label in before.iter().filter(|l| !labels.contains(l)) {
        if let Some(webview) = app.get_webview(label) {
            webview.hide()?;
        }
    }
    Ok(())
}

/// Show a tab (with its group, while that's on screen) and focus it.
fn activate(app: &AppHandle, id: u32) -> tauri::Result<()> {
    if ensure_view(app, id)?.is_none() {
        return Ok(());
    }
    with(app, |s| s.focus(id));
    let frames = screen_frames(app)?;
    let grouped = frames.len() > 1;
    let mut views: Vec<Webview> = Vec::new();
    for &(tab, frame) in &frames {
        let Some(view) = ensure_view(app, tab)? else {
            continue;
        };
        if view.label() == TERM_WEBVIEW {
            if !views.iter().any(|v| v.label() == TERM_WEBVIEW) {
                let frame = terminal_frame(app, &frames)?;
                place(&view, frame, !grouped)?;
                views.push(view);
            }
        } else {
            place(&view, frame, !grouped)?;
            views.push(view);
        }
    }

    // Show the new views before hiding the old ones so there's no empty
    // frame. Terminals share a view, so terminal-to-terminal switches hide
    // nothing. In a group the terminal view sits under the pages: it spans
    // the terminals' panes, which can reach around a page.
    for view in &views {
        view.show()?;
        // Dialogs its page asked for while it was in the background.
        #[cfg(target_os = "macos")]
        if view.label() != TERM_WEBVIEW {
            crate::native::page_shown(view);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(term) = views.iter().find(|v| v.label() == TERM_WEBVIEW) {
        for page in views.iter().filter(|v| v.label() != TERM_WEBVIEW) {
            crate::native::place_below(term, page);
        }
    }
    // A view made just now would sit over the peeking sidebar.
    if with(app, |s| s.sidebar_peeking) {
        float_sidebar(app, true)?;
    }
    if exploring(app) {
        // Previewing: the sidebar keeps the keyboard, the dim stays on top.
        update_dim(app)?;
    } else if let Some(view) = view_for(app, id) {
        view.set_focus()?;
    }
    let shown: Vec<&Webview> = views.iter().collect();
    set_shown(app, &shown)?;
    emit_state(app);
    Ok(())
}

/// Show nothing (an empty space): hide the active view.
fn deactivate(app: &AppHandle) -> tauri::Result<()> {
    with(app, |s| s.active.take());
    set_shown(app, &[])?;
    emit_state(app);
    Ok(())
}

/// Show the active tab again after its group changed.
fn refresh_active(app: &AppHandle) -> tauri::Result<()> {
    match with(app, |s| s.active) {
        Some(id) => activate(app, id),
        None => Ok(()),
    }
}

pub fn close_tab_by_id(app: &AppHandle, id: u32) -> tauri::Result<()> {
    // Favorites and pinned tabs unload instead of closing:
    // they stay in the sidebar and reload their URL when next opened.
    let Some((tab, was_active, next, partner_of_active)) = with(app, |s| {
        // In the group on screen, the rest of the group fills its space
        // (with the next of them active).
        let shown = s.shown_group().filter(|g| g.has(id)).cloned();
        let next = shown
            .as_ref()
            .and_then(|g| g.tabs().find(|&t| t != id))
            .or_else(|| s.neighbor(id));
        let partner_of_active = shown.is_some() && s.active != Some(id);
        let keep_shown = shown.as_ref().is_some_and(|g| g.len() > 2);
        s.ungroup_tab(id);
        let tab = s.remove_tab(id)?;
        let was_active = s.active == Some(id);
        if was_active {
            // The rest of the group stays up with `next` active (see
            // `State::focus`).
            s.active = next.filter(|_| keep_shown);
        }
        Some((tab, was_active, next, partner_of_active))
    }) else {
        return Ok(());
    };
    // Another tab of the group on screen closed: the rest fill its space.
    if partner_of_active {
        refresh_active(app)?;
    }

    // `activate` hides the previously active view, but this tab is no longer
    // active, so its view is handled here.
    let next = next.filter(|_| was_active);
    if let Some(next) = next {
        activate(app, next)?;
    }
    match tab.kind {
        TabKind::Web if tab.is_kept() => unload_tab(app, id)?,
        TabKind::Web => close_webview(app, id)?,
        TabKind::Terminal => {
            crate::pty::kill(app, id);
            // The shared terminal view stays up only if a terminal is now showing.
            let showing_terminal = with(app, |s| {
                s.on_screen()
                    .iter()
                    .any(|&t| s.tab(t).is_some_and(|t| t.kind == TabKind::Terminal))
            });
            if let Some(webview) = app.get_webview(TERM_WEBVIEW).filter(|_| !showing_terminal) {
                webview.hide()?;
                app.state::<Browser>()
                    .shown
                    .lock()
                    .unwrap()
                    .retain(|l| l != TERM_WEBVIEW);
            }
        }
    }
    emit_state(app);
    Ok(())
}

/// ⌘W: close the active tab, or the focused pane of a split terminal.
pub fn close_active_tab(app: &AppHandle) -> tauri::Result<()> {
    let Some(id) = with(app, |s| s.active) else {
        return Ok(());
    };
    let pane = with(app, |s| {
        let panes = s.tab(id)?.panes.as_ref()?;
        (panes.len() > 1).then_some(panes.focused)
    });
    match pane {
        Some(pane) => close_pane(app, id, pane),
        None => close_tab_by_id(app, id),
    }
}

/// Close the active space's Today web tabs ("Clear"). Terminals stay:
/// closing one kills its shell, which ⇧⌘T can't bring back.
pub fn clear_today(app: &AppHandle) -> tauri::Result<()> {
    let (mut ids, active) = with(app, |s| {
        let ids: Vec<u32> = s
            .tabs
            .iter()
            .filter(|t| {
                t.zone == Zone::Today && t.space == s.active_space && t.kind == TabKind::Web
            })
            .map(|t| t.id)
            .collect();
        (ids, s.active)
    });
    // Close the active tab last, so focus never lands on (and lazily loads)
    // a tab that is about to close.
    ids.sort_by_key(|&id| Some(id) == active);
    EMITS_HELD.store(true, Ordering::Release);
    let result = ids.into_iter().try_for_each(|id| close_tab_by_id(app, id));
    EMITS_HELD.store(false, Ordering::Release);
    emit_state(app);
    result
}

/// Reopen a closed tab (`None`: the most recent one), in the space it was
/// closed from.
pub fn reopen_closed_tab(app: &AppHandle, id: Option<u32>) -> tauri::Result<()> {
    let Some(closed) = with(app, |s| s.take_closed(id)) else {
        return Ok(());
    };
    let id = match closed.kind {
        TabKind::Web => match Url::parse(&closed.url) {
            Ok(url) => open_tab(app, url)?,
            Err(_) => return Ok(()),
        },
        TabKind::Terminal => open_terminal(app)?,
    };
    if let Some(name) = closed.name {
        with(app, |s| s.rename_tab(id, &name));
        emit_state(app);
    }
    Ok(())
}

pub fn duplicate_tab(app: &AppHandle, id: u32) -> tauri::Result<()> {
    match tab_menu_info(app, id) {
        Some(TabMenuInfo {
            kind: TabKind::Web,
            url,
            ..
        }) => match Url::parse(&url) {
            Ok(url) => open_tab(app, url).map(|_| ()),
            Err(_) => Ok(()),
        },
        Some(TabMenuInfo {
            kind: TabKind::Terminal,
            ..
        }) => open_terminal(app).map(|_| ()),
        None => Ok(()),
    }
}

/// Move a tab into a zone/folder at a position (sidebar drag and drop, and
/// the tab context menu). `index: None` appends; Today prepends instead.
pub fn move_tab_to(
    app: &AppHandle,
    id: u32,
    zone: Zone,
    folder: Option<u32>,
    index: Option<usize>,
) {
    let index = index.unwrap_or(if zone == Zone::Today { 0 } else { usize::MAX });
    let before = with(app, |s| s.on_screen());
    if with(app, |s| s.move_tab(id, zone, folder, index)) {
        // Moving a tab can take it out of the group on screen.
        if with(app, |s| s.on_screen()) != before {
            let _ = refresh_active(app);
        }
        emit_state(app);
    }
}

// --- Groups ---------------------------------------------------------------------

/// Show `other` beside the active tab ("Open in Split View"): to its right,
/// else below it, in its group if it has one.
pub fn split_with(app: &AppHandle, other: u32) -> tauri::Result<()> {
    let placed = with(app, |s| {
        let active = s.active?;
        let placed = [Place::Right, Place::Bottom]
            .into_iter()
            .find_map(|place| s.place_tab(other, active, place));
        // The active tab keeps the keyboard.
        s.focus(active);
        placed
    });
    if placed.is_some() {
        refresh_active(app)?;
    }
    Ok(())
}

/// Open a terminal beside the active tab (⌥⌘\); a plain terminal when it
/// can't join (no tab, or a full group).
pub fn split_with_new_terminal(app: &AppHandle) -> tauri::Result<()> {
    let placed = with(app, |s| {
        let active = s.active?;
        let id = s.add_tab(TabKind::Terminal, String::new(), "Terminal".into());
        let placed = [Place::Right, Place::Bottom]
            .into_iter()
            .find_map(|place| s.place_tab(id, active, place));
        if placed.is_none() {
            // Never shown: it doesn't go through Recently Closed.
            s.tabs.retain(|t| t.id != id);
        }
        placed.map(|_| id)
    });
    match placed {
        // The terminal gets the focus, so you can type right away.
        Some(id) => activate(app, id),
        None => open_terminal(app).map(|_| ()),
    }
}

/// Take a tab out of its group; the group's other tabs fill its space.
pub fn end_split(app: &AppHandle, tab: u32) -> tauri::Result<()> {
    if with(app, |s| s.ungroup_tab(tab)) {
        refresh_active(app)?;
    }
    Ok(())
}

/// End the active tab's group: its tabs stay, each on its own.
pub fn end_group_of_active(app: &AppHandle) -> tauri::Result<()> {
    let ended = with(app, |s| {
        let id = s.group_of(s.active?)?.id;
        s.remove_group(id)
    });
    if ended.is_some() {
        refresh_active(app)?;
    }
    Ok(())
}

/// Drop `tab` (dragged from the sidebar) at a point in the window: beside
/// the tab under it, on the side nearest the point. Returns the tab it
/// would go beside, where, and the half of that tab's frame it would take.
fn group_drop(app: &AppHandle, tab: u32, x: f64, y: f64) -> Option<(u32, Place, group::Frame)> {
    let frames = screen_frames(app).ok()?;
    let &(target, frame) = frames
        .iter()
        .find(|(_, (fx, fy, fw, fh))| x >= *fx && x <= fx + fw && y >= *fy && y <= fy + fh)?;
    let place = group::place_at(frame, (x, y));
    with(app, |s| s.can_place(tab, target, place)).then_some((
        target,
        place,
        group::half(frame, place),
    ))
}

/// Called (on the main thread) when keyboard focus moves into a content
/// view: clicking into another pane of the group on screen makes its tab
/// active. Terminals report through `focus_pane`, which knows which.
pub fn on_view_focused(app: &AppHandle, tab: Option<u32>, terminal: bool) {
    if terminal {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let switched = with(&app, |s| {
            let tab = tab.filter(|&t| s.active != Some(t))?;
            s.shown_group()?.has(tab).then(|| s.focus(tab))
        });
        if switched.is_some() {
            emit_state(&app);
        }
    });
}

/// A terminal pane clicked: its tab becomes active if it's another tab of
/// the group on screen.
fn focus_grouped_terminal(app: &AppHandle, id: u32) -> bool {
    with(app, |s| {
        s.active != Some(id) && s.shown_group().is_some_and(|g| g.has(id)) && s.focus(id).is_some()
    })
}

// --- Terminal panes -----------------------------------------------------------

pub fn has_pane(app: &AppHandle, id: u32, pane: u32) -> bool {
    with(app, |s| {
        s.tab(id)
            .and_then(|t| t.panes.as_ref())
            .is_some_and(|p| p.has(pane))
    })
}

/// Split the active terminal's focused pane (⌘D, ⇧⌘D). The new pane's
/// shell starts in the folder the focused one is in.
pub fn split_pane(app: &AppHandle, direction: Direction) -> tauri::Result<()> {
    let split = with(app, |s| {
        let id = s.active?;
        let panes = s.tab_mut(id)?.panes.as_mut()?;
        let from = panes.focused;
        Some((id, from, panes.split(direction)))
    });
    if let Some((id, from, pane)) = split {
        // Before the state goes out: the terminal view starts the shell.
        crate::pty::start_beside(app, (id, pane), (id, from));
        emit_state(app);
    }
    Ok(())
}

/// Close a pane and its shell; its neighbor takes the room. Closing a
/// tab's last pane closes the tab.
pub fn close_pane(app: &AppHandle, id: u32, pane: u32) -> tauri::Result<()> {
    let closed = with(app, |s| {
        let panes = s.tab_mut(id)?.panes.as_mut()?;
        panes.has(pane).then(|| panes.close(pane))
    });
    match closed {
        Some(true) => {
            crate::pty::kill_pane(app, id, pane);
            emit_state(app);
            Ok(())
        }
        Some(false) => close_tab_by_id(app, id),
        None => Ok(()),
    }
}

/// Focus the active terminal's pane `delta` places away (⌘], ⌘[).
/// Returns whether the active tab is a terminal.
pub fn cycle_pane(app: &AppHandle, delta: isize) -> bool {
    let cycled = with(app, |s| {
        let panes = s.tab_mut(s.active?)?.panes.as_mut()?;
        let before = panes.focused;
        panes.cycle(delta);
        Some(panes.focused != before)
    });
    if cycled == Some(true) {
        emit_state(app);
    }
    cycled.is_some()
}

/// Activate the tab `delta` positions away in the sidebar, wrapping.
pub fn cycle_tab(app: &AppHandle, delta: isize) -> tauri::Result<()> {
    let target = with(app, |s| {
        let order = s.visible_order(s.active_space);
        let len = order.len() as isize;
        let current = s
            .active
            .and_then(|a| order.iter().position(|&t| t == a))
            .map_or(-1, |i| i as isize);
        (len > 0).then(|| order[(current + delta).rem_euclid(len) as usize])
    });
    match target {
        Some(id) => activate(app, id),
        None => Ok(()),
    }
}

/// ⌘1–⌘8 select by sidebar position; ⌘9 always selects the last tab.
pub fn select_tab_number(app: &AppHandle, number: usize) -> tauri::Result<()> {
    let target = with(app, |s| {
        let order = s.visible_order(s.active_space);
        if number == 9 {
            order.last().copied()
        } else {
            order.get(number.checked_sub(1)?).copied()
        }
    });
    match target {
        Some(id) => activate(app, id),
        None => Ok(()),
    }
}

pub fn reload_active(app: &AppHandle) -> tauri::Result<()> {
    match active_webview(app) {
        Some(webview) => webview.reload(),
        None => Ok(()),
    }
}

/// Reload the active page skipping the cache (⇧⌘R).
pub fn hard_reload_active(app: &AppHandle) -> tauri::Result<()> {
    if let Some(webview) = active_webview(app) {
        #[cfg(target_os = "macos")]
        crate::native::reload_from_origin(&webview);
        #[cfg(not(target_os = "macos"))]
        webview.reload()?;
    }
    Ok(())
}

/// Find in the active page (⌘F, ⌘G, ⇧⌘G, ⌘E). A terminal has no find yet.
#[cfg(target_os = "macos")]
pub fn find_active(app: &AppHandle, action: crate::native::Find) -> tauri::Result<()> {
    if let Some(webview) = active_webview(app) {
        crate::native::find(&webview, action);
    }
    Ok(())
}

/// ⌘+, ⌘− and ⌘0: zoom the page in front (a Little Ternt window's, a
/// popup's or the active tab's), and its site from now on; in a terminal,
/// size every terminal's text.
pub fn zoom_active(app: &AppHandle, zoom: crate::prefs::Zoom) -> tauri::Result<()> {
    let popup = || {
        app.webview_windows()
            .into_iter()
            .find(|(label, w)| label.starts_with("popup-") && w.is_focused().unwrap_or(false))
            .and_then(|(label, _)| app.get_webview(&label))
    };
    let page = crate::little::focused_page(app).or_else(popup);
    if page.is_none() && with(app, |s| s.tab(s.active?)?.panes.as_ref().map(|_| ())).is_some() {
        crate::prefs::zoom_terminals(app, zoom);
        return Ok(());
    }
    if let Some(webview) = page.or_else(|| active_webview(app))
        && let Some(host) = webview.url()?.host_str()
    {
        crate::prefs::zoom_page(app, host, zoom);
        #[cfg(target_os = "macos")]
        crate::native::apply_page_zoom(app);
        #[cfg(not(target_os = "macos"))]
        webview.set_zoom(crate::prefs::get(app).zoom_of(host))?;
    }
    Ok(())
}

/// Show or hide the Web Inspector for the active page (⌥⌘I). It opens in
/// its own window: docked, WebKit spreads it across the whole window, over
/// the sidebar.
pub fn toggle_devtools(app: &AppHandle) {
    if let Some(webview) = active_webview(app) {
        if webview.is_devtools_open() {
            webview.close_devtools();
        } else {
            webview.open_devtools();
            #[cfg(target_os = "macos")]
            {
                let app = app.clone();
                crate::native::detach_inspector(&webview, move || {
                    let _ = layout_tabs(&app);
                });
            }
        }
    }
}

pub fn back_active(app: &AppHandle) -> tauri::Result<()> {
    // At the start of its history, a tab opened from a link closes and
    // returns to the tab it came from.
    let to_opener = with(app, |s| {
        let tab = s.tab(s.active?)?;
        let opener = tab.opener.filter(|_| !tab.page_back)?;
        s.tab(opener).map(|_| (tab.id, opener))
    });
    if let Some((id, opener)) = to_opener {
        activate(app, opener)?;
        return close_tab_by_id(app, id);
    }
    let Some(webview) = active_webview(app) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    crate::native::go_back(&webview);
    #[cfg(not(target_os = "macos"))]
    webview.eval("history.back()")?;
    Ok(())
}

pub fn forward_active(app: &AppHandle) -> tauri::Result<()> {
    let Some(webview) = active_webview(app) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    crate::native::go_forward(&webview);
    #[cfg(not(target_os = "macos"))]
    webview.eval("history.forward()")?;
    Ok(())
}

pub fn toggle_sidebar(app: &AppHandle) -> tauri::Result<()> {
    if with(app, |s| std::mem::take(&mut s.sidebar_peeking)) {
        float_sidebar(app, false)?;
    }
    let collapsed = with(app, |s| {
        s.sidebar_collapsed = !s.sidebar_collapsed;
        s.sidebar_collapsed
    });
    layout_tabs(app)?;
    // With the sidebar gone, the traffic lights would sit on top of the page.
    #[cfg(target_os = "macos")]
    crate::native::set_traffic_lights_hidden(&main_window(app)?, collapsed);
    #[cfg(not(target_os = "macos"))]
    let _ = collapsed;
    emit_state(app);
    Ok(())
}

/// Room beside the peeking sidebar for its shadow, in logical px.
const PEEK_SHADOW: f64 = 24.0;

/// Show the collapsed sidebar over the page while the pointer is on it
/// (it reaches the window's left edge), and hide it again.
pub fn set_sidebar_peek(app: &AppHandle, show: bool) -> tauri::Result<()> {
    let changed = with(app, |s| {
        let show = show && s.sidebar_collapsed && cfg!(target_os = "macos");
        (s.sidebar_peeking != show).then(|| {
            s.sidebar_peeking = show;
            show
        })
    });
    match changed {
        // The sidebar renders first, then floats; it sinks before it goes.
        Some(true) => {
            emit_state(app);
            float_sidebar(app, true)
        }
        Some(false) => {
            float_sidebar(app, false)?;
            emit_state(app);
            Ok(())
        }
        None => Ok(()),
    }
}

/// Show the peek view over the content (or hide it), with the window
/// buttons showing while it does. Showing again raises it over views added
/// since.
fn float_sidebar(app: &AppHandle, float: bool) -> tauri::Result<()> {
    let Some(peek) = app.get_webview(PEEK_WEBVIEW) else {
        return Ok(());
    };
    if float {
        let window = main_window(app)?;
        let height = window
            .inner_size()?
            .to_logical::<f64>(window.scale_factor()?)
            .height;
        let width = with(app, |s| s.sidebar_width) + PEEK_SHADOW;
        peek.set_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(width, height).into(),
        })?;
        #[cfg(target_os = "macos")]
        crate::native::bring_to_front(&peek);
        peek.show()?;
    } else {
        peek.hide()?;
    }
    #[cfg(target_os = "macos")]
    crate::native::set_traffic_lights_hidden(&main_window(app)?, !float);
    Ok(())
}

/// The view showing the sidebar: the peek view while it's up.
fn sidebar_view(app: &AppHandle) -> &'static str {
    if with(app, |s| s.sidebar_peeking) {
        PEEK_WEBVIEW
    } else {
        UI_WEBVIEW
    }
}

// --- Spaces -----------------------------------------------------------------

/// Every space's id.
pub fn space_ids(app: &AppHandle) -> Vec<u32> {
    with(app, |s| s.spaces.iter().map(|x| x.id).collect())
}

pub fn switch_space(app: &AppHandle, space: u32) -> tauri::Result<()> {
    if with(app, |s| s.space(space).is_none() || s.active_space == space) {
        return Ok(());
    }
    match with(app, |s| s.switch_space(space)) {
        Some(id) => activate(app, id),
        None => deactivate(app),
    }
}

pub fn cycle_space(app: &AppHandle, delta: isize) -> tauri::Result<()> {
    match with(app, |s| s.space_at_offset(delta)) {
        Some(space) => switch_space(app, space),
        None => Ok(()),
    }
}

/// ⌃1–⌃9 select a space by position.
pub fn select_space_number(app: &AppHandle, number: usize) -> tauri::Result<()> {
    let space = with(app, |s| s.spaces.get(number.checked_sub(1)?).map(|s| s.id));
    match space {
        Some(space) => switch_space(app, space),
        None => Ok(()),
    }
}

pub fn new_space(app: &AppHandle) -> tauri::Result<u32> {
    // Each new space gets its own logins; it can share another's via the
    // space menu.
    let id = with(app, |s| s.add_space(Some(new_profile_id())));
    switch_space(app, id)?;
    emit_state(app);
    Ok(id)
}

pub fn delete_space(app: &AppHandle, id: u32) -> tauri::Result<()> {
    if with(app, |s| s.spaces.len() <= 1 || s.space(id).is_none()) {
        return Ok(());
    }
    // Move off the space first so its views are hidden, not torn down live.
    if with(app, |s| s.active_space == id) {
        let neighbor = with(app, |s| {
            let index = s.spaces.iter().position(|x| x.id == id)?;
            s.spaces
                .get(index + 1)
                .or_else(|| s.spaces.get(index.checked_sub(1)?))
                .map(|x| x.id)
        });
        if let Some(neighbor) = neighbor {
            switch_space(app, neighbor)?;
        }
    }
    let Some((removed, space)) = with(app, |s| s.remove_space(id)) else {
        return Ok(());
    };
    for tab in removed {
        match tab.kind {
            TabKind::Web => close_webview(app, tab.id)?,
            TabKind::Terminal => crate::pty::kill(app, tab.id),
        }
    }
    if let Some(profile) = space
        .profile
        .filter(|p| !with(app, |s| s.profile_in_use(p)))
    {
        remove_profile(app, profile);
    }
    emit_state(app);
    Ok(())
}

pub fn set_space_icon(app: &AppHandle, id: u32, icon: Option<&str>) {
    if with(app, |s| s.set_space_icon(id, icon)) {
        emit_state(app);
    }
}

/// Ask the sidebar to show its icon picker for a space (switching to it,
/// since the picker opens under the space's header).
pub fn request_icon_picker(app: &AppHandle, id: u32) -> tauri::Result<()> {
    if with(app, |s| s.space(id).is_none()) {
        return Ok(());
    }
    if with(app, |s| s.active_space != id) {
        switch_space(app, id)?;
        emit_state(app);
    }
    if let Some(ui) = app.get_webview(sidebar_view(app)) {
        ui.set_focus()?;
    }
    app.emit_to(
        EventTarget::webview(sidebar_view(app)),
        "browser:icon-picker",
        id,
    )
}

pub fn set_space_color(app: &AppHandle, id: u32, color: &str) {
    if !SPACE_COLORS.contains(&color) {
        return;
    }
    if with(app, |s| s.space_mut(id).map(|x| x.color = color.into())).is_some() {
        emit_state(app);
    }
}

/// Which cookie jar a space uses (the space menu's Profile submenu).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProfileChoice {
    /// The default store, shared by every space that picks it.
    Shared,
    /// A fresh, empty store.
    New,
    /// Whatever store another space uses.
    SameAs(u32),
}

impl ProfileChoice {
    /// `shared`, `new` or `space-<id>`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "shared" => Some(Self::Shared),
            "new" => Some(Self::New),
            _ => value.strip_prefix("space-")?.parse().ok().map(Self::SameAs),
        }
    }
}

/// Switch a space's cookie jar and storage. Its loaded tabs (favorites
/// included) reload under the new store; a store no space uses any more is
/// deleted.
pub fn set_space_profile(app: &AppHandle, id: u32, choice: ProfileChoice) -> tauri::Result<()> {
    let Some((old, affected, active)) = with(app, |s| {
        let profile = match choice {
            ProfileChoice::Shared => None,
            ProfileChoice::New => Some(new_profile_id()),
            ProfileChoice::SameAs(other) => s.space(other)?.profile.clone(),
        };
        let (old, affected) = s.set_space_profile(id, profile)?;
        Some((old, affected, s.active))
    }) else {
        return Ok(());
    };
    for tab in &affected {
        unload_tab(app, *tab)?;
    }
    if let Some(active) = active.filter(|a| affected.contains(a)) {
        activate(app, active)?;
    }
    if let Some(old) = old.filter(|p| !with(app, |s| s.profile_in_use(p))) {
        remove_profile(app, old);
    }
    emit_state(app);
    Ok(())
}

/// Ask the sidebar to start inline-renaming a space or folder.
pub fn request_rename(app: &AppHandle, kind: &str, id: u32) -> tauri::Result<()> {
    #[derive(Clone, Serialize)]
    struct Rename<'a> {
        kind: &'a str,
        id: u32,
    }
    if let Some(ui) = app.get_webview(sidebar_view(app)) {
        ui.set_focus()?;
    }
    app.emit_to(
        EventTarget::webview(sidebar_view(app)),
        "browser:rename",
        Rename { kind, id },
    )
}

// --- Folders ----------------------------------------------------------------

pub fn new_folder(app: &AppHandle) -> Option<u32> {
    let id = with(app, |s| s.add_folder(s.active_space, "New Folder".into()))?;
    emit_state(app);
    Some(id)
}

pub fn delete_folder(app: &AppHandle, id: u32) {
    if with(app, |s| s.remove_folder(id)) {
        emit_state(app);
    }
}

// --- Explore mode (⌃F) --------------------------------------------------------
//
// The content dims and the sidebar takes the keyboard: the UI moves a cursor
// over the tabs (no IPC per keypress), previews with Space and opens with
// Enter. Rust owns the mode so focus and the dim stay consistent.

#[derive(Clone, Copy, Debug)]
pub enum ExploreEnd {
    /// Open this tab.
    Open(u32),
    /// Stay on whatever is showing.
    Commit,
    /// Go back to the tab shown when exploring started.
    Cancel,
}

pub fn exploring(app: &AppHandle) -> bool {
    app.state::<Browser>().explore.lock().unwrap().is_some()
}

/// Cover the content area with the dim (or refresh its frame and z-order).
fn update_dim(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(ui) = app.get_webview(UI_WEBVIEW) {
        let bounds = content_bounds(app)?;
        let (position, size) = (
            bounds.position.to_logical::<f64>(1.0),
            bounds.size.to_logical::<f64>(1.0),
        );
        let frame = exploring(app).then_some((position.x, position.y, size.width, size.height));
        crate::native::set_dim(&ui, frame, CONTENT_RADIUS);
    }
    Ok(())
}

fn emit_explore(app: &AppHandle, on: bool) {
    let _ = app.emit_to(EventTarget::webview(UI_WEBVIEW), "browser:explore", on);
}

/// Type `text` into the active terminal's focused pane.
pub fn type_in_terminal(app: &AppHandle, text: &str) -> tauri::Result<()> {
    let target = with(app, |s| {
        let tab = s.tab(s.active?)?;
        Some((tab.id, tab.panes.as_ref()?.focused))
    });
    if let Some((id, pane)) = target
        && let Err(err) = crate::pty::pty_write(app.clone(), id, pane, text.to_string())
    {
        eprintln!("couldn't type in terminal {id}: {err}");
    }
    Ok(())
}

/// ⌃F: start exploring, or (pressed again) stop on what's showing.
pub fn toggle_explore(app: &AppHandle) -> tauri::Result<()> {
    if exploring(app) {
        end_explore(app, ExploreEnd::Commit);
        return Ok(());
    }
    let (origin, origin_space, collapsed) =
        with(app, |s| (s.active, s.active_space, s.sidebar_collapsed));
    *app.state::<Browser>().explore.lock().unwrap() = Some(Explore {
        origin,
        origin_space,
        reopened_sidebar: collapsed,
    });
    if collapsed {
        toggle_sidebar(app)?;
    }
    update_dim(app)?;
    if let Some(ui) = app.get_webview(UI_WEBVIEW) {
        ui.set_focus()?;
    }
    emit_explore(app, true);
    Ok(())
}

/// Leave explore mode. Must not be called from the main thread.
pub fn end_explore(app: &AppHandle, end: ExploreEnd) {
    let Some(explore) = app.state::<Browser>().explore.lock().unwrap().take() else {
        return;
    };
    // The mode is off, so activating focuses the page as usual.
    let result = (|| -> tauri::Result<()> {
        match end {
            ExploreEnd::Open(id) => activate(app, id)?,
            ExploreEnd::Commit => {
                if let Some(view) = active_view(app) {
                    view.set_focus()?;
                }
            }
            ExploreEnd::Cancel => {
                if with(app, |s| s.space(explore.origin_space).is_some()) {
                    with(app, |s| s.active_space = explore.origin_space);
                }
                match explore
                    .origin
                    .filter(|&id| with(app, |s| s.tab(id).is_some()))
                {
                    Some(id) => activate(app, id)?,
                    None => deactivate(app)?,
                }
            }
        }
        update_dim(app)?;
        if explore.reopened_sidebar && !with(app, |s| s.sidebar_collapsed) {
            toggle_sidebar(app)?;
        }
        Ok(())
    })();
    if let Err(err) = result {
        eprintln!("failed to end explore mode: {err}");
    }
    emit_explore(app, false);
}

// --- Session ----------------------------------------------------------------

pub fn session(app: &AppHandle) -> Saved {
    with(app, |s| s.save())
}

/// Recreate a saved session (tabs unloaded), then show the active tab. Must
/// not be called from the main thread.
pub fn restore(app: &AppHandle, saved: Saved) -> tauri::Result<()> {
    let (active, collapsed) = with(app, |s| {
        *s = State::restore(saved);
        s.sidebar_width = s.sidebar_width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        (s.active.take(), s.sidebar_collapsed)
    });
    layout_tabs(app)?;
    #[cfg(target_os = "macos")]
    if collapsed {
        crate::native::set_traffic_lights_hidden(&main_window(app)?, true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = collapsed;
    match active {
        Some(id) => activate(app, id),
        None => {
            emit_state(app);
            Ok(())
        }
    }
}

fn parse_url(url: &str) -> Result<Url, String> {
    Url::parse(url).map_err(|e| format!("invalid url {url:?}: {e}"))
}

// --- Commands ---------------------------------------------------------------
// Async so they run off the main thread (see `open_tab`).

fn err(e: tauri::Error) -> String {
    e.to_string()
}

#[tauri::command]
pub async fn get_state(app: AppHandle) -> Snapshot {
    snapshot(&app)
}

#[tauri::command]
pub async fn new_tab(app: AppHandle, url: String) -> Result<u32, String> {
    open_tab(&app, parse_url(&url)?).map_err(err)
}

#[tauri::command]
/// `command`, if given, runs in the new terminal's shell.
pub async fn new_terminal(app: AppHandle, command: Option<String>) -> Result<u32, String> {
    let command = command
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    open_terminal_running(&app, command).map_err(err)
}

#[tauri::command]
pub async fn close_tab(app: AppHandle, id: u32) -> Result<(), String> {
    close_tab_by_id(&app, id).map_err(err)
}

/// Remove a tab for good, even a pinned one or a favorite (closing those
/// only unloads them). ⇧⌘T brings it back into Today.
#[tauri::command]
pub async fn remove_tab(app: AppHandle, id: u32) -> Result<(), String> {
    with(&app, |s| {
        if let Some(tab) = s.tab_mut(id) {
            tab.zone = Zone::Today;
            tab.folder = None;
        }
    });
    close_tab_by_id(&app, id).map_err(err)
}

#[tauri::command]
pub async fn activate_tab(app: AppHandle, id: u32) -> Result<(), String> {
    // Clicking a tab while exploring opens it for real.
    if exploring(&app) {
        end_explore(&app, ExploreEnd::Open(id));
        return Ok(());
    }
    // A tab of a group, clicked in the sidebar, shows alone.
    with(&app, |s| s.group_shown = false);
    activate(&app, id).map_err(err)
}

/// Show a tab while exploring, without leaving explore mode.
#[tauri::command]
pub async fn explore_preview(app: AppHandle, id: u32) -> Result<(), String> {
    activate(&app, id).map_err(err)
}

/// Leave explore mode: open `open`, or with `cancel` return to where it
/// started, else stay on what's showing.
#[tauri::command]
pub async fn explore_end(app: AppHandle, open: Option<u32>, cancel: bool) {
    let end = match (open, cancel) {
        (_, true) => ExploreEnd::Cancel,
        (Some(id), _) => ExploreEnd::Open(id),
        (None, _) => ExploreEnd::Commit,
    };
    end_explore(&app, end);
}

/// `index` is the position within the target group after removing the tab.
#[tauri::command]
pub async fn move_tab(
    app: AppHandle,
    id: u32,
    zone: Zone,
    folder: Option<u32>,
    index: Option<usize>,
) {
    move_tab_to(&app, id, zone, folder, index);
}

/// Name a tab (inline rename in the sidebar); empty goes back to its title.
#[tauri::command]
pub async fn rename_tab(app: AppHandle, id: u32, name: String) {
    if with(&app, |s| s.rename_tab(id, &name)) {
        emit_state(&app);
    }
}

/// Terminals set their title from the shell (OSC 0/2 escape sequences).
#[tauri::command]
pub async fn set_tab_title(app: AppHandle, id: u32, title: String) {
    let updated = with(&app, |s| {
        let tab = s.tab_mut(id).filter(|t| t.kind == TabKind::Terminal)?;
        tab.title = title;
        Some(())
    });
    if updated.is_some() {
        schedule_emit(&app);
    }
}

/// A terminal pane got the keyboard (clicked, or focus moved).
#[tauri::command]
pub async fn focus_pane(app: AppHandle, id: u32, pane: u32) {
    let switched = focus_grouped_terminal(&app, id);
    let changed = with(&app, |s| {
        let panes = s.tab_mut(id)?.panes.as_mut()?;
        let before = panes.focused;
        (panes.focus(pane) && before != pane).then_some(())
    });
    if changed.is_some() || switched {
        emit_state(&app);
    }
}

#[tauri::command]
pub async fn peek_sidebar(app: AppHandle, show: bool) -> Result<(), String> {
    set_sidebar_peek(&app, show).map_err(err)
}

/// Resize a terminal split (dragging its divider). Returns the ratio
/// applied (clamped).
#[tauri::command]
pub async fn set_pane_ratio(app: AppHandle, id: u32, split: u32, ratio: f64) -> Option<f64> {
    let applied = with(&app, |s| {
        s.tab_mut(id)?.panes.as_mut()?.set_ratio(split, ratio)
    });
    if applied.is_some() {
        emit_state(&app);
    }
    applied
}

/// Navigate the active web tab, or open a new one if there is none.
#[tauri::command]
pub async fn navigate(app: AppHandle, url: String) -> Result<(), String> {
    let url = parse_url(&url)?;
    let Some(webview) = active_webview(&app) else {
        return open_tab(&app, url).map(|_| ()).map_err(err);
    };
    webview.navigate(url).map_err(err)?;
    webview.set_focus().map_err(err)
}

#[tauri::command]
pub async fn go_back(app: AppHandle) -> Result<(), String> {
    back_active(&app).map_err(err)
}

#[tauri::command]
pub async fn go_forward(app: AppHandle) -> Result<(), String> {
    forward_active(&app).map_err(err)
}

#[tauri::command]
pub async fn reload(app: AppHandle) -> Result<(), String> {
    reload_active(&app).map_err(err)
}

/// Show a tab beside the active one.
#[tauri::command]
pub async fn split_view(app: AppHandle, id: u32) -> Result<(), String> {
    split_with(&app, id).map_err(err)
}

/// Called continuously while the user drags a divider of the group on
/// screen: between its columns (`column: None`) or a column's rows.
/// Returns the ratio after Rust clamps it.
#[tauri::command]
pub async fn set_group_ratio(
    app: AppHandle,
    column: Option<usize>,
    ratio: f64,
) -> Result<Option<f64>, String> {
    let Some(applied) = with(&app, |s| {
        let id = s.shown_group()?.id;
        s.set_group_ratio(id, column, ratio)
    }) else {
        return Ok(None);
    };
    layout_while_dragging(&app).map_err(err)?;
    schedule_emit(&app);
    Ok(Some(applied))
}

/// Show a group's tabs together (clicking its row in the sidebar).
#[tauri::command]
pub async fn show_group(app: AppHandle, id: u32) -> Result<(), String> {
    if exploring(&app) {
        end_explore(&app, ExploreEnd::Cancel);
    }
    match with(&app, |s| s.show_group(id)) {
        Some(tab) => activate(&app, tab).map_err(err),
        None => Ok(()),
    }
}

#[tauri::command]
pub async fn rename_group(app: AppHandle, id: u32, name: String) {
    with(&app, |s| s.rename_group(id, &name));
    emit_state(&app);
}

/// End a group; its tabs stay, each on its own.
#[tauri::command]
pub async fn ungroup(app: AppHandle, id: u32) -> Result<(), String> {
    if with(&app, |s| s.remove_group(id)).is_some() {
        refresh_active(&app).map_err(err)?;
        emit_state(&app);
    }
    Ok(())
}

/// While a tab is dragged from the sidebar over the content area: show
/// where it would drop (`None`: the pointer left, or it doesn't fit).
/// Returns whether it would.
#[tauri::command]
pub async fn preview_group_drop(app: AppHandle, tab: u32, point: Option<(f64, f64)>) -> bool {
    let target = point.and_then(|(x, y)| group_drop(&app, tab, x, y));
    #[cfg(target_os = "macos")]
    if let Some(ui) = app.get_webview(UI_WEBVIEW) {
        crate::native::set_drop_hint(&ui, target.map(|t| t.2), CONTENT_RADIUS);
    }
    target.is_some()
}

/// Drop a dragged tab on the content area: beside the tab under the
/// pointer, making or growing a group. Returns whether it went in.
#[tauri::command]
pub async fn drop_on_content(app: AppHandle, tab: u32, x: f64, y: f64) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    if let Some(ui) = app.get_webview(UI_WEBVIEW) {
        crate::native::set_drop_hint(&ui, None, CONTENT_RADIUS);
    }
    let Some((target, place, _)) = group_drop(&app, tab, x, y) else {
        return Ok(false);
    };
    if with(&app, |s| s.place_tab(tab, target, place)).is_none() {
        return Ok(false);
    }
    activate(&app, tab).map_err(err)?;
    Ok(true)
}

/// Called continuously while the user drags the sidebar edge.
#[tauri::command]
pub async fn set_sidebar_width(app: AppHandle, width: f64) -> Result<f64, String> {
    let width = width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
    with(&app, |s| s.sidebar_width = width);
    layout_while_dragging(&app).map_err(err)?;
    session::schedule_save(&app);
    Ok(width)
}

#[tauri::command]
pub async fn create_space(app: AppHandle) -> Result<u32, String> {
    new_space(&app).map_err(err)
}

#[tauri::command]
pub async fn activate_space(app: AppHandle, id: u32) -> Result<(), String> {
    switch_space(&app, id).map_err(err)
}

#[tauri::command]
pub async fn rename_space(app: AppHandle, id: u32, name: String) {
    let name = name.trim().to_string();
    if !name.is_empty() && with(&app, |s| s.space_mut(id).map(|x| x.name = name)).is_some() {
        emit_state(&app);
    }
}

#[tauri::command]
pub async fn remove_space(app: AppHandle, id: u32) -> Result<(), String> {
    delete_space(&app, id).map_err(err)
}

#[tauri::command]
pub async fn space_color(app: AppHandle, id: u32, color: String) {
    set_space_color(&app, id, &color);
}

/// `None` or blank removes the icon.
#[tauri::command]
pub async fn space_icon(app: AppHandle, id: u32, icon: Option<String>) {
    set_space_icon(&app, id, icon.as_deref());
}

#[tauri::command]
pub async fn space_profile(app: AppHandle, id: u32, profile: String) -> Result<(), String> {
    let choice = ProfileChoice::parse(&profile).ok_or("invalid profile choice")?;
    set_space_profile(&app, id, choice).map_err(err)
}

/// Reopen one closed tab (the command bar's Recently Closed).
#[tauri::command]
pub async fn reopen_closed(app: AppHandle, id: u32) -> Result<(), String> {
    reopen_closed_tab(&app, Some(id)).map_err(err)
}

/// Name a separate profile (Settings → Profiles); empty goes back to the
/// name of its spaces.
#[tauri::command]
pub async fn rename_profile(app: AppHandle, profile: String, name: String) {
    if with(&app, |s| s.rename_profile(&profile, &name)) {
        emit_state(&app);
    }
}

/// Forget a profile's history (`None`: the main profile's).
#[tauri::command]
pub async fn clear_profile_history(app: AppHandle, profile: Option<String>) {
    crate::history::clear(&app, profile.as_deref());
}

#[tauri::command]
pub async fn create_folder(app: AppHandle) -> Option<u32> {
    new_folder(&app)
}

#[tauri::command]
pub async fn rename_folder(app: AppHandle, id: u32, name: String) {
    let name = name.trim().to_string();
    if !name.is_empty() && with(&app, |s| s.folder_mut(id).map(|f| f.name = name)).is_some() {
        emit_state(&app);
    }
}

#[tauri::command]
pub async fn set_folder_open(app: AppHandle, id: u32, open: bool) {
    if with(&app, |s| s.folder_mut(id).map(|f| f.open = open)).is_some() {
        emit_state(&app);
    }
}

/// Drag a folder to `index` among its space's folders.
#[tauri::command]
pub async fn move_folder(app: AppHandle, id: u32, index: usize) {
    if with(&app, |s| s.move_folder(id, index)) {
        emit_state(&app);
    }
}

#[tauri::command]
pub async fn remove_folder(app: AppHandle, id: u32) {
    delete_folder(&app, id);
}

/// Icon links from a tab's live page, if it's loaded (see
/// `native::page_icon_links`).
pub async fn page_icon_links(app: &AppHandle, id: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let webview = app.get_webview(&tab_label(id))?;
        crate::native::page_icon_links(&webview).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, id);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::ProfileChoice;

    #[test]
    fn profile_choices_parse() {
        assert_eq!(ProfileChoice::parse("shared"), Some(ProfileChoice::Shared));
        assert_eq!(ProfileChoice::parse("new"), Some(ProfileChoice::New));
        assert_eq!(
            ProfileChoice::parse("space-12"),
            Some(ProfileChoice::SameAs(12))
        );
        assert_eq!(ProfileChoice::parse("space-"), None);
        assert_eq!(ProfileChoice::parse("space-x"), None);
        assert_eq!(ProfileChoice::parse(""), None);
    }

    #[test]
    fn pages_open_only_web_pages_in_new_tabs() {
        let url = |s: &str| tauri::Url::parse(s).unwrap();
        let web = Some("https");
        for ok in [
            "https://example.com/a",
            "http://example.com",
            "about:blank",
            "blob:https://example.com/1234",
            "ternt://license/",
        ] {
            assert!(super::may_open(web, &url(ok)), "{ok}");
        }
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "about:srcdoc",
            "mailto:a@example.com",
        ] {
            assert!(!super::may_open(web, &url(refused)), "{refused}");
            assert!(!super::may_open(None, &url(refused)), "{refused}");
        }
        // A file on disk may open another, and nothing else gains by it.
        assert!(super::may_open(Some("file"), &url("file:///tmp/b.html")));
        assert!(!super::may_open(Some("file"), &url("javascript:alert(1)")));
    }

    #[test]
    fn profile_ids_round_trip_to_store_bytes() {
        let id = super::new_profile_id();
        assert_eq!(id.len(), 32);
        let bytes = super::profile_bytes(&id).unwrap();
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, id);
        assert_ne!(super::new_profile_id(), id, "ids are unique");
        assert_eq!(super::profile_bytes("zz"), None);
    }
}
