//! On-disk stores: preferences, bookmarks and userscripts.
//!
//! Every write is atomic (temp file + rename) and every load falls back to
//! defaults instead of failing, so a corrupt JSON file can never stop the
//! browser from starting. This also fixes the Linux shell's old habit of
//! rewriting `prefs.json` with only the keys it happened to know about.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::{data_dir, SEARCH_ENGINES};

/// Write through a temp file. The data is flushed before the rename, otherwise
/// a power cut can leave an empty file under the real name.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Read a JSON file, falling back to the default. A file that exists but does
/// not parse is copied to `<name>.corrupt` first: the next save would otherwise
/// overwrite data the user may still be able to rescue.
pub(crate) fn load_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(bytes) = std::fs::read(path) else {
        return T::default();
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            let _ = std::fs::copy(path, path.with_extension("corrupt"));
            T::default()
        }
    }
}

// ---------------------------------------------------------------- preferences

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Prefs {
    /// Theme id from `themes::THEMES` (e.g. "light", "dark", "nord"). Any
    /// unknown value is repaired to the default on load.
    pub theme: String,
    /// Invert page colours with a filter (opt-in, off by default).
    pub force_dark: bool,
    /// Pin the fingerprint: UA override, WebGL/WebRTC shims, injected script.
    pub antifp: bool,
    /// Strict mode: WebGL contexts denied and WebRTC removed entirely, at the
    /// cost of breaking some sites. Off = coerce instead of remove.
    pub strict: bool,
    /// Keep cookies/cache on disk between launches. Off = InPrivate tabs
    /// (Private Session), on = Standard Session.
    pub keep_session: bool,
    /// Reopen the tabs from the previous run when it ended in a crash.
    pub restore_session: bool,
    /// User-defined search engines, in addition to the built-in list.
    pub engines: Vec<crate::features::CustomEngine>,
    pub show_bookmarks: bool,
    /// Search engine id from `SEARCH_ENGINES`.
    pub engine: String,
    pub find_case: bool,
    pub zoom: f64,
    /// Clear the web data store when the window closes (Private Session).
    pub autoclear: bool,
    /// The in-browser first-run setup page has been shown.
    pub setup_seen: bool,
    /// EasyList-derived ad filtering (opt-in; off by default).
    pub block_ads: bool,
    /// EasyPrivacy-derived tracker blocking with a per-site shield (on by default).
    pub block_trackers: bool,
    /// Hide the system title bar and put the tab strip in its place (Windows
    /// shell only). On for new profiles; a file written before this key existed
    /// reads as off, so upgrading does not restyle anyone's window.
    #[serde(default)]
    pub tabs_in_titlebar: bool,
    /// Offer to save the passwords typed into pages (Windows shell only).
    pub offer_passwords: bool,
    /// Days to keep the history of a Standard Session, at most 30; 0 keeps none
    /// (Windows shell only).
    pub history_days: u32,
    /// Which engine shows websites: "webview" or "rust", the experimental one
    /// in `peramban-engine` (Windows shell only).
    pub render_engine: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: "light".to_string(),
            force_dark: false,
            antifp: true,
            strict: false,
            keep_session: false,
            restore_session: true,
            engines: Vec::new(),
            show_bookmarks: true,
            // Same default as the GTK build (HOME + search are Google).
            engine: "google".to_string(),
            find_case: false,
            zoom: 1.0,
            autoclear: true,
            setup_seen: false,
            block_ads: false,
            block_trackers: true,
            tabs_in_titlebar: true,
            offer_passwords: true,
            history_days: crate::history::MAX_DAYS,
            render_engine: "webview".to_string(),
        }
    }
}

impl Prefs {
    pub fn path() -> PathBuf {
        data_dir().join("prefs.json")
    }

    /// True when no preferences file exists yet — the first-run setup page is
    /// shown once, then normal startup proceeds.
    pub fn first_run() -> bool {
        !Self::load().setup_seen
    }

    /// Remember that the quick-start page was displayed.
    pub fn mark_setup_seen() {
        let mut p = Self::load();
        if !p.setup_seen {
            p.setup_seen = true;
            let _ = p.save();
        }
    }

