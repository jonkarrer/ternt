//! App preferences (Settings), saved as `prefs.json` next to the session.
//! Small and read rarely: loaded at startup, written on each change.

use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

/// Where links opened from other apps go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkTarget {
    /// A small window of its own (Little Ternt), to glance at and close,
    /// or move into a tab.
    #[default]
    Little,
    /// A new tab in the active space.
    Tab,
}

/// Who uses this Ternt (Settings → Account). Kept on this Mac only; the
/// profiles hold the actual sign-ins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Account {
    pub name: String,
    pub email: String,
}

/// Longest name or email kept, in characters.
const MAX_ACCOUNT_FIELD: usize = 200;

impl Account {
    fn tidy(self) -> Self {
        let tidy = |s: String| s.trim().chars().take(MAX_ACCOUNT_FIELD).collect();
        Self {
            name: tidy(self.name),
            email: tidy(self.email),
        }
    }
}

/// What a site may use without asking (Settings → General lists them).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaSite {
    /// `https://meet.google.com`
    pub origin: String,
    pub camera: bool,
    pub microphone: bool,
}

/// What a page asks to capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Camera,
    Microphone,
    Both,
}

impl Media {
    fn camera(self) -> bool {
        self != Media::Microphone
    }

    fn microphone(self) -> bool {
        self != Media::Camera
    }
}

/// A site allowed to hand one kind of link to another app without asking
/// (`https://zoom.us` and `zoommtg`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppLink {
    pub origin: String,
    pub scheme: String,
}

/// Whether an answer for `origin` is kept: only for a site that is who it
/// says it is (https, or this Mac). On plain http anyone on the network can
/// answer as the site.
pub fn remembers(origin: &str) -> bool {
    let Ok(url) = tauri::Url::parse(origin) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

/// Terminal text size, in px (⌘+ / ⌘− / ⌘0 in a terminal).
pub const TERMINAL_FONT_SIZE: f64 = 13.0;
const MIN_TERMINAL_FONT_SIZE: f64 = 8.0;
const MAX_TERMINAL_FONT_SIZE: f64 = 36.0;

/// The page zooms ⌘+ and ⌘− step through, as in Chrome.
const PAGE_ZOOMS: [f64; 14] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0,
];

/// ⌘+, ⌘− and ⌘0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    pub external_links: LinkTarget,
    pub account: Account,
    pub terminal_font_size: f64,
    /// Unload tabs that have been off screen a while (see `unload`).
    pub unload_tabs: bool,
    /// Link rules: links from other apps that go to a given space
    /// (see `routing`).
    pub link_rules: Vec<crate::routing::LinkRule>,
    /// Sites allowed the camera, the microphone or both; the rest ask
    /// first. (`mediaSites`, before 0.25, allowed both for either: dropped,
    /// so those sites ask again.)
    pub media_access: Vec<MediaSite>,
    /// Sites allowed to open another app's links without asking.
    pub app_links: Vec<AppLink>,
    /// Page zoom by site (`github.com`: 1.25), for those not at 100%.
    pub page_zoom: BTreeMap<String, f64>,
}

impl Prefs {
    pub fn zoom_of(&self, host: &str) -> f64 {
        let zoom = self.page_zoom.get(host).copied().unwrap_or(1.0);
        if zoom.is_finite() {
            zoom.clamp(PAGE_ZOOMS[0], PAGE_ZOOMS[PAGE_ZOOMS.len() - 1])
        } else {
            1.0
        }
    }

    fn zoom_page(&mut self, host: &str, zoom: Zoom) {
        let now = self.zoom_of(host);
        let next = match zoom {
            Zoom::In => PAGE_ZOOMS.iter().copied().find(|z| *z > now + 0.001),
            Zoom::Out => PAGE_ZOOMS.iter().rev().copied().find(|z| *z < now - 0.001),
            Zoom::Reset => Some(1.0),
        }
        .unwrap_or(now);
        if next == 1.0 {
            self.page_zoom.remove(host);
        } else {
            self.page_zoom.insert(host.to_string(), next);
        }
    }

    fn media_allowed(&self, origin: &str, what: Media) -> bool {
        self.media_access.iter().any(|s| {
            s.origin == origin
                && (s.camera || !what.camera())
                && (s.microphone || !what.microphone())
        })
    }