    pub fn load() -> Self {
        let mut p: Prefs = load_json(&Self::path());
        if !p.knows_engine(&p.engine) {
            p.engine = Self::default().engine;
        }
        if !crate::themes::known(&p.theme) {
            p.theme = crate::themes::DEFAULT_ID.to_string();
        }
        p.zoom = p.zoom.clamp(0.25, 5.0);
        p.history_days = p.history_days.min(crate::history::MAX_DAYS);
        p
    }

    pub fn save(&self) -> std::io::Result<()> {
        let s = serde_json::to_string_pretty(self)?;
        write_atomic(&Self::path(), s.as_bytes())
    }

    /// Whether `id` is a built-in or user-defined search engine.
    pub fn knows_engine(&self, id: &str) -> bool {
        SEARCH_ENGINES.iter().any(|e| e.0 == id) || self.engines.iter().any(|e| e.id == id)
    }

    /// Display name of the active search engine.
    pub fn engine_label(&self) -> &str {
        SEARCH_ENGINES
            .iter()
            .find(|e| e.0 == self.engine)
            .map(|e| e.1)
            .or_else(|| {
                self.engines
                    .iter()
                    .find(|e| e.id == self.engine)
                    .map(|e| e.label.as_str())
            })
            .unwrap_or("Search")
    }

    /// Resolve a search template, honouring custom engines.
    pub fn template_for(&self, id: &str) -> String {
        crate::features::resolve_template(id, &self.engines)
    }

    /// Whether the active theme is a dark theme. Resolves through the theme
    /// registry; always well-defined even if `theme` were somehow unknown.
    pub fn is_dark(&self) -> bool {
        crate::themes::resolve(&self.theme).is_dark
    }

    /// The active theme's palette. Well-defined for any `theme` value because
    /// the registry falls back to the default for unknown ids.
    pub fn palette(&self) -> crate::themes::Palette {
        crate::themes::resolve(&self.theme).palette
    }

    /// Whether browsing data is wiped when the browser closes. A Standard
    /// Session (`keep_session`) is never wiped.
    pub fn clear_on_exit(&self) -> bool {
        !self.keep_session && self.autoclear
    }

    /// Read one setting by the name the UI uses. `None` means "no such key",
    /// so a typo cannot silently read as `false`.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        Some(match key {
            "force_dark" => self.force_dark,
            "antifp" => self.antifp,
            "strict" => self.strict,
            "keep_session" => self.keep_session,
            "restore_session" => self.restore_session,
            "show_bookmarks" => self.show_bookmarks,
            "find_case" => self.find_case,
            "autoclear" => self.autoclear,
            "block_ads" => self.block_ads,
            "block_trackers" => self.block_trackers,
            "tabs_in_titlebar" => self.tabs_in_titlebar,
            "offer_passwords" => self.offer_passwords,
            "theme" => self.is_dark(),
            _ => return None,
        })
    }

    /// Numeric counterpart of [`Prefs::get_bool`].
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        match key {
            "zoom" => Some(self.zoom),
            _ => None,
        }
    }

    /// Apply one setting coming from the UI. Unknown keys are ignored.
    pub fn set_json(&mut self, key: &str, value: &serde_json::Value) -> bool {
        let mut changed = true;
        match key {
            "theme" => {
                self.theme = match value.as_str() {
                    Some(id) if crate::themes::known(id) => id.to_string(),
                    _ => crate::themes::DEFAULT_ID.to_string(),
                }
            }
            "force_dark" => self.force_dark = value.as_bool().unwrap_or(self.force_dark),
            "antifp" => self.antifp = value.as_bool().unwrap_or(self.antifp),
            "strict" => self.strict = value.as_bool().unwrap_or(self.strict),
            "keep_session" => self.keep_session = value.as_bool().unwrap_or(self.keep_session),
            "restore_session" => {
                self.restore_session = value.as_bool().unwrap_or(self.restore_session)
            }
            "show_bookmarks" => {
                self.show_bookmarks = value.as_bool().unwrap_or(self.show_bookmarks)
            }
            "find_case" => self.find_case = value.as_bool().unwrap_or(self.find_case),
            "autoclear" => self.autoclear = value.as_bool().unwrap_or(self.autoclear),
            "block_ads" => self.block_ads = value.as_bool().unwrap_or(self.block_ads),
            "block_trackers" => {
                self.block_trackers = value.as_bool().unwrap_or(self.block_trackers)
            }
            "tabs_in_titlebar" => {
                self.tabs_in_titlebar = value.as_bool().unwrap_or(self.tabs_in_titlebar)
            }
            "offer_passwords" => {
                self.offer_passwords = value.as_bool().unwrap_or(self.offer_passwords)
            }
            "engine" => {
                if let Some(id) = value.as_str() {
                    if self.knows_engine(id) {
                        self.engine = id.to_string();
                    }
                }
            }
            "history_days" => match value.as_u64() {
                Some(d) => self.history_days = d.min(crate::history::MAX_DAYS.into()) as u32,
                None => changed = false,
            },
            "render_engine" => match value.as_str() {
                Some(v @ ("webview" | "rust")) => self.render_engine = v.to_string(),
                _ => changed = false,
            },
            "zoom" => self.zoom = value.as_f64().unwrap_or(self.zoom).clamp(0.25, 5.0),
            _ => changed = false,
        }
        changed
    }
}

// ------------------------------------------------------------------ bookmarks

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

pub fn bookmarks_path() -> PathBuf {
    data_dir().join("bookmarks.json")
}

pub fn load_bookmarks() -> Vec<Bookmark> {
    load_json(&bookmarks_path())
}

pub fn save_bookmarks(items: &[Bookmark]) -> std::io::Result<()> {
    let s = serde_json::to_string_pretty(items)?;
    write_atomic(&bookmarks_path(), s.as_bytes())
}

// ---------------------------------------------------------------- userscripts

#[derive(Clone, Debug)]
pub struct Userscript {
    pub name: String,
    pub code: String,
}

pub fn userscript_dir() -> PathBuf {
    let d = data_dir().join("userscripts");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Paths of every installed userscript, sorted.
pub fn userscript_files() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(userscript_dir()) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "js").unwrap_or(false))
        .collect();
    paths.sort();
    paths
}

/// Read every `.js` file in the userscript folder, sorted by name for a stable
/// injection order.
pub fn load_userscripts() -> Vec<Userscript> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(userscript_dir()) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "js").unwrap_or(false))
        .collect();
    paths.sort();
    for p in paths {
        if let (Ok(code), Some(name)) = (
            std::fs::read_to_string(&p),
            p.file_stem().map(|s| s.to_string_lossy().to_string()),
        ) {
            out.push(Userscript { name, code });
        }
    }
    out
}