    /// Returns whether anything changed.
    fn allow_media(&mut self, origin: &str, what: Media) -> bool {
        if self.media_allowed(origin, what) {
            return false;
        }
        let at = match self.media_access.iter().position(|s| s.origin == origin) {
            Some(at) => at,
            None => {
                self.media_access.push(MediaSite {
                    origin: origin.to_string(),
                    ..MediaSite::default()
                });
                self.media_access.len() - 1
            }
        };
        let site = &mut self.media_access[at];
        site.camera |= what.camera();
        site.microphone |= what.microphone();
        true
    }

    fn app_link_allowed(&self, origin: &str, scheme: &str) -> bool {
        self.app_links
            .iter()
            .any(|l| l.origin == origin && l.scheme == scheme)
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            external_links: LinkTarget::default(),
            account: Account::default(),
            terminal_font_size: TERMINAL_FONT_SIZE,
            unload_tabs: true,
            link_rules: Vec::new(),
            media_access: Vec::new(),
            app_links: Vec::new(),
            page_zoom: BTreeMap::new(),
        }
    }
}

#[derive(Default)]
pub struct Store(Mutex<Prefs>);

/// `TERNT_PREFS_FILE` overrides the location (used by the e2e suite).
fn path(app: &AppHandle) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TERNT_PREFS_FILE") {
        return Some(path.into());
    }
    Some(crate::session::data_dir(app)?.join("prefs.json"))
}

pub fn load(app: &AppHandle) {
    let Some(path) = path(app) else { return };
    if let crate::persist::Loaded::Read(prefs) = crate::persist::load(&path) {
        *app.state::<Store>().0.lock().unwrap() = prefs;
    }
}

pub fn get(app: &AppHandle) -> Prefs {
    app.state::<Store>().0.lock().unwrap().clone()
}

fn save(app: &AppHandle, prefs: &Prefs) {
    let Some(path) = path(app) else { return };
    let result = serde_json::to_vec_pretty(prefs)
        .map_err(std::io::Error::from)
        .and_then(|data| crate::persist::write(&path, &data, true));
    if let Err(err) = result {
        eprintln!("failed to save prefs: {err}");
    }
}

#[tauri::command]
pub fn get_prefs(app: AppHandle) -> Prefs {
    get(&app)
}

#[tauri::command]
pub fn set_prefs(app: AppHandle, mut prefs: Prefs) {
    prefs.account = prefs.account.tidy();
    prefs.link_rules = prefs
        .link_rules
        .into_iter()
        .filter_map(|r| r.tidy())
        .collect();
    prefs.terminal_font_size = if prefs.terminal_font_size.is_finite() {
        prefs
            .terminal_font_size
            .clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE)
    } else {
        TERMINAL_FONT_SIZE
    };
    store(&app, prefs);
}

fn store(app: &AppHandle, prefs: Prefs) {
    *app.state::<Store>().0.lock().unwrap() = prefs.clone();
    save(app, &prefs);
    // Every page: Settings shows them, and the terminals take their text size.
    let _ = app.emit("prefs:changed", prefs);
}

/// Change the preferences in one go: keys pressed quickly each count.
fn update(app: &AppHandle, change: impl FnOnce(&mut Prefs)) {
    let prefs = {
        let store = app.state::<Store>();
        let mut prefs = store.0.lock().unwrap();
        change(&mut prefs);
        save(app, &prefs);
        prefs.clone()
    };
    let _ = app.emit("prefs:changed", prefs);
}

/// Zoom `host`'s pages, from now on.
pub fn zoom_page(app: &AppHandle, host: &str, zoom: Zoom) {
    update(app, |prefs| prefs.zoom_page(host, zoom));
}

/// Make every terminal's text bigger, smaller or normal.
pub fn zoom_terminals(app: &AppHandle, zoom: Zoom) {
    update(app, |prefs| {
        let size = match zoom {
            Zoom::In => prefs.terminal_font_size + 1.0,
            Zoom::Out => prefs.terminal_font_size - 1.0,
            Zoom::Reset => TERMINAL_FONT_SIZE,
        };
        prefs.terminal_font_size = size.clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE);
    });
}

/// Whether `origin` may capture `what` without asking.
pub fn media_allowed(app: &AppHandle, origin: &str, what: Media) -> bool {
    app.state::<Store>()
        .0
        .lock()
        .unwrap()
        .media_allowed(origin, what)
}