/// Make an arbitrary string safe as a file name on Windows and Unix.
pub fn sanitize_filename(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    s = s.trim_matches(|c: char| c == '.' || c == ' ').to_string();
    if s.is_empty() {
        s = "download".to_string();
    }
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s = format!("_{s}");
    }
    // Shorten the stem, not the end: losing ".pdf" makes the file unopenable.
    if s.chars().count() > 120 {
        let (stem, ext) = match s.rsplit_once('.') {
            Some((stem, ext)) if ext.chars().count() <= 10 => (stem, format!(".{ext}")),
            _ => (s.as_str(), String::new()),
        };
        let keep = 120 - ext.chars().count();
        let stem: String = stem.chars().take(keep).collect();
        s = format!("{}{ext}", stem.trim_end_matches(['.', ' ']));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_engine_can_be_selected() {
        let mut p = Prefs::default();
        p.engines.push(crate::features::CustomEngine {
            id: "custom-mine".into(),
            label: "Mine".into(),
            template: "https://s.test/?q={q}".into(),
        });
        p.set_json("engine", &serde_json::json!("custom-mine"));
        assert_eq!(p.engine, "custom-mine");
        assert_eq!(p.engine_label(), "Mine");
        assert_eq!(p.template_for(&p.engine), "https://s.test/?q={q}");
        p.set_json("engine", &serde_json::json!("nope"));
        assert_eq!(p.engine, "custom-mine");
    }

    #[test]
    fn corrupt_json_is_backed_up() {
        let dir = std::env::temp_dir().join(format!("rc-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bookmarks.json");
        std::fs::write(&path, b"[{broken").unwrap();
        assert!(load_json::<Vec<Bookmark>>(&path).is_empty());
        assert_eq!(
            std::fs::read(dir.join("bookmarks.corrupt")).unwrap(),
            b"[{broken"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_names_keep_their_extension() {
        let out = sanitize_filename(&format!("{}.pdf", "a".repeat(300)));
        assert_eq!(out.chars().count(), 120);
        assert!(out.ends_with(".pdf"));
    }

    #[test]
    fn prefs_roundtrip_keeps_unrelated_keys() {
        // The old shell reset anti-fingerprinting whenever the theme changed.
        let mut p = Prefs {
            antifp: false,
            engine: "google".into(),
            ..Default::default()
        };
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.theme, "dark");
        assert!(
            !p.antifp,
            "toggling the theme must not reset anti-fingerprinting"
        );
        assert_eq!(p.engine, "google");
    }

    #[test]
    fn changing_one_setting_never_resets_the_others() {
        // The shell's old raw-JSON writer dropped every key it did not know,
        // so toggling the theme erased zoom, antifp and the cleanup setting.
        let mut p = Prefs {
            zoom: 1.3,
            antifp: false,
            autoclear: false,
            keep_session: true,
            ..Default::default()
        };
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.theme, "dark");
        assert_eq!(p.zoom, 1.3);
        assert!(!p.antifp);
        assert!(!p.autoclear);
        assert!(p.keep_session);

        p.set_json("force_dark", &serde_json::json!(true));
        assert_eq!(p.zoom, 1.3);
        assert!(!p.antifp);
    }

    #[test]
    fn getters_agree_with_setters_and_reject_unknown_keys() {
        let mut p = Prefs::default();
        assert_eq!(p.get_bool("autoclear"), Some(true));
        assert!(p.set_json("autoclear", &serde_json::json!(false)));
        assert_eq!(p.get_bool("autoclear"), Some(false));

        // "dark" is the shell's alias for the theme string, not a stored key.
        assert_eq!(p.get_bool("dark"), None);
        p.set_json("theme", &serde_json::json!("dark"));
        assert_eq!(p.get_bool("theme"), Some(true));

        assert_eq!(p.get_f64("zoom"), Some(1.0));
        assert_eq!(p.get_f64("nonsense"), None);
    }

    #[test]
    fn standard_session_is_not_cleared_on_exit() {
        let mut p = Prefs::default();
        assert!(p.clear_on_exit());
        p.keep_session = true;
        assert!(!p.clear_on_exit());
        p.keep_session = false;
        p.autoclear = false;
        assert!(!p.clear_on_exit());
    }

    #[test]
    fn autoclear_survives_serialisation() {
        let p = Prefs {
            autoclear: false,
            ..Default::default()
        };
        let s = serde_json::to_string(&p).unwrap();
        let back: Prefs = serde_json::from_str(&s).unwrap();
        assert!(!back.autoclear);
    }

    #[test]
    fn tabs_in_titlebar_is_on_for_new_profiles_only() {
        assert!(Prefs::default().tabs_in_titlebar);
        let upgraded: Prefs = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert!(!upgraded.tabs_in_titlebar);
        assert!(upgraded.block_trackers, "other keys keep their defaults");

        let mut p = upgraded;
        assert!(p.set_json("tabs_in_titlebar", &serde_json::json!(true)));
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.get_bool("tabs_in_titlebar"), Some(true));
    }

    #[test]
    fn prefs_reject_unknown_engine_and_theme() {
        let mut p = Prefs::default();
        p.set_json("engine", &serde_json::json!("not-a-thing"));
        assert_ne!(p.engine, "not-a-thing");
        p.set_json("theme", &serde_json::json!("chartreuse"));
        assert_eq!(p.theme, "light");
    }

    #[test]
    fn known_engine_is_accepted_and_survives_serialisation() {
        let mut p = Prefs::default();
        assert!(p.set_json("engine", &serde_json::json!("gronnfalk")));
        assert_eq!(p.engine, "gronnfalk");
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.engine, "gronnfalk");
    }

    #[test]
    fn sanitize_blocks_traversal_and_reserved_names() {
        assert_eq!(sanitize_filename("../../evil.exe"), "_.._evil.exe");
        assert_eq!(sanitize_filename("a/b\\c.zip"), "a_b_c.zip");
        assert_eq!(sanitize_filename("CON.exe"), "_CON.exe");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
    }

    #[test]
    fn bookmarks_serialize() {
        let b = vec![Bookmark {
            title: "A".into(),
            url: "https://a.test".into(),
        }];
        let s = serde_json::to_string(&b).unwrap();
        let back: Vec<Bookmark> = serde_json::from_str(&s).unwrap();
        assert_eq!(back, b);
    }
}