/// Let `origin` capture `what` from now on (see `remembers`).
pub fn allow_media(app: &AppHandle, origin: &str, what: Media) {
    let mut prefs = get(app);
    if remembers(origin) && prefs.allow_media(origin, what) {
        store(app, prefs);
    }
}

/// Whether `origin` may open `scheme:` links in another app without asking.
pub fn app_link_allowed(app: &AppHandle, origin: &str, scheme: &str) -> bool {
    app.state::<Store>()
        .0
        .lock()
        .unwrap()
        .app_link_allowed(origin, scheme)
}

/// Let `origin` open `scheme:` links in another app from now on (see
/// `remembers`).
pub fn allow_app_link(app: &AppHandle, origin: &str, scheme: &str) {
    let mut prefs = get(app);
    if remembers(origin) && !prefs.app_link_allowed(origin, scheme) {
        prefs.app_links.push(AppLink {
            origin: origin.to_string(),
            scheme: scheme.to_string(),
        });
        store(app, prefs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_take_defaults() {
        let prefs: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.external_links, LinkTarget::Little);
        let prefs: Prefs = serde_json::from_str(r#"{"externalLinks":"tab","future":1}"#).unwrap();
        assert_eq!(prefs.external_links, LinkTarget::Tab);
        assert_eq!(prefs.account, Account::default());
        assert_eq!(prefs.terminal_font_size, TERMINAL_FONT_SIZE);
    }

    #[test]
    fn a_site_zooms_in_steps_and_forgets_100_percent() {
        let mut prefs = Prefs::default();
        prefs.zoom_page("a.example", Zoom::In);
        prefs.zoom_page("a.example", Zoom::In);
        assert_eq!(prefs.zoom_of("a.example"), 1.25);
        assert_eq!(prefs.zoom_of("b.example"), 1.0);
        prefs.zoom_page("a.example", Zoom::Out);
        prefs.zoom_page("a.example", Zoom::Out);
        assert!(prefs.page_zoom.is_empty());
        for _ in 0..30 {
            prefs.zoom_page("a.example", Zoom::In);
        }
        assert_eq!(prefs.zoom_of("a.example"), 4.0);
        for _ in 0..30 {
            prefs.zoom_page("a.example", Zoom::Out);
        }
        assert_eq!(prefs.zoom_of("a.example"), 0.5);
        prefs.zoom_page("a.example", Zoom::Reset);
        assert!(prefs.page_zoom.is_empty());
    }

    #[test]
    fn the_microphone_alone_does_not_allow_the_camera() {
        let mut prefs = Prefs::default();
        let site = "https://voice.example";
        assert!(prefs.allow_media(site, Media::Microphone));
        assert!(prefs.media_allowed(site, Media::Microphone));
        assert!(!prefs.media_allowed(site, Media::Camera));
        assert!(!prefs.media_allowed(site, Media::Both));
        assert!(!prefs.media_allowed("https://other.example", Media::Microphone));
        assert!(prefs.allow_media(site, Media::Camera));
        assert!(prefs.media_allowed(site, Media::Both));
        assert_eq!(prefs.media_access.len(), 1);
        assert!(!prefs.allow_media(site, Media::Both));
    }

    #[test]
    fn grants_from_before_per_device_access_are_dropped() {
        let prefs: Prefs =
            serde_json::from_str(r#"{"mediaSites":["https://meet.example"],"unloadTabs":false}"#)
                .unwrap();
        assert!(!prefs.unload_tabs);
        assert!(!prefs.media_allowed("https://meet.example", Media::Microphone));
    }

    #[test]
    fn answers_are_kept_for_https_and_this_mac_only() {
        assert!(remembers("https://meet.example"));
        assert!(remembers("http://localhost:8765"));
        assert!(remembers("http://127.0.0.1"));
        assert!(!remembers("http://meet.example"));
        assert!(!remembers("null"));
        assert!(!remembers(""));
    }

    #[test]
    fn account_fields_are_trimmed_and_capped() {
        let account = Account {
            name: "  Jo  ".into(),
            email: "x".repeat(500),
        }
        .tidy();
        assert_eq!(account.name, "Jo");
        assert_eq!(account.email.len(), MAX_ACCOUNT_FIELD);
    }
}
