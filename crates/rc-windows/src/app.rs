//! Application state, tab management, event wiring and the browser commands.
//!
//! There is exactly one App per process and it lives on the UI thread inside a
//! `thread_local` Rc, because every WebView2 callback runs on that thread
//! anyway. Handlers capture a tab id, never `self`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rc_core::dashboard::{Dashboard, Row};
use rc_core::features::{self, SessionState};
use rc_core::history::{self, History};
use rc_core::privacy::SessionSeed;
use rc_core::store::{self, Bookmark, Prefs};
use serde_json::{json, Value};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BrowserExtensionEnableCompletedHandler,
    BrowserExtensionRemoveCompletedHandler, ClearBrowsingDataCompletedHandler,
    ContentLoadingEventHandler, ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    DocumentTitleChangedEventHandler, DownloadStartingEventHandler, ExecuteScriptCompletedHandler,
    HistoryChangedEventHandler, IsDocumentPlayingAudioChangedEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
    SourceChangedEventHandler, TrySuspendCompletedHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler, WindowCloseRequestedEventHandler,
};
use windows::core::{h, Interface, BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::extensions::{self, Extension};
use crate::passwords::{self, Login, Offer, Report, Vault};
use crate::rustview::{self, Act, Go};
use crate::{chrome, downloads, pages, privacy, titlebar, vpn, webview, window};
use peramban_engine::page::Start;

/// Process start, for the startup measurement.
pub static STARTUP: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

// ---------------------------------------------------------------- global state

type Action = Box<dyn FnOnce(&mut App)>;

thread_local! {
    static APP: RefCell<Option<Rc<RefCell<App>>>> = const { RefCell::new(None) };
    /// Actions waiting for the App, in order. See [`with_app`].
    static PENDING: RefCell<VecDeque<Action>> = const { RefCell::new(VecDeque::new()) };
}

/// Work that waits for WebView2 and so must not run inside one of its event
/// handlers: it does not deliver events to a nested message loop there.
const WM_NEW_IDENTITY: u32 = WM_APP + 1;
const WM_RECOVER_ENGINE: u32 = WM_APP + 2;
/// The VPN connection changed.
pub const WM_VPN: u32 = WM_APP + 4;
/// The file dialog is done and left its answer in [`VPN_FILE`].
const WM_VPN_FILE: u32 = WM_APP + 5;
static VPN_FILE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// The old web engine has ended after [`App::restart_engine`]. With a WPARAM
/// it is a deadline instead, see [`App::on_deadline`].
const WM_RESTART_ENGINE: u32 = WM_APP + 6;
/// The extension worker left its answer in [`PREPARED`].
const WM_EXTENSION: u32 = WM_APP + 3;
static PREPARED: std::sync::Mutex<Option<Result<Extension, String>>> = std::sync::Mutex::new(None);

/// A password dialog is done and left its answer in [`PASSWORD_EVENT`].
const WM_PASSWORDS: u32 = WM_APP + 7;
/// Delete the data chosen in `App::clearing`.
const WM_CLEAR_DATA: u32 = WM_APP + 8;
/// The Rust engine has something to tell, see [`rustview::take_events`].
pub const WM_RUST: u32 = WM_APP + 9;
static PASSWORD_EVENT: std::sync::Mutex<Option<PasswordEvent>> = std::sync::Mutex::new(None);

enum PasswordEvent {
    /// The export file to import, if one was chosen.
    File(Option<String>),
    /// Whether Windows recognised the user.
    Confirmed(bool),
}

/// How long a password stays available after the user has confirmed who they are.
const CONFIRMED_FOR: Duration = Duration::from_secs(120);
/// How long a login that was typed waits for a sign that it worked.
const ATTEMPT_FOR: Duration = Duration::from_secs(120);

/// A login typed into a page.
struct Typed {
    tab: u64,
    doc: String,
    origin: String,
    user: String,
    pass: String,
    at: Instant,
}

/// Where to read cookies, and where they go.
struct Source {
    wv: ICoreWebView2,
    to_private: bool,
    only_session: bool,
    method: &'static str,
}

struct Gathering {
    /// Answers still to come.
    left: usize,
    /// Restart the engine afterwards; else the tabs move to the normal profile.
    restart: bool,
    /// The VPN was turned on during such a move.
    then_restart: bool,
}

pub fn install(app: Rc<RefCell<App>>) {
    APP.with(|c| *c.borrow_mut() = Some(app));
}

/// Callbacks that found `App` already borrowed and had to wait. Reported by the
/// smoke trace.
pub static DEFERRED_MESSAGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Failed `SetBounds` calls. Non-zero means a webview is probably invisible.
pub static BOUNDS_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Run `f` with the app borrowed. Win32 and WebView2 can call back while a
/// handler is still running (a modal dialog, a window resize); the action then
/// runs as soon as that handler is done, in order, instead of being lost.
pub fn with_app<F: FnOnce(&mut App) + 'static>(f: F) {
    let Some(app) = APP.with(|c| c.borrow().clone()) else {
        return;
    };
    if app.try_borrow_mut().is_err() {
        DEFERRED_MESSAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    PENDING.with(|q| q.borrow_mut().push_back(Box::new(f)));
    run_pending(&app);
}

fn run_pending(app: &Rc<RefCell<App>>) {
    while let Ok(mut a) = app.try_borrow_mut() {
        // Popped in its own statement: `f` may queue more.
        let next = PENDING.with(|q| q.borrow_mut().pop_front());
        let Some(f) = next else { return };
        f(&mut a);
    }
}

// ------------------------------------------------------------------------ tab

/// A page waiting for the window it asked to open. WebView2 holds the page's
/// script until the deferral completes, so dropping this always completes it.
struct Popup {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            let _ = self.args.SetHandled(true);
            let _ = self.deferral.Complete();
        }
    }
}

struct Tab {
    id: u64,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    title: String,
    url: String,
    zoom: f64,
    scripts: Vec<String>,
    /// Bumped whenever the scripts are reinstalled, so an id that arrives late
    /// can be told apart from a current one.
    script_gen: u32,
    /// The latest navigation. Events of a superseded one are ignored.
    nav_id: u64,
    /// The user pressed Stop on the current navigation.
    stopped: bool,
    /// Address to show for the page we are about to render ourselves; those
    /// load as `data:` URLs, which must never reach the address bar.
    own_url: Option<String>,
    /// An error or crash page is showing for `url`; Reload means "try again".
    failed: bool,
    in_private: bool,
    popup: Option<Popup>,
    /// The tab whose page opened this one as a popup.
    opener: Option<u64>,
    /// The navigation the tab is supposed to end up on. `Some("")` means the
    /// new-tab page. Kept until a load succeeds so a cancelled navigation can
    /// be re-issued instead of leaving the tab blank.
    wants: Option<String>,
    retries: u8,
    loading: bool,
    is_new_tab: bool,
    /// Isolated InPrivate controller (incognito tab).
    incognito: bool,
    /// Origin and script context of the page that reported last.
    pw_page: Option<(String, i64)>,
    /// Origin and user name of a sign-in that asks for the password later.
    pw_name: Option<(String, String)>,
    /// What this tab last added to the history.
    visit: Option<Visited>,
    /// WebView2 was asked for a webview; a tab that starts with a page in the
    /// Rust engine gets one when it needs it.
    asked: bool,
    /// The Rust engine's side of this tab.
    rust: Option<rustview::View>,
    /// That side is the one to show.
    rust_on: bool,
    /// Its page can be heard.
    rust_sound: bool,
    side: Side,
}

/// Where the Rust engine's pages are while WebView2 shows something.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Nowhere,
    /// Back returns to them, as long as this navigation (0: the one about to
    /// begin) is the current one.
    Back(u64),
    Forward,
}

struct Visited {
    time: u64,
    url: String,
    /// The page changed its address itself, without loading another one.
    in_page: bool,
}

/// What to delete, as chosen under "Clear browsing data".
#[derive(Clone, Copy)]
struct Clear {
    /// Milliseconds since 1970; 0 for everything.
    from: u64,
    kinds: COREWEBVIEW2_BROWSING_DATA_KINDS,
}

impl Tab {
    /// Sound can be heard from this tab. Muted videos do not count.
    fn is_playing(&self) -> bool {
        if self.rust_on {
            return self.rust_sound;
        }
        let mut playing = BOOL(0);
        if let Some(Ok(w8)) = self.webview.as_ref().map(|w| w.cast::<ICoreWebView2_8>()) {
            let _ = unsafe { w8.IsDocumentPlayingAudio(&mut playing) };
        }
        playing.as_bool()
    }
}

// ------------------------------------------------------------------------ app

pub struct App {
    pub hwnd: HWND,
    pub env: ICoreWebView2Environment,
    pub prefs: Prefs,
    pub chrome: Option<chrome::Chrome>,
    tabs: Vec<Tab>,
    /// Cookies of the Rust engine, kept in memory only: for normal tabs, and
    /// for incognito ones.
    jars: [std::sync::Arc<peramban_engine::jar::Jar>; 2],
    pub active: usize,
    pub next_id: u64,
    pub session: SessionState,
    pub tab_search_open: bool,
    pub tab_search_query: String,
    pub sites: Vec<rc_core::features::SiteRule>,
    pub filters: rc_core::filter::FilterList,
    pub shields: Vec<rc_core::filter::SiteShield>,
    pub zooms: BTreeMap<String, f64>,
    /// Live download operations, so the UI can cancel them.
    pub dl_ops: Vec<(u64, ICoreWebView2DownloadOperation)>,
    /// One-shot message shown as a toast in the UI.
    pub notice: Option<String>,
    pub bookmarks: Vec<Bookmark>,
    pub downloads: Vec<downloads::Item>,
    /// When progress was last sent to the UI.
    dl_sent: Instant,
    history: History,
    history_pruned: Instant,
    clearing: Option<Clear>,
    pub next_dl: u64,
    pub find_open: bool,
    pub find_count: i32,
    pub find_index: i32,
    pub find_last: String,
    pub closing: bool,
    pub smoke: bool,
    /// Messages received from the HTML chrome. Zero means it never loaded.
    ui_msgs: u64,
    pub runtime: String,
    /// Canvas-noise key for this session; rotated by New identity.
    pub seed: SessionSeed,
    /// User agent derived from the installed runtime (no `Edg/` token).
    pub ua: String,
    /// `--privacy-probe <path>`: run the probe once and write the report there.
    pub probe: Option<String>,
    /// `RUSTCHROME_COMPAT`: load a fixed list of sites, record the outcome and
    /// exit. Used by the QA workflow to check real-world compatibility.
    pub compat: Option<String>,
    pub compat_queue: Vec<String>,
    pub compat_results: Vec<Value>,
    /// The runtime can make the tab strip a drag area. Without that the window
    /// could not be moved, so the system title bar stays.
    titlebar_supported: bool,
    /// Recent engine and UI crashes, so a crash loop ends in an error message.
    crashes: Vec<Instant>,
    recovering: bool,
    extensions: Vec<Extension>,
    /// Unpacked and waiting for the user to agree to its permissions.
    ext_pending: Option<Extension>,
    /// A package is being downloaded or unpacked.
    ext_busy: bool,
    /// This engine has been told about the installed extensions.
    ext_synced: bool,
    /// Just installed, but no normal tab has opened the profile yet.
    ext_new: Option<String>,
    vpn: vpn::Vpn,
    vpn_choosing: bool,
    /// Open the panel again after the engine was restarted for the VPN.
    vpn_show: bool,
    vpn_error: Option<String>,
    /// The running engine uses the VPN proxy. It only takes one at its start.
    proxied: bool,
    /// Cookies are being read, see [`App::gather`].
    gathering: Option<Gathering>,
    deadline_id: usize,
    /// Cookies to put into a new tab's profile, by "in private".
    cookies: Vec<(bool, Vec<Value>)>,
    /// Profiles being given their cookies, and how many are left to set.
    restoring: Vec<(bool, usize)>,
    /// A tab has used the profile on disk, see [`add_disk_profile`].
    on_disk: bool,
    /// Incognito tabs and a Private Session share one cookie store.
    incognito_used: bool,
    /// A `pritunl://` link a page tried to open, offered in the VPN panel.
    vpn_offer: Option<String>,
    /// A file just picked, until the panel has been told.
    vpn_chosen: Option<String>,
    vault: Vault,
    /// Typed, but not yet known to work.
    pw_typed: Option<Typed>,
    /// The user is being asked whether to save this.
    pw_ask: Option<(Typed, Offer)>,
    /// Show the logins of this site once.
    pw_pick: bool,
    pw_error: Option<String>,
    /// A file dialog or a question by Windows is open.
    pw_busy: bool,
    /// What to do with which login once Windows recognised the user.
    pw_wanted: Option<(u64, bool)>,
    pw_confirmed: Option<Instant>,
}

impl App {
    pub fn new(
        hwnd: HWND,
        env: ICoreWebView2Environment,
        vpn: vpn::Vpn,
        smoke: bool,
        probe: Option<String>,
    ) -> Self {
        let runtime = webview::runtime_version().unwrap_or_else(|| "unknown".into());
        let ua = privacy::user_agent(&runtime);
        let proxied = vpn.port().is_some();
        Self {
            hwnd,
            env,
            prefs: Prefs::load(),
            chrome: None,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            session: SessionState::load(),
            tab_search_open: false,
            tab_search_query: String::new(),
            sites: features::load_sites(),
            filters: rc_core::filter::load_filters(),
            shields: rc_core::filter::load_shields(),
            zooms: rc_core::filter::load_zooms(),
            dl_ops: Vec::new(),
            notice: None,
            bookmarks: store::load_bookmarks(),
            downloads: Vec::new(),
            dl_sent: Instant::now(),
            history: History::load(History::default_path()),
            history_pruned: Instant::now(),
            clearing: None,
            next_dl: 1,
            find_open: false,
            find_count: 0,
            find_index: 0,
            find_last: String::new(),
            closing: false,
            smoke,
            ui_msgs: 0,
            runtime,
            seed: SessionSeed::new(),
            ua,
            probe,
            compat: std::env::var("RUSTCHROME_COMPAT").ok(),
            compat_queue: if std::env::var("RUSTCHROME_COMPAT").is_ok() {
                vec![
                    "https://example.com/".to_string(),
                    "https://en.wikipedia.org/wiki/WebKit".to_string(),
                    "https://news.ycombinator.com/".to_string(),
                    "https://www.rust-lang.org/".to_string(),
                ]
            } else {
                Vec::new()
            },
            compat_results: Vec::new(),
            titlebar_supported: true,
            crashes: Vec::new(),
            recovering: false,
            extensions: extensions::installed(),
            ext_pending: None,
            ext_busy: false,
            ext_synced: false,
            ext_new: None,
            vpn,
            vpn_choosing: false,
            vpn_show: false,
            vpn_error: None,
            proxied,
            gathering: None,
            deadline_id: 0,
            incognito_used: false,
            jars: Default::default(),
            on_disk: false,
            cookies: Vec::new(),
            restoring: Vec::new(),
            vpn_offer: None,
            vpn_chosen: None,
            vault: Vault::load(),
            pw_typed: None,
            pw_ask: None,
            pw_pick: false,
            pw_error: None,
            pw_busy: false,
            pw_wanted: None,
            pw_confirmed: None,
        }
    }

    /// Kick off the UI webview and the first tab. If the previous run ended
    /// badly, the tabs it had are restored first.
    pub fn boot(&mut self) {
        self.prune_history();
        let prev = self.session.clone();
        if self.compat.is_none() && self.prefs.restore_session && features::crashed(&prev) {
            self.trace(&format!(
                "restoring {} tab(s) after a crash",
                prev.tabs.len()
            ));
            for url in prev.tabs.iter().filter(|u| is_web_url(u)).take(20) {
                self.new_tab(Some(url.clone()), true);
            }
        }
        self.trace(&format!(
            "boot: hwnd={:?} runtime={}",
            self.hwnd.0, self.runtime
        ));
        self.apply_titlebar();
        self.apply_frame_theme();
        if !self.create_chrome() {
            return;
        }
        let automated = self.smoke || self.probe.is_some() || self.compat.is_some();
        if !automated && !self.prefs.setup_seen {
            self.new_tab(Some(format!("{INTERNAL}setup")), true);
            self.prefs.setup_seen = true;
            let _ = self.prefs.save();
        } else {
            self.new_tab(None, true);
        }
    }

    /// Request the webview for the browser's own UI.
    fn create_chrome(&mut self) -> bool {
        let in_private = !self.prefs.keep_session;
        let r = webview::create_controller(&self.env, self.hwnd, in_private, move |res| {
            with_app(|a| a.on_chrome_ready(res));
        });
        if let Err(e) = &r {
            self.fatal(e);
        }
        r.is_ok()
    }

    /// In `--smoke-test` mode write progress to a log next to the result file
    /// instead of showing dialogs, which would block a headless CI session.
    pub fn trace(&self, msg: &str) {
        if !self.smoke {
            return;
        }
        let path = std::env::var("RUSTCHROME_SMOKE_OUT").unwrap_or_else(|_| "smoke.txt".into());
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{path}.log"))
        {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn fatal(&self, msg: &str) {
        self.trace(&format!("fatal: {msg}"));
        if self.smoke {
            let out = std::env::var("RUSTCHROME_SMOKE_OUT").unwrap_or_else(|_| "smoke.txt".into());
            let _ = std::fs::write(out, format!("FAIL fatal: {msg}\n"));
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            return;
        }
        let text = format!(
            "Peramban Web could not start its browser engine.\n\n{msg}\n\n\
             Install or repair the Microsoft Edge WebView2 Runtime, then start Peramban Web again:\n\
             https://developer.microsoft.com/microsoft-edge/webview2/",
        );
        window::message_box(self.hwnd, &text, "Peramban Web");
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    // ------------------------------------------------------------- chrome view

    fn on_chrome_ready(&mut self, res: Result<webview::Created, String>) {
        self.trace(&format!("chrome ready: ok={}", res.is_ok()));
        let created = match res {
            Ok(c) => c,
            Err(e) => {
                self.fatal(&e);
                return;
            }
        };
        privacy::configure(&created.webview, &self.prefs, true);
        // Must precede the first navigation; the setting is read on commit.
        self.titlebar_supported = webview::enable_drag_regions(&created.webview);
        if !self.titlebar_supported {
            self.apply_titlebar();
        }

        unsafe {
            let mut token = 0i64;
            let h = WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    if args.WebMessageAsJson(&mut p).is_ok() {
                        let raw = webview::take(p);
                        with_app(move |a| a.on_ui_message(&raw));
                    }
                }
                Ok(())
            }));
            let _ = created.webview.add_WebMessageReceived(&h, &mut token);

            // The UI must never navigate anywhere — but NavigateToString (our
            // own bootstrap page) reports an empty URI and must be allowed.
            let mut token = 0i64;
            let h = NavigationStartingEventHandler::create(Box::new(|_s, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    let uri = if args.Uri(&mut p).is_ok() {
                        webview::take(p)
                    } else {
                        String::new()
                    };
                    // Log what the UI actually tries to load; the browser's own
                    // chrome is the only thing this webview may show.
                    if let Ok(p) = std::env::var("RUSTCHROME_SMOKE_OUT") {
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(format!("{p}.log"))
                        {
                            let _ = writeln!(f, "ui nav: \"{}\"", uri);
                        }
                    }
                    // Never cancel the bootstrap load. Cancelling it produced a
                    // window with a page and no tabs, no toolbar and no address
                    // bar, while every WebView2 call returned success.
                    let _ = &uri;
                }
                Ok(())
            }));
            let _ = created.webview.add_NavigationStarting(&h, &mut token);

            // Belt and braces: deny everything the UI asks for.
            let mut token = 0i64;
            let h = PermissionRequestedEventHandler::create(Box::new(|_s, args| {
                if let Some(args) = args {
                    let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                }
                Ok(())
            }));
            let _ = created.webview.add_PermissionRequested(&h, &mut token);

            let mut token = 0i64;
            let h = ProcessFailedEventHandler::create(Box::new(|_s, args| {
                let kind = failure_kind(args);
                with_app(move |a| a.on_process_failed(None, kind));
                Ok(())
            }));
            let _ = created.webview.add_ProcessFailed(&h, &mut token);
        }

        unsafe {
            let _ = created.controller.SetZoomFactor(1.0);
            let _ = created.controller.SetIsVisible(true);
        }
        self.chrome = Some(chrome::Chrome {
            controller: created.controller,
            webview: created.webview.clone(),
            height_css: if self.prefs.show_bookmarks {
                118.0
            } else {
                88.0
            },
        });
        chrome::load(&created.webview);
        self.apply_frame_theme();
        self.relayout();
        self.push_state();
    }

    fn apply_titlebar(&self) {
        titlebar::set_enabled(
            self.hwnd,
            self.prefs.tabs_in_titlebar && self.titlebar_supported,
        );
    }

    fn apply_frame_theme(&self) {
        window::apply_frame_theme(self.hwnd, self.prefs.is_dark());
        titlebar::set_palette(self.hwnd, &self.prefs.palette());
    }

    // ------------------------------------------------------------------- tabs

    pub fn new_tab(&mut self, url: Option<String>, activate: bool) {
        self.new_tab_inner(url, activate, false, !self.prefs.keep_session, None);
    }

    /// A tab with its own InPrivate WebView2 controller: separate cookie jar,
    /// cache and storage, isolated from the rest of the window.
    pub fn new_incognito_tab(&mut self) {
        self.new_tab_inner(None, true, true, true, None);
        self.notice = Some("Incognito tab: isolated InPrivate storage".into());
        self.push_state();
    }

    /// A link or popup opened by tab `opener`. It stays incognito when the
    /// opener is, otherwise its URL and cookies would land in the normal
    /// session. The page gets the real window, which "Sign in with…" popups
    /// need to report back to the page that opened them.
    fn open_from(&mut self, opener: u64, url: String, popup: Option<Popup>) {
        let Some(t) = self.tabs.iter().find(|t| t.id == opener) else {
            return;
        };
        let (incognito, in_private) = (t.incognito, t.in_private);
        let url = if url == "about:blank" {
            String::new()
        } else {
            url
        };
        let linked = popup.is_some();
        self.new_tab_inner(Some(url), true, incognito, in_private, popup);
        if linked {
            if let Some(t) = self.tabs.last_mut() {
                t.opener = Some(opener);
            }
        }
    }

    /// Open a link of tab `from` in a tab behind it, in the same session.
    fn open_behind(&mut self, from: u64, url: String) {
        let Some(t) = self.tabs.iter().find(|t| t.id == from) else {
            return;
        };
        let (incognito, in_private) = (t.incognito, t.in_private);
        self.new_tab_inner(Some(url), false, incognito, in_private, None);
    }

    fn new_tab_inner(
        &mut self,
        url: Option<String>,
        activate: bool,
        incognito: bool,
        in_private: bool,
        popup: Option<Popup>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        self.incognito_used |= incognito;
        let url = url.unwrap_or_default();
        self.tabs.push(Tab {
            id,
            controller: None,
            webview: None,
            title: String::new(),
            url: url.clone(),
            zoom: self.prefs.zoom,
            scripts: Vec::new(),
            script_gen: 0,
            nav_id: 0,
            stopped: false,
            own_url: None,
            failed: false,
            in_private,
            popup,
            opener: None,
            wants: Some(url),
            retries: 0,
            loading: false,
            is_new_tab: false,
            incognito,
            pw_page: None,
            pw_name: None,
            visit: None,
            asked: false,
            rust: None,
            rust_on: false,
            rust_sound: false,
            side: Side::Nowhere,
        });
        if activate || self.tabs.len() == 1 {
            self.active = self.tabs.len() - 1;
        }
        let idx = self.tabs.len() - 1;
        let url = self.tabs[idx].url.clone();
        if self.tabs[idx].popup.is_none() && self.wants_rust(&url) {
            self.load_rust(idx, &url, Go::New);
        } else {
            self.create_tab_view(id, in_private);
        }
        self.relayout();
        self.push_state();
    }

    fn create_tab_view(&mut self, id: u64, in_private: bool) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.asked = true;
        }
        let r = webview::create_controller(&self.env, self.hwnd, in_private, move |res| {
            with_app(move |a| a.on_controller(id, res));
        });
        if let Err(e) = r {
            self.on_controller(id, Err(e));
        }
    }

    fn on_controller(&mut self, id: u64, res: Result<webview::Created, String>) {
        self.trace(&format!("tab {id} controller: ok={}", res.is_ok()));
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            // Closed while its webview was still being created.
            if let Ok(created) = res {
                unsafe {
                    let _ = created.controller.Close();
                }
            }
            return;
        };
        match res {
            Err(e) => {
                self.trace(&format!("tab {id} failed: {e}"));
                self.tabs[idx].title = "Tab failed".to_string();
                self.tabs[idx].popup = None;
                self.notice = Some(format!("A tab could not be created: {e}"));
                self.push_state();
                if self.smoke {
                    let out = std::env::var("RUSTCHROME_SMOKE_OUT")
                        .unwrap_or_else(|_| "smoke.txt".into());
                    let _ = std::fs::write(out, format!("FAIL controller: {e}\n"));
                    unsafe {
                        let _ = DestroyWindow(self.hwnd);
                    }
                }
            }
            Ok(created) => {
                let is_active = idx == self.active && !self.tabs[idx].rust_on;
                privacy::configure(&created.webview, &self.prefs, false);
                let ua = if self.prefs.antifp {
                    Some(self.ua.clone())
                } else {
                    None
                };
                privacy::set_user_agent(&created.webview, ua.as_deref());
                privacy::set_utc_clock(&created.webview, self.prefs.antifp && self.prefs.strict);
                let zoom = self.tabs[idx].zoom;
                unsafe {
                    let _ = created.controller.SetZoomFactor(zoom);
                    let _ = created.controller.SetIsVisible(is_active);
                    webview::set_rasterization(&created.controller, window::dpi_scale(self.hwnd));
                }
                self.wire_events(&created.webview, &created.controller, id);
                self.tabs[idx].controller = Some(created.controller);
                self.tabs[idx].webview = Some(created.webview.clone());
                self.reinstall_scripts(idx);
                self.tabs[idx].pw_page = None;
                self.sync_extensions();

                // The engine loads the address itself in a window it was given.
                if let Some(popup) = self.tabs[idx].popup.take() {
                    if unsafe { popup.args.SetNewWindow(&created.webview) }.is_ok() {
                        self.tabs[idx].wants = None;
                    }
                }

                if !self.tabs[idx].in_private && !self.on_disk {
                    self.on_disk = true;
                    // The engine's own list of visited pages, now it can be reached.
                    self.prune_history();
                }
                if !self.restore_cookies(idx) {
                    self.open_wanted(idx);
                }
                self.sync_tab_memory();
                self.relayout();
                self.push_state();
            }
        }
    }

    /// Load what a tab was waiting to show.
    fn open_wanted(&mut self, idx: usize) {
        match self.tabs[idx].wants.clone() {
            Some(url) if url.is_empty() => self.show_new_tab(idx),
            Some(url) => self.load_wanted(idx, &url),
            None => {}
        }
    }

    fn wire_events(&self, wv: &ICoreWebView2, ctrl: &ICoreWebView2Controller, id: u64) {
        unsafe {
            // -- title
            let h = DocumentTitleChangedEventHandler::create(Box::new(move |sender, _a| {
                if let Some(sv) = sender {
                    let mut p = PWSTR::null();
                    if sv.DocumentTitle(&mut p).is_ok() {
                        let title = webview::take(p);
                        with_app(move |a| a.on_title(id, title));
                    }
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_DocumentTitleChanged(&h, &mut t);

            // -- url
            let h = SourceChangedEventHandler::create(Box::new(move |sender, _a| {
                if let Some(sv) = sender {
                    let mut p = PWSTR::null();
                    if sv.Source(&mut p).is_ok() {
                        let url = webview::take(p);
                        with_app(move |a| a.on_source(id, url));
                    }
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_SourceChanged(&h, &mut t);

            // -- history (back/forward buttons)
            let h = HistoryChangedEventHandler::create(Box::new(move |_s, _a| {
                with_app(move |a| a.push_state());
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_HistoryChanged(&h, &mut t);

            // -- navigation gate
            let h = NavigationStartingEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    let uri = if args.Uri(&mut p).is_ok() {
                        webview::take(p)
                    } else {
                        String::new()
                    };
                    // Filters do not apply here: opening a site from the address
                    // bar or a link is never an ad or tracker request.
                    let allowed = rc_core::is_allowed_navigation(&uri);
                    let to = uri.clone();
                    if allowed && with_app_value(|a| a.take_over(id, to)) == Some(true) {
                        let _ = args.SetCancel(true);
                        return Ok(());
                    }
                    if !allowed {
                        let _ = args.SetCancel(true);
                    }
                    let mut nav_id = 0u64;
                    let _ = args.NavigationId(&mut nav_id);
                    with_app(move |a| a.on_nav_starting(id, nav_id, uri, allowed));
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_NavigationStarting(&h, &mut t);

            // -- request-level ad/tracker blocking (WebView2 exposes this API)
            let env = self.env.clone();
            let _ = wv.AddWebResourceRequestedFilter(
                &HSTRING::from("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            );
            let h = WebResourceRequestedEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    let uri = match args.Request() {
                        Ok(req) if req.Uri(&mut p).is_ok() => webview::take(p),
                        _ => String::new(),
                    };
                    let blocked = with_app_value(|a| a.should_block_for(id, &uri)).unwrap_or(false);
                    if blocked {
                        if let Ok(resp) = env.CreateWebResourceResponse(
                            None,
                            403,
                            &HSTRING::from("Blocked"),
                            &HSTRING::new(),
                        ) {
                            let _ = args.SetResponse(&resp);
                        }
                    }
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_WebResourceRequested(&h, &mut t);

            // -- logins. Only here the page that is shown is the new one.
            let h = ContentLoadingEventHandler::create(Box::new(move |sender, _a| {
                if let Some(wv) = sender {
                    watch_passwords(&wv, id);
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_ContentLoading(&h, &mut t);

            // -- navigation finished
            let h = NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                // Again for pages that come back from the history cache.
                if let Some(wv) = sender {
                    watch_passwords(&wv, id);
                }
                let (ok, status, http, nav_id) = match &args {
                    Some(a) => {
                        let mut nav_id = 0u64;
                        let _ = a.NavigationId(&mut nav_id);
                        let mut http = 0i32;
                        if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                            let _ = a2.HttpStatusCode(&mut http);
                        }
                        let mut b = BOOL(0);
                        let _ = a.IsSuccess(&mut b);
                        let mut s = COREWEBVIEW2_WEB_ERROR_STATUS(0);
                        let _ = a.WebErrorStatus(&mut s);
                        // An HTTP error is still a page the server sent, often a
                        // useful one; only a missing response gets our own.
                        (b.as_bool() || http >= 400, s.0, http, nav_id)
                    }
                    None => (false, 0, 0, 0),
                };
                with_app(move |a| a.on_nav_completed(id, nav_id, ok, status, http));
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_NavigationCompleted(&h, &mut t);

            // -- target=_blank and window.open
            let h = NewWindowRequestedEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    let uri = match args.Uri(&mut p) {
                        Ok(()) => webview::take(p),
                        Err(_) => String::new(),
                    };
                    let mut wanted = BOOL(0);
                    let _ = args.IsUserInitiated(&mut wanted);
                    if !wanted.as_bool() || !rc_core::is_allowed_navigation(&uri) {
                        let _ = args.SetHandled(true);
                        with_app(move |a| {
                            a.notice = Some("Pop-up blocked".into());
                            a.push_state();
                        });
                        return Ok(());
                    }
                    let popup = match args.GetDeferral() {
                        Ok(deferral) => Some(Popup { args, deferral }),
                        Err(_) => {
                            let _ = args.SetHandled(true);
                            None
                        }
                    };
                    with_app(move |a| a.open_from(id, uri, popup));
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_NewWindowRequested(&h, &mut t);

            // -- sound starts or stops
            let h = IsDocumentPlayingAudioChangedEventHandler::create(Box::new(|_s, _a| {
                with_app(|a| a.push_state());
                Ok(())
            }));
            let mut t = 0i64;
            if let Ok(w8) = wv.cast::<ICoreWebView2_8>() {
                let _ = w8.add_IsDocumentPlayingAudioChanged(&h, &mut t);
            }

            // -- right-click on a link
            let env = self.env.clone();
            let h = ContextMenuRequestedEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    // Without our entry the engine's own menu still works.
                    let _ = offer_new_tab(&env, &args, id);
                }
                Ok(())
            }));
            let mut t = 0i64;
            if let Ok(w11) = wv.cast::<ICoreWebView2_11>() {
                let _ = w11.add_ContextMenuRequested(&h, &mut t);
            }

            // -- window.close() from a popup
            let h = WindowCloseRequestedEventHandler::create(Box::new(move |_s, _a| {
                with_app(move |a| a.close_tab(id));
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_WindowCloseRequested(&h, &mut t);

            // -- permissions: deny everything, like the Linux build
            // Deny unless the user has an explicit per-site allow rule.
            let h = PermissionRequestedEventHandler::create(Box::new(|_s, args| {
                if let Some(args) = args {
                    let mut p = PWSTR::null();
                    let uri = if args.Uri(&mut p).is_ok() {
                        webview::take(p)
                    } else {
                        String::new()
                    };
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND(0);
                    let _ = args.PermissionKind(&mut kind);
                    let allow = with_app_value(|a| {
                        features::site_decision(&a.sites, &uri, permission_name(kind)) == Some(true)
                    })
                    .unwrap_or(false);
                    let _ = args.SetState(if allow {
                        COREWEBVIEW2_PERMISSION_STATE_ALLOW
                    } else {
                        COREWEBVIEW2_PERMISSION_STATE_DENY
                    });
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_PermissionRequested(&h, &mut t);

            // -- downloads
            let h = DownloadStartingEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    // The destination must be set before this handler returns;
                    // when that is impossible the engine's own default applies.
                    with_app_value(|a| a.on_download(args));
                }
                Ok(())
            }));
            if let Ok(w4) = wv.cast::<ICoreWebView2_4>() {
                let mut t = 0i64;
                let _ = w4.add_DownloadStarting(&h, &mut t);
            }

            // -- renderer crash
            let h = ProcessFailedEventHandler::create(Box::new(move |_s, args| {
                let kind = failure_kind(args);
                with_app(move |a| a.on_process_failed(Some(id), kind));
                Ok(())
            }));
            let mut t = 0i64;
            let _ = wv.add_ProcessFailed(&h, &mut t);

            // -- keyboard
            let h = AcceleratorKeyPressedEventHandler::create(Box::new(move |_s, args| {
                if let Some(args) = args {
                    // Releasing a key reports it a second time.
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND(0);
                    let _ = args.KeyEventKind(&mut kind);
                    if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP
                        || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_UP
                    {
                        return Ok(());
                    }
                    let mut vk = 0u32;
                    let _ = args.VirtualKey(&mut vk);
                    if with_app_value(|a| a.on_key(vk)).unwrap_or(false) {
                        let _ = args.SetHandled(true);
                    }
                }
                Ok(())
            }));
            let mut t = 0i64;
            let _ = ctrl.add_AcceleratorKeyPressed(&h, &mut t);
        }
    }

    // --------------------------------------------------------------- scripts

    /// Per-site shield + EasyList-derived filter decision for a request URL.
    /// `site` is the requesting tab's document URL.
    fn should_block_for(&self, id: u64, uri: &str) -> bool {
        let site = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.url.as_str())
            .filter(|u| !u.is_empty() && !u.starts_with("about:"));
        is_blocked(
            &self.filters,
            &self.shields,
            site,
            uri,
            (self.prefs.block_ads, self.prefs.block_trackers),
        )
    }

    fn reinstall_scripts(&mut self, idx: usize) {
        let (Some(wv), id) = (
            self.tabs.get(idx).and_then(|t| t.webview.clone()),
            self.tabs.get(idx).map(|t| t.id).unwrap_or(0),
        ) else {
            return;
        };
        let old = std::mem::take(&mut self.tabs[idx].scripts);
        privacy::remove_scripts(&wv, &old);
        self.tabs[idx].script_gen += 1;
        let gen = self.tabs[idx].script_gen;

        if self.prefs.antifp {
            let js = privacy::antifp_js(self.seed, self.prefs.strict);
            privacy::add_script(&wv, &js, move |sid| {
                with_app(move |a| a.track_script(id, gen, sid))
            });
        }
        // Only the element hiding: requests are filtered in the engine here, so
        // the script's own fetch/XHR patches would just be something for a page
        // to trip over.
        if self.prefs.block_ads {
            let js = rc_core::filter::guard_js(&[], &self.shields, true, &self.filters.cosmetics);
            privacy::add_script(&wv, &js, move |sid| {
                with_app(move |a| a.track_script(id, gen, sid))
            });
        }
        if self.prefs.force_dark {
            privacy::add_script(&wv, &privacy::force_dark_js(), move |sid| {
                with_app(move |a| a.track_script(id, gen, sid))
            });
        }
        for us in store::load_userscripts() {
            privacy::add_script(&wv, &us.code, move |sid| {
                with_app(move |a| a.track_script(id, gen, sid))
            });
        }
    }

    fn track_script(&mut self, tab_id: u64, gen: u32, script_id: String) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if t.script_gen == gen {
                t.scripts.push(script_id);
            } else if let Some(wv) = &t.webview {
                // Replaced before its id arrived.
                privacy::remove_scripts(wv, &[script_id]);
            }
        }
    }

    // ------------------------------------------------------------- navigation

    /// Render one of the internal pages the GTK build also has
    /// (about:rustchrome-bookmarks / -extensions). `false`: no such page.
    fn show_internal_page(&mut self, idx: usize, which: &str) -> bool {
        let html = match which {
            "newtab" => {
                self.show_new_tab(idx);
                return true;
            }
            "bookmarks" => pages::bookmarks_html(&self.bookmarks),
            "extensions" => pages::extensions_html(
                &store::userscript_files(),
                &store::userscript_dir().to_string_lossy(),
            ),
            "privacy" => rc_core::dashboard::dashboard_html(&self.build_dashboard()),
            "setup" => rc_core::setup::setup_html(&self.prefs),
            _ => return false,
        };
        self.tabs[idx].is_new_tab = true;
        self.tabs[idx].wants = Some(format!("{INTERNAL}{which}"));
        self.tabs[idx].title = match which {
            "bookmarks" => "Bookmarks",
            "extensions" => "Userscripts",
            "setup" => "Set up Peramban Web",
            _ => "Privacy",
        }
        .to_string();
        self.show_own_page(idx, &html, String::new());
        self.push_state();
        true
    }

    /// Render a page of our own, showing `url` as its address.
    fn show_own_page(&mut self, idx: usize, html: &str, url: String) -> bool {
        self.leave_rust(idx);
        let Some(wv) = self.tabs.get(idx).and_then(|t| t.webview.clone()) else {
            self.need_view(idx);
            return false;
        };
        let t = &mut self.tabs[idx];
        t.failed = !url.is_empty();
        t.url = url.clone();
        t.own_url = Some(url);
        unsafe { wv.NavigateToString(&HSTRING::from(html)) }.is_ok()
    }

    fn finish_compat(&mut self) {
        let Some(path) = self.compat.clone() else {
            return;
        };
        let body = serde_json::json!({
            "total": self.compat_results.len(),
            "ok": self.compat_results.iter().filter(|r| r["ok"] == true).count(),
            "results": self.compat_results,
        });
        let _ = std::fs::write(
            path,
            serde_json::to_string_pretty(&body).unwrap_or_default(),
        );
        self.closing = true;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    /// The probe page publishes its report as the document title, so this needs
    /// no script evaluation and behaves identically on both shells.
    fn run_probe(&mut self) {
        let Some(path) = self.probe.clone() else {
            return;
        };
        let Some(wv) = self.tabs.first().and_then(|t| t.webview.clone()) else {
            return;
        };
        let mut p = PWSTR::null();
        let title = unsafe {
            if wv.DocumentTitle(&mut p).is_ok() {
                webview::take(p)
            } else {
                String::new()
            }
        };
        // The first completion is the blank page a controller starts on.
        if !title.starts_with('{') && !title.starts_with("FAIL") {
            return;
        }
        let _ = std::fs::write(&path, title);
        self.closing = true;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    /// Everything the dashboard shows comes from real state.
    fn build_dashboard(&self) -> Dashboard {
        let on = |b: bool| if b { "on" } else { "off" }.to_string();
        let strict = self.prefs.strict;
        let antifp = self.prefs.antifp;
        let protections = vec![
            Row {
                name: "User agent".into(),
                state: on(antifp),
                note: format!("engine setting, Chrome-like, Edg/ stripped; client hints disabled ({})", self.ua),
            },
            Row {
                name: "Canvas".into(),
                state: if antifp { "partial".into() } else { "off".into() },
                note: "per-session noise: same pixels within a session, different every launch".into(),
            },
            Row {
                name: "WebGL".into(),
                state: if !antifp { "off" } else if strict { "on" } else { "partial" }.into(),
                note: if strict {
                    "contexts denied".into()
                } else {
                    "context available, GPU vendor/renderer coerced".to_string()
                },
            },
            Row {
                name: "WebRTC".into(),
                state: if !antifp { "off" } else if strict { "on" } else { "partial" }.into(),
                note: if strict {
                    "API removed".into()
                } else {
                    "API available, relay-only candidates (no LAN address), non-proxied UDP blocked".to_string()
                },
            },
            Row {
                name: "Time zone".into(),
                state: on(antifp && strict),
                note: if antifp && strict {
                    "UTC, set in the engine: every way of reading the clock agrees".into()
                } else {
                    "your real zone; Strict mode uses UTC, which some sites refuse (YouTube)".into()
                },
            },
            Row {
                name: "Languages".into(),
                state: on(antifp),
                note: "en-US,en in script and in Accept-Language".into(),
            },
            Row {
                name: "Screen size".into(),
                state: "off".into(),
                note: "reported as-is: a pinned size would contradict the real window".into(),
            },
            Row {
                name: "Cookies / third-party storage".into(),
                state: "on".into(),
                note: "tracking prevention level: strict".into(),
            },
            Row {
                name: "Permissions".into(),
                state: "on".into(),
                note: "every request denied before a prompt is shown".into(),
            },
            Row {
                name: "DNS prefetch / preconnect".into(),
                state: "on".into(),
                note: "disabled at the engine".into(),
            },
            Row {
                name: "Hyperlink auditing (a ping)".into(),
                state: "on".into(),
                note: "disabled at the engine".into(),
            },
            Row {
                name: "Tracker blocking".into(),
                state: if self.prefs.block_trackers { "partial" } else { "off" }.into(),
                note: "EasyPrivacy-derived rules with per-site shield + WebView2 tracking prevention; no blocked count is exposed".into(),
            },
            Row {
                name: "Ad blocking".into(),
                state: if self.prefs.block_ads { "partial" } else { "off" }.into(),
                note: "EasyList-derived rules, opt-in; custom rules in filters.txt".into(),
            },
        ];

        Dashboard {
            engine: format!("WebView2 {}", self.runtime),
            session_mode: if self.prefs.keep_session {
                "persistent (data kept between launches)".into()
            } else {
                "in-private (nothing written to disk)".into()
            },
            settings: vec![
                ("Anti-fingerprinting".into(), on(antifp)),
                ("Strict mode".into(), on(strict)),
                ("Keep session data".into(), on(self.prefs.keep_session)),
                ("Search engine".into(), self.prefs.engine.clone()),
                ("Theme".into(), self.prefs.theme.clone()),
            ],
            protections,
            permissions: vec![
                "Microphone, Camera, Geolocation, Notifications".into(),
                "Sensors (ambient light, accelerometer, gyroscope, magnetometer)".into(),
                "Clipboard read, File read/write, Multiple automatic downloads".into(),
                "Autoplay, MIDI sysex, Window management, Unknown".into(),
            ],
            limitations: vec![
                "Not anonymity and not Tor. A page that runs JavaScript can still infer things about the machine.".into(),
                "WebGL and WebRTC cannot be switched off in the engine; they are coerced (Strict removes them in script).".into(),
                "Font metrics and the GPU model cannot be normalised.".into(),
                "The WebView2 runtime auto-updates, so the Chromium fingerprint surface can change without a Peramban Web release.".into(),
                "No blocker statistics: the engine does not report how many requests tracking prevention stopped.".into(),
            ],
        }
    }

    fn show_new_tab(&mut self, idx: usize) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        if t.webview.is_none() {
            t.wants = Some(String::new());
            t.url.clear();
            t.title = "New Tab".to_string();
            t.is_new_tab = true;
            self.leave_rust(idx);
            self.need_view(idx);
            return;
        }
        if let Some(first) = self.compat_queue.first().cloned() {
            self.compat_queue.remove(0);
            self.load_in(idx, &first);
            return;
        }
        let html = if self.probe.is_some() {
            rc_core::privacy::probe_html()
        } else {
            let (engine, label, template) = self.search();
            pages::new_tab_html(
                self.rust_mode(),
                &engine,
                &label,
                &template,
                &self.prefs.palette(),
            )
        };
        self.tabs[idx].wants = Some(String::new());
        self.tabs[idx].is_new_tab = true;
        self.tabs[idx].title = "New Tab".to_string();
        let ok = self.show_own_page(idx, &html, String::new());
        self.trace(&format!("tab {} new tab page: {ok:?}", self.tabs[idx].id));
    }

    fn load_in(&mut self, idx: usize, url: &str) {
        if let Some(which) = url.strip_prefix(INTERNAL) {
            if self.show_internal_page(idx, which) {
                return;
            }
        }
        if self.wants_rust(url) {
            self.load_rust(idx, url, Go::New);
        } else {
            self.load_webview(idx, url);
        }
    }

    // ------------------------------------------------------------ rust engine

    /// New pages open in the Rust engine.
    fn rust_mode(&self) -> bool {
        self.prefs.render_engine == "rust"
            && !self.smoke
            && self.probe.is_none()
            && self.compat.is_none()
    }

    fn wants_rust(&self, url: &str) -> bool {
        self.rust_mode()
            && (url.starts_with("https://") || url.starts_with("http://"))
            && (peramban_engine::page::try_all()
                || !rc_core::features::host_of(url).is_some_and(|h| needs_chromium(&h)))
    }

    /// Id, name and address of the search engine. The built-in ones turn away
    /// browsers they do not know, except for this version of DuckDuckGo.
    fn search(&self) -> (String, String, String) {
        let id = &self.prefs.engine;
        if self.rust_mode() && rc_core::SEARCH_ENGINES.iter().any(|e| e.0 == id) {
            let at = "https://html.duckduckgo.com/html/?q={q}";
            return ("ddg".into(), "DuckDuckGo".into(), at.into());
        }
        let label = self.prefs.engine_label().to_string();
        (id.clone(), label, self.prefs.template_for(id))
    }

    /// Create the webview of a tab that did without one so far.
    fn need_view(&mut self, idx: usize) {
        let t = &self.tabs[idx];
        if t.webview.is_none() && !t.asked {
            self.create_tab_view(t.id, t.in_private);
        }
    }

    /// WebView2 is going to show something in this tab.
    fn leave_rust(&mut self, idx: usize) {
        let Some(t) = self.tabs.get_mut(idx).filter(|t| t.rust_on) else {
            return;
        };
        if let Some(v) = &t.rust {
            v.close();
        }
        t.rust_on = false;
        t.loading = false;
        t.side = Side::Back(0);
        self.show_side(idx);
    }

    /// Show the side of the tab that is on, and keep the other one quiet.
    fn show_side(&mut self, idx: usize) {
        let t = &self.tabs[idx];
        if let Some(Ok(w8)) = t.webview.as_ref().map(|w| w.cast::<ICoreWebView2_8>()) {
            let _ = unsafe { w8.SetIsMuted(t.rust_on) };
        }
        self.sync_tab_memory();
        self.relayout();
    }

    /// The front page wants to open `uri`. `true` when that is done here.
    fn take_over(&mut self, id: u64, uri: String) -> bool {
        let front = |t: &&Tab| t.id == id && !t.rust_on && t.is_new_tab && t.title == "New Tab";
        if !self.tabs.iter().any(|t| front(&t)) {
            return false;
        }
        if let Some(engine) = uri.strip_prefix(pages::SWITCH) {
            if self.prefs.set_json("render_engine", &json!(engine)) {
                let _ = self.prefs.save();
                // Not while the page is still being told that it stays.
                with_app(|a| {
                    a.apply_pref_side_effects("render_engine");
                    a.push_state();
                });
            }
            return true;
        }
        if !self.wants_rust(&uri) {
            return false;
        }
        with_app(move |a| {
            if let Some(idx) = a.tabs.iter().position(|t| t.id == id) {
                a.load_rust(idx, &uri, Go::New);
                if idx == a.active {
                    a.focus_active_tab();
                }
            }
        });
        true
    }

    fn load_rust(&mut self, idx: usize, url: &str, go: Go) {
        let from = Start {
            url: url.to_string(),
            ..Start::default()
        };
        self.start_rust(idx, &from, go);
    }

    fn start_rust(&mut self, idx: usize, from: &Start, go: Go) {
        let url = from.url.as_str();
        let (id, hwnd) = (self.tabs[idx].id, self.hwnd);
        if self.tabs[idx].rust.is_none() {
            self.tabs[idx].rust = rustview::View::new(hwnd, id);
        }
        if self.tabs[idx].rust.is_none() {
            return self.load_webview(idx, url);
        }
        self.trace(&format!("tab {id} rust engine {url}"));
        if let Some(wv) = self.tabs[idx]
            .webview
            .as_ref()
            .filter(|_| !self.tabs[idx].rust_on)
        {
            let _ = unsafe { wv.Stop() };
        }
        let t = &mut self.tabs[idx];
        if t.side == Side::Forward && go == Go::New {
            if let Some(v) = &mut t.rust {
                v.forget();
            }
        }
        t.side = Side::Nowhere;
        t.rust_on = true;
        t.rust_sound = false;
        t.url = url.to_string();
        t.title = rc_core::features::host_of(url).unwrap_or_default();
        t.is_new_tab = false;
        t.failed = false;
        t.stopped = false;
        t.loading = true;
        t.own_url = None;
        t.wants = None;
        self.show_side(idx);
        self.apply_site_zoom(id);
        let zoom = self.tabs[idx].zoom;
        let (filters, shields) = (self.filters.clone(), self.shields.clone());
        let on = (self.prefs.block_ads, self.prefs.block_trackers);
        let block: peramban_engine::page::Blocker =
            Box::new(move |uri, site| is_blocked(&filters, &shields, Some(site), uri, on));
        let hidden = self.tabs[idx].incognito;
        let port = self.vpn.port();
        let o = peramban_engine::page::Options {
            proxy: port.map(|p| std::net::SocketAddr::from(([127, 0, 0, 1], p))),
            agent: rustview::AGENT.into(),
            block,
            cookies: self.jars[usize::from(hidden)].clone(),
            lazy: false,
        };
        let dark = self.prefs.is_dark();
        if let Some(v) = &mut self.tabs[idx].rust {
            v.set_zoom(zoom);
            v.load(hwnd, from, go, o, dark);
        }
        self.push_state();
    }

    /// Open `url` with WebView2, whatever the setting says.
    fn load_webview(&mut self, idx: usize, url: &str) {
        let Some(t) = self.tabs.get_mut(idx) else {
            return;
        };
        if !t.rust_on && !matches!(t.side, Side::Back(0)) {
            t.rust = None;
            t.side = Side::Nowhere;
        }
        self.leave_rust(idx);
        let Some(wv) = self.tabs[idx].webview.clone() else {
            self.tabs[idx].wants = Some(url.to_string());
            self.tabs[idx].url = url.to_string();
            self.need_view(idx);
            return;
        };
        self.tabs[idx].wants = Some(url.to_string());
        self.tabs[idx].url = url.to_string();
        self.tabs[idx].is_new_tab = false;
        self.tabs[idx].failed = false;
        self.tabs[idx].own_url = None;
        let hr = unsafe { wv.Navigate(&HSTRING::from(url)) };
        self.trace(&format!(
            "tab {} navigate {url}: {:?}",
            self.tabs[idx].id,
            hr.is_ok()
        ));
    }

    /// Load a page again that the Rust engine showed before, `step` from the
    /// current one.
    fn rust_step(&mut self, idx: usize, step: isize) -> bool {
        let url = self.tabs[idx].rust.as_ref().and_then(|v| v.url(step));
        let Some(url) = url.map(str::to_string) else {
            return false;
        };
        self.load_rust(idx, &url, Go::Step(step));
        true
    }

    /// Back or forward in the active tab, through the pages of both engines.
    fn go(&mut self, back: bool) {
        let idx = self.active;
        let Some(t) = self.tabs.get(idx) else { return };
        if t.rust_on {
            if !self.rust_step(idx, if back { -1 } else { 1 })
                && back
                && has_webview(&self.tabs[idx])
            {
                self.leave_rust(idx);
                self.tabs[idx].side = Side::Forward;
                self.restore_address(idx);
                if self.tabs[idx].is_new_tab {
                    self.show_new_tab(idx);
                } else if let Some(wv) = self.tabs[idx].webview.clone() {
                    let mut p = PWSTR::null();
                    if unsafe { wv.DocumentTitle(&mut p) }.is_ok() {
                        let title = unsafe { webview::take(p) };
                        self.on_title(self.tabs[idx].id, title);
                    }
                }
                self.focus_active_tab();
            }
        } else if matches!(
            (t.side, back),
            (Side::Back(_), true) | (Side::Forward, false)
        ) {
            self.rust_step(idx, 0);
            self.focus_active_tab();
        } else {
            self.with_active(|wv| unsafe {
                let _ = if back { wv.GoBack() } else { wv.GoForward() };
            });
        }
        self.push_state();
    }

    /// Open pages with `engine` from now on, beginning with this one.
    fn set_engine(&mut self, engine: &str) {
        if self.prefs.render_engine != engine
            && self.prefs.set_json("render_engine", &json!(engine))
        {
            let _ = self.prefs.save();
            self.apply_pref_side_effects("render_engine");
        }
        let on = self.tabs.get(self.active).map(|t| t.rust_on);
        if on == Some(engine != "rust") {
            self.switch_page();
        }
        self.push_state();
    }

    /// Show the page of the active tab with the other engine.
    fn switch_page(&mut self) {
        let idx = self.active;
        let Some(t) = self.tabs.get(idx).filter(|t| is_web_url(&t.url)) else {
            return;
        };
        let url = t.url.clone();
        if t.rust_on {
            self.load_webview(idx, &url);
        } else if self.wants_rust(&url) {
            self.load_rust(idx, &url, Go::New);
        }
        self.focus_active_tab();
        self.push_state();
    }

    pub fn on_rust_act(&mut self, id: u64, act: Act) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id && t.rust_on) else {
            return;
        };
        match act {
            Act::Open(url) => {
                let page = |u: &str| u.split('#').next().unwrap_or(u).to_string();
                let t = &mut self.tabs[idx];
                match url.split_once('#') {
                    Some((to, name)) if to == page(&t.url) && !t.failed => {
                        if let Some(v) = &mut t.rust {
                            v.jump(name);
                            v.set_url(&url);
                        }
                        t.url = url;
                        self.push_state();
                    }
                    _ => self.load_in(idx, &url),
                }
            }
            Act::OpenBehind(url) => self.open_behind(id, url),
            Act::Switch => self.switch_page(),
            Act::Back => self.go(true),
            Act::Reload => self.reload_active(),
        }
    }

    fn on_rust_events(&mut self) {
        use peramban_engine::page::Event;
        let mut news = false;
        for (id, load, event) in rustview::take_events() {
            let Some(idx) = self.tabs.iter().position(|t| {
                t.id == id && t.rust_on && t.rust.as_ref().is_some_and(|v| v.is_current(load))
            }) else {
                continue;
            };
            let t = &mut self.tabs[idx];
            let Some(v) = &mut t.rust else { continue };
            news |= !matches!(
                event,
                Event::Frame(..) | Event::Bar(..) | Event::Picture(..)
            );
            match event {
                Event::Picture(n, p) => v.picture(n, p),
                Event::Frame(n, p) => v.film(n, p),
                Event::Bar(n, b) => v.bar(n, b),
                Event::Sound(on) => t.rust_sound = on,
                Event::Address(url) => {
                    v.set_url(&url);
                    t.url = url;
                    self.apply_site_zoom(id);
                }
                Event::Scene(scene, done) => {
                    let title = match scene.title.as_str() {
                        "" => t.title.clone(),
                        title => title.to_string(),
                    };
                    v.set_scene(scene, done);
                    let first = std::mem::replace(&mut t.loading, !done) && done;
                    self.set_page_title(id, title);
                    if first {
                        self.trace(&format!("tab {id} rust engine done"));
                        self.remember_visit(idx, false);
                        self.persist_session();
                    }
                }
                Event::Go(from, true) => self.open_from(id, from.url, None),
                Event::Go(from, false) => {
                    if self.wants_rust(&from.url) {
                        self.start_rust(idx, &from, Go::New);
                    } else {
                        self.load_in(idx, &from.url);
                    }
                }
                Event::Scroll(x, y) => v.scrolled(x, y),
                Event::Typing(on) => v.set_typing(on),
                Event::Choose(node, x, y, list, now) => v.choose((node, x, y, list, now)),
                Event::History(n) if idx == self.active => self.go(n < 0),
                Event::History(_) => {}
                Event::Copy(text) => {
                    passwords::copy(self.hwnd, &text);
                }
                Event::Better if peramban_engine::page::try_all() => {}
                // A video, for example.
                Event::Better => {
                    let url = t.url.clone();
                    // A page that was never shown is no step to go back to.
                    let gone = !v.has_scene() && !v.drop_current();
                    self.trace(&format!("tab {id} goes on with webview2: {url}"));
                    self.load_webview(idx, &url);
                    if gone {
                        self.tabs[idx].side = Side::Nowhere;
                    }
                }
                // A download or a PDF, for example.
                Event::Other(url) => {
                    let more = v.drop_current();
                    self.load_webview(idx, &url);
                    if !more {
                        self.tabs[idx].side = Side::Nowhere;
                    }
                }
                Event::Failed(url, why) => {
                    let html = pages::error_html(
                        "This site can\u{2019}t be reached",
                        &url,
                        &why,
                        &self.prefs.palette(),
                    );
                    v.show_own(html, &url);
                    t.url = url;
                    t.failed = true;
                    t.loading = false;
                    self.trace(&format!("tab {id} rust engine failed: {why}"));
                }
            }
        }
        // Not for every frame of a video.
        if news {
            self.push_state();
        }
    }

    pub fn zoom_by(&mut self, by: f64) {
        let base = self.tabs.get(self.active).map_or(1.0, |t| t.zoom);
        self.set_zoom(base + by);
    }

    /// A cancelled navigation leaves the tab on about:blank. Re-issue the
    /// intended target a bounded number of times.
    fn retry_navigation(&mut self, idx: usize) {
        let wants = self.tabs[idx].wants.clone();
        let Some(target) = wants else { return };
        if self.tabs[idx].retries >= 2 {
            self.trace(&format!(
                "tab {} giving up after 2 retries",
                self.tabs[idx].id
            ));
            return;
        }
        self.tabs[idx].retries += 1;
        self.trace(&format!(
            "tab {} retry {}: {:?}",
            self.tabs[idx].id, self.tabs[idx].retries, target
        ));
        if target.is_empty() {
            self.show_new_tab(idx);
        } else {
            if let t @ Side::Back(_) = &mut self.tabs[idx].side {
                *t = Side::Back(0);
            }
            self.load_wanted(idx, &target);
        }
    }

    /// What WebView2 was asked to show, also when new pages go to the other
    /// engine by now.
    fn load_wanted(&mut self, idx: usize, url: &str) {
        if url.starts_with(INTERNAL) {
            self.load_in(idx, url);
        } else {
            self.load_webview(idx, url);
        }
    }

    fn reload_active(&mut self) {
        let idx = self.active;
        let Some(t) = self.tabs.get(idx) else { return };
        if t.rust_on {
            self.rust_step(idx, 0);
        } else if t.failed {
            let url = t.url.clone();
            self.load_webview(idx, &url);
        } else if let Some(wv) = &t.webview {
            unsafe {
                let _ = wv.Reload();
            }
        }
        self.push_state();
    }

    fn stop_active(&mut self) {
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.stopped = true;
            if let Some(v) = t.rust.as_ref().filter(|_| t.rust_on) {
                v.stop();
                t.loading = false;
                return self.push_state();
            }
        }
        self.with_active(|wv| unsafe {
            let _ = wv.Stop();
        });
    }

    /// Show the address of the page that is really there, after a navigation
    /// that left it in place (a download, a cancelled load).
    fn restore_address(&mut self, idx: usize) {
        let t = &mut self.tabs[idx];
        let Some(wv) = &t.webview else { return };
        let mut p = PWSTR::null();
        let source = match unsafe { wv.Source(&mut p) } {
            Ok(()) => unsafe { webview::take(p) },
            Err(_) => return,
        };
        if is_own_address(&source) {
            t.url.clear();
            t.is_new_tab = true;
        } else {
            t.url = source;
            t.is_new_tab = false;
        }
    }

    pub fn navigate_active(&mut self, input: &str) {
        let url = rc_core::normalize_with(input, &self.search().2);
        if url.is_empty() {
            return;
        }
        let idx = self.active;
        if let Some(t) = self.tabs.get(idx) {
            if t.webview.is_none() && !self.wants_rust(&url) && t.asked {
                if let Some(t) = self.tabs.get_mut(idx) {
                    t.wants = Some(url);
                }
                return;
            }
        }
        self.load_in(idx, &url);
        if self.tabs[idx].rust_on {
            self.focus_active_tab();
        }
        self.push_state();
    }

    /// The webview of this tab is hidden; what it still reports does not count.
    fn is_hidden_side(&self, id: u64) -> bool {
        self.tabs.iter().any(|t| t.id == id && t.rust_on)
    }

    fn on_nav_starting(&mut self, id: u64, nav_id: u64, uri: String, allowed: bool) {
        self.trace(&format!(
            "tab {id} nav starting: allowed={allowed} uri={uri:?}"
        ));
        // A cancelled navigation (mailto:, an app link) leaves the page alone.
        if !allowed {
            if uri.starts_with("pritunl://") || uri.starts_with("pritunls://") {
                self.vpn_offer = Some(uri);
                self.push_state();
            }
            return;
        }
        if self.is_hidden_side(id) {
            return;
        }
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            match t.side {
                Side::Back(0) => t.side = Side::Back(nav_id),
                Side::Back(n) if n == nav_id => {}
                // Going on from the front page, or showing it again.
                Side::Forward if is_own_address(&uri) => {}
                _ => {
                    t.side = Side::Nowhere;
                    t.rust = None;
                }
            }
            t.loading = true;
            t.nav_id = nav_id;
            t.stopped = false;
            if !is_own_address(&uri) {
                t.url = uri;
                t.is_new_tab = false;
                t.failed = false;
                t.own_url = None;
            } else if let Some(url) = t.own_url.take() {
                t.url = url;
            } else if uri != "about:blank" {
                // Back or forward to one of our own pages.
                t.url.clear();
                t.is_new_tab = true;
                t.failed = false;
            }
        }
        self.push_state();
    }

    fn on_source(&mut self, id: u64, uri: String) {
        if self.is_hidden_side(id) {
            return;
        }
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            let t = &mut self.tabs[idx];
            if !is_own_address(&uri) {
                t.url = uri;
                t.is_new_tab = false;
                // Sites like YouTube change pages without loading one.
                if !t.loading {
                    self.remember_visit(idx, true);
                }
            }
        }
        self.apply_site_zoom(id);
        self.persist_session();
        self.push_state();
    }

    fn on_title(&mut self, id: u64, title: String) {
        if !self.is_hidden_side(id) {
            self.set_page_title(id, title);
        }
    }

    fn set_page_title(&mut self, id: u64, title: String) {
        let mut active_title = None;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.title = title;
            // Only the title the page starts with: some keep changing theirs.
            if let Some(v) = t.visit.as_ref().filter(|v| v.url == t.url) {
                if history::now().saturating_sub(v.time) < 10_000 {
                    self.history.set_title(v.time, &t.title);
                }
            }
        }
        if self.tabs.get(self.active).map(|t| t.id) == Some(id) {
            active_title = self.tabs.get(self.active).map(|t| t.title.clone());
        }
        if let Some(title) = active_title {
            let title = if title.is_empty() {
                "Peramban Web".to_string()
            } else {
                format!("{title} - Peramban Web")
            };
            window::set_title(self.hwnd, &title);
        }
        self.push_state();
    }

    fn on_nav_completed(&mut self, id: u64, nav_id: u64, ok: bool, status: i32, http: i32) {
        self.trace(&format!(
            "tab {id} nav completed: ok={ok} status={status} http={http}"
        ));
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        // The initial about:blank, or a load replaced by a newer one.
        if self.tabs[idx].nav_id != nav_id || self.tabs[idx].rust_on {
            return;
        }
        self.tabs[idx].loading = false;
        // WebView2 cancels the initial about:blank navigation when a controller
        // is created and we immediately load a page. That is not a failure, and
        // it must not produce an error page or fail the smoke test.
        let canceled = status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0;
        // What a navigation ends with when it turns into a download.
        let downloaded = status == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0;
        if ok {
            self.tabs[idx].wants = None;
            self.tabs[idx].retries = 0;
            if http < 400 {
                self.remember_visit(idx, false);
            }
        } else if canceled && self.tabs[idx].wants.is_some() && !self.tabs[idx].stopped {
            self.retry_navigation(idx);
        } else {
            self.tabs[idx].wants = None;
            let url = self.tabs[idx].url.clone();
            if (canceled || downloaded) && matches!(self.tabs[idx].side, Side::Back(_)) {
                // A download started from a page of the Rust engine.
                self.rust_step(idx, 0);
            } else if canceled || downloaded {
                self.restore_address(idx);
            } else if !url.is_empty() {
                let html = pages::error_html(
                    "This site can\u{2019}t be reached",
                    &url,
                    &format!(
                        "Network error (status {status}). Check the address, or your network \
                         connection, then try again."
                    ),
                    &self.prefs.palette(),
                );
                self.show_own_page(idx, &html, url);
            }
        }
        if idx != self.active {
            self.suspend_tab(idx);
        }
        if ok && id == self.tabs.first().map(|t| t.id).unwrap_or(0) {
            if let (Some(start), Ok(path)) =
                (STARTUP.get(), std::env::var("RUSTCHROME_STARTUP_LOG"))
            {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(f, "startup_ms={}", start.elapsed().as_millis());
                }
            }
        }
        if self.smoke && id == self.tabs.first().map(|t| t.id).unwrap_or(0) && (ok || !canceled) {
            // Report whether the HTML chrome ever talked to us: if it did not,
            // the window has no controls even though every WebView2 call
            // succeeded. Gated behind an env var until the UI is confirmed to
            // render on a real desktop, so packaging still runs.
            self.trace(&format!(
                "ui messages: {} deferred: {} bounds_failures: {}",
                self.ui_msgs,
                DEFERRED_MESSAGES.load(std::sync::atomic::Ordering::Relaxed),
                BOUNDS_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
            ));
            let strict_ui = std::env::var("RUSTCHROME_STRICT_UI").is_ok();
            self.finish_smoke(ok && (!strict_ui || self.ui_msgs > 0), status);
        }
        if self.compat.is_some() && !canceled && id == self.tabs.first().map(|t| t.id).unwrap_or(0)
        {
            let url = self.tabs.first().map(|t| t.url.clone()).unwrap_or_default();
            let title = self
                .tabs
                .first()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            let elapsed = STARTUP
                .get()
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            self.compat_results.push(serde_json::json!({
                "url": url,
                "title": title,
                "ok": ok,
                "status": status,
                "elapsed_ms": elapsed,
            }));
            if let Some(next) = self.compat_queue.first().cloned() {
                self.compat_queue.remove(0);
                self.load_in(0, &next);
            } else {
                self.finish_compat();
            }
            self.push_state();
            return;
        }
        if ok
            && self.probe.is_some()
            && id == self.tabs.first().map(|t| t.id).unwrap_or(0)
            && !self.closing
        {
            self.run_probe();
        }
        self.push_state();
    }

    /// `id` is the tab that reported it, `None` the browser's own UI. Only two
    /// kinds need us: the engine restarts its GPU and utility processes itself.
    fn on_process_failed(&mut self, id: Option<u64>, kind: COREWEBVIEW2_PROCESS_FAILED_KIND) {
        self.trace(&format!("process failed: tab={id:?} kind={}", kind.0));
        if self.closing {
            return;
        }
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
            // Every webview reports this one.
            if !self.recovering {
                self.recovering = true;
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_RECOVER_ENGINE, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
            return;
        }
        let Some(id) = id else {
            if self.note_crash() {
                if let Some(ch) = &self.chrome {
                    chrome::load(&ch.webview);
                }
            }
            return;
        };
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let t = &mut self.tabs[idx];
        if t.rust_on {
            return;
        }
        t.loading = false;
        t.wants = None;
        t.title = "Page crashed".to_string();
        let url = t.url.clone();
        if url.is_empty() {
            self.show_new_tab(idx);
        } else {
            let html = pages::error_html(
                "This page crashed",
                &url,
                "Reload to open it again.",
                &self.prefs.palette(),
            );
            self.show_own_page(idx, &html, url);
        }
        self.push_state();
    }

    /// Record a crash we are about to recover from. Gives up, with a message,
    /// when they follow each other too quickly for recovery to help.
    fn note_crash(&mut self) -> bool {
        self.crashes
            .retain(|t| t.elapsed() < Duration::from_secs(60));
        self.crashes.push(Instant::now());
        if self.crashes.len() > 3 {
            self.closing = true;
            self.fatal("The browser engine keeps crashing.");
            return false;
        }
        true
    }

    /// Reattach the UI and every tab to a new engine.
    fn rebuild(&mut self, env: ICoreWebView2Environment) {
        self.clearing = None;
        self.env = env;
        self.recovering = false;
        self.ext_synced = false;
        self.chrome = None;
        if !self.create_chrome() {
            return;
        }
        for idx in 0..self.tabs.len() {
            let t = &mut self.tabs[idx];
            t.controller = None;
            t.webview = None;
            t.scripts.clear();
            t.popup = None;
            t.loading = false;
            t.retries = 0;
            t.asked = false;
            if t.rust_on {
                // Through the VPN from now on, if that is why.
                self.rust_step(idx, 0);
                continue;
            }
            t.wants = Some(t.url.clone());
            let (id, in_private) = (t.id, t.in_private);
            self.create_tab_view(id, in_private);
        }
    }

    /// Background tabs are hidden, lowered to WebView2's low-memory target and
    /// suspended; the active tab is resumed and restored to normal memory first.
    /// Together this is the Chrome-style tab memory saver.
    fn sync_tab_memory(&mut self) {
        for i in 0..self.tabs.len() {
            if i != self.active || self.tabs[i].rust_on {
                self.suspend_tab(i);
                continue;
            }
            let tab = &self.tabs[i];
            let (Some(ctrl), Some(wv)) = (tab.controller.clone(), tab.webview.clone()) else {
                continue;
            };
            unsafe {
                if let Ok(w3) = wv.cast::<ICoreWebView2_3>() {
                    let _ = w3.Resume();
                }
                if let Ok(w19) = wv.cast::<ICoreWebView2_19>() {
                    let _ = w19
                        .SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
                }
                let _ = ctrl.SetIsVisible(true);
            }
        }
    }

    /// Hide a background tab and put it to sleep, unless that would cut off a
    /// load, music, or a popup that talks to it.
    fn suspend_tab(&self, idx: usize) {
        let tab = &self.tabs[idx];
        let (Some(ctrl), Some(wv)) = (&tab.controller, &tab.webview) else {
            return;
        };
        unsafe {
            let _ = ctrl.SetIsVisible(false);
            let has_popup = self.tabs.iter().any(|t| t.opener == Some(tab.id));
            if tab.loading || tab.wants.is_some() || (tab.is_playing() && !tab.rust_on) || has_popup
            {
                return;
            }
            if let Ok(w19) = wv.cast::<ICoreWebView2_19>() {
                let _ = w19.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            }
            if let Ok(w3) = wv.cast::<ICoreWebView2_3>() {
                let h = TrySuspendCompletedHandler::create(Box::new(|_hr, _ok| Ok(())));
                let _ = w3.TrySuspend(&h);
            }
        }
    }

    fn activate(&mut self, id: u64) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.active = idx;
        self.sync_tab_memory();
        if let Some(z) = self.tabs.get(idx).map(|t| t.zoom) {
            if let Some(c) = self.tabs[idx].controller.clone() {
                unsafe {
                    let _ = c.SetZoomFactor(z);
                }
            }
        }
        self.relayout();
        self.push_state();
    }

    fn close_tab(&mut self, id: u64) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.tabs.remove(idx);
        let focused = tab.rust.as_ref().is_some_and(|v| v.has_focus());
        if !tab.url.is_empty() && !tab.incognito {
            self.session.push_closed(&tab.url);
        }
        if tab.incognito && !self.tabs.iter().any(|t| t.incognito) {
            self.jars[1].clear();
        }
        if let Some(c) = &tab.controller {
            unsafe {
                let _ = c.Close();
            }
        }
        if self.tabs.is_empty() {
            self.active = 0;
            self.new_tab(None, true);
        } else {
            // Tabs after the closed one moved down by one.
            if idx < self.active || self.active >= self.tabs.len() {
                self.active -= 1;
            }
            let id = self.tabs[self.active].id;
            self.activate(id);
            if focused {
                self.focus_active_tab();
            }
        }
        self.persist_session();
        self.push_state();
    }

    fn reopen_closed(&mut self) {
        if let Some(url) = self.session.take_closed() {
            self.new_tab(Some(url), true);
        }
    }

    fn cycle_tab(&mut self, delta: i32) {
        if self.tabs.len() < 2 {
            return;
        }
        let n = self.tabs.len() as i32;
        let mut i = self.active as i32 + delta;
        if i < 0 {
            i = n - 1;
        }
        if i >= n {
            i = 0;
        }
        let id = self.tabs[i as usize].id;
        self.activate(id);
    }

    // ------------------------------------------------------------------- zoom

    fn apply_site_zoom(&mut self, id: u64) {
        let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let Some(host) = rc_core::features::host_of(&t.url) else {
            return;
        };
        // Without a remembered zoom the previous site's must not carry over.
        let z = self.zooms.get(&host).copied().unwrap_or(self.prefs.zoom);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            if t.zoom != z {
                t.zoom = z;
                if let Some(v) = &t.rust {
                    v.set_zoom(z);
                }
                if let Some(c) = &t.controller {
                    unsafe {
                        let _ = c.SetZoomFactor(z);
                    }
                }
            }
        }
    }

    fn set_zoom(&mut self, z: f64) {
        let z = z.clamp(0.25, 5.0);
        self.prefs.zoom = z;
        let _ = self.prefs.save();
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.zoom = z;
            if let Some(v) = &t.rust {
                v.set_zoom(z);
            }
            if !t.incognito {
                rc_core::filter::remember_zoom(&mut self.zooms, &t.url, z);
                let _ = rc_core::filter::save_zooms(&self.zooms);
            }
            if let Some(c) = &t.controller {
                unsafe {
                    let _ = c.SetZoomFactor(z);
                }
            }
        }
        self.push_state();
    }

    // -------------------------------------------------------------------- find

    /// `back`: `None` starts a new search, otherwise step to the next or
    /// previous match.
    fn find(&mut self, text: String, back: Option<bool>) {
        if let Some(v) = self.active_rust() {
            let (count, index) = v.find(&text, back);
            self.find_last = text;
            self.on_find_result(count, index);
            return;
        }
        let Some(wv) = self.tabs.get(self.active).and_then(|t| t.webview.clone()) else {
            return;
        };
        self.find_last = text.clone();
        let js = build_find_js(&text, self.prefs.find_case, back);
        unsafe {
            let h = ExecuteScriptCompletedHandler::create(Box::new(move |hr, result: String| {
                if hr.is_ok() {
                    if let Ok(v) = serde_json::from_str::<Value>(&result) {
                        let count = v.get("count").and_then(|c| c.as_i64()).unwrap_or(0) as i32;
                        let index = v.get("index").and_then(|c| c.as_i64()).unwrap_or(0) as i32;
                        with_app(move |a| a.on_find_result(count, index));
                    }
                }
                Ok(())
            }));
            let _ = wv.ExecuteScript(&HSTRING::from(js), &h);
        }
    }

    fn active_rust(&self) -> Option<&rustview::View> {
        let t = self.tabs.get(self.active).filter(|t| t.rust_on)?;
        t.rust.as_ref()
    }

    fn on_find_result(&mut self, count: i32, index: i32) {
        self.find_count = count;
        self.find_index = index;
        self.push_state();
    }

    fn close_find(&mut self) {
        self.find_open = false;
        self.find_count = 0;
        self.find_index = 0;
        self.find_last.clear();
        if let Some(v) = self.active_rust() {
            v.find("", None);
        }
        if let Some(wv) = self.tabs.get(self.active).and_then(|t| t.webview.clone()) {
            unsafe {
                let _ = wv.ExecuteScript(
                    &HSTRING::from(
                        "try{CSS.highlights.delete('rc-find');delete window.__rcFind}catch(e){}",
                    ),
                    &ExecuteScriptCompletedHandler::create(Box::new(|_h, _r: String| Ok(()))),
                );
            }
        }
        self.push_state();
    }

    // -------------------------------------------------------------- bookmarks

    fn toggle_bookmark(&mut self) {
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let url = t.url.clone();
        if url.is_empty() || t.is_new_tab {
            return;
        }
        let title = if t.title.is_empty() {
            url.clone()
        } else {
            t.title.clone()
        };
        if let Some(pos) = self.bookmarks.iter().position(|b| b.url == url) {
            self.bookmarks.remove(pos);
        } else {
            self.bookmarks.push(Bookmark { title, url });
        }
        let _ = store::save_bookmarks(&self.bookmarks);
        self.push_state();
    }

    // ---------------------------------------------------------------- history

    /// Only what a Standard Session may keep: nothing from private or incognito
    /// tabs, and nothing once the next close is going to wipe the data anyway.
    fn remember_visit(&mut self, idx: usize, in_page: bool) {
        let t = &mut self.tabs[idx];
        if t.in_private
            || t.incognito
            || t.failed
            || t.is_new_tab
            || !is_web_url(&t.url)
            || !self.prefs.keep_session
            || self.prefs.history_days == 0
        {
            return;
        }
        let now = history::now();
        let page = |u: &str| u.split('#').next().unwrap_or(u).to_string();
        let mut again = None;
        if let Some(v) = &t.visit {
            let ago = now.saturating_sub(v.time);
            // A reload, or a jump within the page.
            if page(&v.url) == page(&t.url) && ago < 300_000 {
                return;
            }
            // An address in motion, such as a map being dragged.
            again = (in_page && v.in_page && ago < 1500).then_some(v.time);
        }
        let time = match again {
            Some(time) => self.history.replace(time, &t.url, &t.title),
            None => self.history.add(now, &t.url, &t.title),
        };
        t.visit = Some(Visited {
            time,
            url: t.url.clone(),
            in_page,
        });
        if self.history_pruned.elapsed() > Duration::from_secs(3600) {
            self.prune_history();
        }
    }

    /// Delete what is older than the user wants, also from the engine's own list.
    fn prune_history(&mut self) {
        self.history_pruned = Instant::now();
        let now = history::now();
        let days = self.prefs.history_days;
        self.history.prune(days, now);
        let to = history::cutoff(days, now) as f64 / 1000.0;
        for p in self.profiles() {
            let done = ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(())));
            let _ = unsafe {
                p.ClearBrowsingDataInTimeRange(
                    COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY,
                    0.0,
                    to,
                    &done,
                )
            };
        }
    }

    fn send_history(&self) {
        let Some(ch) = &self.chrome else { return };
        let list: Vec<Value> = self
            .history
            .visits()
            .map(|v| json!([v.time, v.url, v.title]))
            .collect();
        chrome::post(&ch.webview, &json!({ "history": list }).to_string());
    }

    /// Open one of the UI's panels from a keyboard shortcut in a page.
    fn open_panel(&self, which: &str) {
        let Some(ch) = &self.chrome else { return };
        let _ = unsafe {
            ch.controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
        };
        chrome::post(&ch.webview, &json!({ "open": which }).to_string());
    }

    /// `what`: `hours` back from now (0 for everything) and which kinds of data.
    fn clear_data(&mut self, what: &Value) {
        let on = |k: &str| what[k].as_bool() == Some(true);
        let hours = what["hours"].as_u64().unwrap_or(0);
        let from = match hours {
            0 => 0,
            h => history::now().saturating_sub(h.saturating_mul(3_600_000)),
        };
        let mut kinds = 0;
        if on("history") {
            kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY.0;
            self.history.remove(from, u64::MAX, None);
            // These carry no time, so they all go.
            self.session.closed.clear();
            let _ = self.session.save();
        }
        if on("cookies") {
            kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_SITE.0;
            self.cookies.clear();
            self.jars.iter().for_each(|j| j.clear());
        }
        if on("cache") {
            kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0;
        }
        if kinds == 0 {
            return;
        }
        self.notice = None;
        self.clearing = Some(Clear {
            from,
            kinds: COREWEBVIEW2_BROWSING_DATA_KINDS(kinds),
        });
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLEAR_DATA, WPARAM(0), LPARAM(0));
        }
        self.push_state();
    }

    fn data_cleared(&mut self, ok: bool) {
        self.clearing = None;
        self.notice = Some(
            if ok {
                "Browsing data deleted"
            } else {
                "Some browsing data could not be deleted. Close other tabs and try again."
            }
            .into(),
        );
        self.push_state();
        self.send_history();
    }

    // -------------------------------------------------------------- downloads

    fn on_download(&mut self, args: ICoreWebView2DownloadStartingEventArgs) {
        let mut uri = String::new();
        unsafe {
            if let Ok(op) = args.DownloadOperation() {
                let mut p = PWSTR::null();
                if op.Uri(&mut p).is_ok() {
                    uri = webview::take(p);
                }
            }
        }
        if uri.is_empty() {
            uri = self
                .tabs
                .get(self.active)
                .map(|t| t.url.clone())
                .unwrap_or_default();
        }
        let name = downloads::suggested_name(&args, &uri);
        self.drop_restarted(&uri);
        // A running download may not have created its file yet.
        let running: Vec<&str> = self
            .downloads
            .iter()
            .filter(|d| d.state == "progressing")
            .map(|d| d.path.as_str())
            .collect();
        let dest = downloads::unique_path(&downloads::downloads_dir(), &name, &running);
        let dest_str = dest.to_string_lossy().to_string();

        unsafe {
            if args
                .SetResultFilePath(&HSTRING::from(dest_str.as_str()))
                .is_err()
            {
                let _ = args.SetCancel(true);
                return;
            }
            let _ = args.SetHandled(true);
        }

        let id = self.next_dl;
        self.next_dl += 1;
        self.downloads.insert(
            0,
            downloads::Item {
                id,
                name: dest
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| name.clone()),
                path: dest_str,
                uri,
                state: "progressing".into(),
                received: 0,
                began: false,
                total: 0,
            },
        );

        // Attach progress/state reporting.
        unsafe {
            if let Ok(op) = args.DownloadOperation() {
                self.dl_ops.push((id, op.clone()));
                let h = webview2_com::BytesReceivedChangedEventHandler::create(Box::new(
                    move |sender, _a| {
                        if let Some(op) = sender {
                            let mut got = 0i64;
                            let mut total = 0i64;
                            let _ = op.BytesReceived(&mut got);
                            let _ = op.TotalBytesToReceive(&mut total);
                            with_app(move |a| a.download_progress(id, got, total));
                        }
                        Ok(())
                    },
                ));
                let mut t = 0i64;
                let _ = op.add_BytesReceivedChanged(&h, &mut t);

                let h =
                    webview2_com::StateChangedEventHandler::create(Box::new(move |sender, _a| {
                        if let Some(op) = sender {
                            let mut st = COREWEBVIEW2_DOWNLOAD_STATE(0);
                            let _ = op.State(&mut st);
                            let mut why = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON(0);
                            let _ = op.InterruptReason(&mut why);
                            let mut got = 0i64;
                            let _ = op.BytesReceived(&mut got);
                            let state = downloads::map_state(st, why);
                            with_app(move |a| a.download_state(id, got, state));
                        }
                        Ok(())
                    }));
                let mut t = 0i64;
                let _ = op.add_StateChanged(&h, &mut t);
            }
        }
        self.push_state();
    }

    /// When a connection breaks and the server cannot resume, the engine starts
    /// the file over as a new download. The old one falls back to zero bytes and
    /// is never reported on again, so the new one takes its place in the list.
    fn drop_restarted(&mut self, uri: &str) {
        let ops = &self.dl_ops;
        let over = |d: &downloads::Item| {
            d.uri == uri
                && d.began
                && d.state == "progressing"
                && ops
                    .iter()
                    .rfind(|(id, _)| *id == d.id)
                    .is_some_and(|(_, op)| {
                        let mut got = -1i64;
                        unsafe { op.BytesReceived(&mut got) }.is_ok() && got == 0
                    })
        };
        let old: Vec<u64> = self
            .downloads
            .iter()
            .filter(|d| over(d))
            .map(|d| d.id)
            .collect();
        self.downloads.retain(|d| !old.contains(&d.id));
        // Letting go of the old operation now would stop the new one's reports, so
        // it is kept under the new id until that one ends.
        let next = self.next_dl;
        for (id, _) in self.dl_ops.iter_mut().filter(|(id, _)| old.contains(id)) {
            *id = next;
        }
    }

    fn download_progress(&mut self, id: u64, got: i64, total: i64) {
        let Some(d) = self.downloads.iter_mut().find(|d| d.id == id) else {
            return;
        };
        d.received = got;
        d.began |= got > 0;
        // Zero or less: the server did not say how large the file is.
        d.total = total.max(0);
        // Progress arrives many times a second.
        if self.dl_sent.elapsed() >= Duration::from_millis(250) {
            self.send_downloads();
        }
    }

    fn download_state(&mut self, id: u64, got: i64, state: &str) {
        let Some(d) = self.downloads.iter_mut().find(|d| d.id == id) else {
            return;
        };
        d.received = got;
        d.state = state.to_string();
        if state != "progressing" {
            self.dl_ops.retain(|(i, _)| *i != id);
        }
        self.send_downloads();
    }

    /// Only the downloads: redrawing the whole toolbar several times a second
    /// would get in the way of clicks on it.
    fn send_downloads(&mut self) {
        self.dl_sent = Instant::now();
        let Some(ch) = &self.chrome else { return };
        let list = json!({ "downloads": self.downloads_json() });
        chrome::post(&ch.webview, &list.to_string());
    }

    fn downloads_json(&self) -> Vec<Value> {
        self.downloads
            .iter()
            .enumerate()
            // A running one stays visible however many came after it.
            .filter(|(i, d)| *i < 20 || d.state == "progressing")
            .map(|(_, d)| {
                json!({
                    "id": d.id, "name": d.name, "path": d.path,
                    "state": d.state, "received": d.received, "total": d.total
                })
            })
            .collect()
    }

    // ------------------------------------------------------------------ theme

    fn apply_pref_side_effects(&mut self, key: &str) {
        match key {
            "history_days" => {
                self.prune_history();
                self.send_history();
            }
            "theme" => {
                self.apply_frame_theme();
                // Pages follow through `prefers-color-scheme`. Reloading them
                // would throw away half-filled forms.
                for idx in 0..self.tabs.len() {
                    if let Some(wv) = &self.tabs[idx].webview {
                        privacy::configure(wv, &self.prefs, false);
                    }
                    if self.tabs[idx].is_new_tab && self.tabs[idx].title == "New Tab" {
                        self.show_new_tab(idx);
                    }
                }
                if let Some(ch) = &self.chrome {
                    privacy::configure(&ch.webview, &self.prefs, true);
                }
                for v in self.tabs.iter().filter_map(|t| t.rust.as_ref()) {
                    v.set_dark(self.prefs.is_dark());
                }
            }
            "force_dark" | "antifp" | "strict" | "block_ads" | "block_trackers" => {
                for idx in 0..self.tabs.len() {
                    if key == "antifp" {
                        let ua = if self.prefs.antifp {
                            Some(self.ua.clone())
                        } else {
                            None
                        };
                        if let Some(wv) = self.tabs[idx].webview.clone() {
                            privacy::set_user_agent(&wv, ua.as_deref());
                        }
                    }
                    if matches!(key, "antifp" | "strict") {
                        if let Some(wv) = &self.tabs[idx].webview {
                            privacy::set_utc_clock(wv, self.prefs.antifp && self.prefs.strict);
                        }
                    }
                    self.reinstall_scripts(idx);
                    if self.tabs[idx].rust_on && key.starts_with("block_") {
                        self.rust_step(idx, 0);
                    }
                    if let Some(wv) = self.tabs[idx].webview.clone() {
                        unsafe {
                            let _ = wv.Reload();
                        }
                    }
                }
            }
            "engine" | "render_engine" => {
                for idx in 0..self.tabs.len() {
                    if self.tabs[idx].is_new_tab && self.tabs[idx].title == "New Tab" {
                        self.show_new_tab(idx);
                    }
                }
            }
            "show_bookmarks" => {
                if let Some(ch) = &mut self.chrome {
                    ch.height_css = if self.prefs.show_bookmarks {
                        118.0
                    } else {
                        88.0
                    };
                }
                self.relayout();
            }
            "tabs_in_titlebar" => {
                self.apply_titlebar();
                self.relayout();
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------- ui io

    fn tab_search_hits(&self) -> Vec<u64> {
        let pairs: Vec<(String, String)> = self
            .tabs
            .iter()
            .map(|t| (t.title.clone(), t.url.clone()))
            .collect();
        features::match_tabs(&self.tab_search_query, &pairs)
            .into_iter()
            .filter_map(|i| self.tabs.get(i).map(|t| t.id))
            .collect()
    }

    fn import_bookmarks(&mut self, path: Option<String>) {
        let source = match path {
            Some(p) => PathBuf::from(p.trim().trim_matches('"')),
            None => match features::chrome_bookmarks_path() {
                Some(p) => p,
                None => {
                    self.notice =
                        Some("No Chrome profile found. Paste a bookmarks file path.".into());
                    self.push_state();
                    return;
                }
            },
        };
        match features::parse_bookmarks_file(&source) {
            Ok(items) => {
                let (added, skipped) = features::merge_bookmarks(&mut self.bookmarks, items);
                let _ = store::save_bookmarks(&self.bookmarks);
                self.notice = Some(format!(
                    "Imported {added} bookmark(s), skipped {skipped} duplicate(s) from {}",
                    source
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                ));
            }
            Err(e) => self.notice = Some(format!("Import failed: {e}")),
        }
        self.push_state();
    }

    fn export_bookmarks(&mut self) {
        let dest = downloads::downloads_dir().join("rustchrome-bookmarks.html");
        let html = features::export_netscape(&self.bookmarks);
        match std::fs::write(&dest, html) {
            Ok(()) => {
                self.notice = Some(format!(
                    "Exported {} bookmark(s) to {}",
                    self.bookmarks.len(),
                    dest.display()
                ));
                downloads::reveal(&dest.to_string_lossy());
            }
            Err(e) => self.notice = Some(format!("Export failed: {e}")),
        }
        self.push_state();
    }

    fn add_engine(&mut self, label: &str, template: &str) {
        let Some(t) = features::normalize_engine_template(template) else {
            self.notice =
                Some("Search engine template must be an http(s) URL containing {q}".into());
            self.push_state();
            return;
        };
        let label = if label.trim().is_empty() {
            "Custom"
        } else {
            label.trim()
        };
        let id = format!(
            "custom-{}",
            label
                .to_ascii_lowercase()
                .replace(|c: char| !c.is_alphanumeric(), "-")
        );
        self.prefs.engines.retain(|e| e.id != id);
        self.prefs.engines.push(features::CustomEngine {
            id: id.clone(),
            label: label.to_string(),
            template: t,
        });
        let _ = self.prefs.save();
        self.notice = Some(format!("Added search engine {label}"));
        self.push_state();
    }

    fn remove_engine(&mut self, idx: usize) {
        if idx < self.prefs.engines.len() {
            let removed = self.prefs.engines.remove(idx);
            if self.prefs.engine == removed.id {
                self.prefs.engine = "google".to_string();
            }
            let _ = self.prefs.save();
        }
        self.push_state();
    }

    fn add_site_rule(&mut self, host: &str, kind: &str, allow: bool) {
        let host = host.trim().to_ascii_lowercase();
        let host = features::host_of(&format!("https://{host}")).unwrap_or(host);
        if host.is_empty() {
            self.notice = Some("Site rule needs a host name".into());
            self.push_state();
            return;
        }
        self.sites.retain(|r| !(r.host == host && r.kind == kind));
        self.sites.push(features::SiteRule {
            host: host.clone(),
            kind: kind.to_string(),
            allow,
        });
        let _ = features::save_sites(&self.sites);
        self.notice = Some(format!(
            "{} {} for {host}",
            if allow { "Allowed" } else { "Denied" },
            kind
        ));
        self.push_state();
    }

    fn cancel_download(&mut self, id: u64) {
        // The last one: see `drop_restarted`.
        if let Some((_, op)) = self.dl_ops.iter().rfind(|(i, _)| *i == id) {
            unsafe {
                let _ = op.Cancel();
            }
        }
        self.push_state();
    }

    /// Mirror the live tab set into `session.json`. Cheap (a few hundred
    /// bytes) and called on every change, which is what makes crash recovery
    /// accurate without a timer.
    fn persist_session(&mut self) {
        let urls: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| !t.incognito)
            .map(|t| t.url.clone())
            // Only what crash recovery will use; nothing else belongs on disk.
            .filter(|u| self.prefs.restore_session && is_web_url(u))
            .collect();
        self.session.tabs = urls;
        self.session.active = self.active;
        self.session.dirty = true;
        let _ = self.session.save();
    }

    pub fn push_state(&self) {
        let Some(ch) = &self.chrome else { return };
        let json = self.snapshot().to_string();
        chrome::post(&ch.webview, &json);
    }

    fn snapshot(&self) -> Value {
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                json!({
                    "id": t.id,
                    "title": if t.title.is_empty() { "New Tab" } else { t.title.as_str() },
                    "loading": t.loading,
                    "active": i == self.active,
                    "incognito": t.incognito,
                    "private": t.in_private,
                    "audio": t.is_playing(),
                })
            })
            .collect();

        let active = self.tabs.get(self.active);
        let (can_back, can_forward, loading) = match active {
            Some(t) => {
                let (mut b, mut f) = (false, false);
                if let Some(wv) = &t.webview {
                    let mut bb = BOOL(0);
                    let mut ff = BOOL(0);
                    unsafe {
                        let _ = wv.CanGoBack(&mut bb);
                        let _ = wv.CanGoForward(&mut ff);
                    }
                    b = bb.as_bool();
                    f = ff.as_bool();
                }
                match t.side {
                    _ if t.rust_on => {
                        let has = |n| t.rust.as_ref().is_some_and(|v| v.url(n).is_some());
                        b = has(-1) || has_webview(t);
                        f = has(1);
                    }
                    Side::Back(_) => b = true,
                    Side::Forward => f = true,
                    Side::Nowhere => {}
                }
                (b, f, t.loading)
            }
            None => (false, false, false),
        };

        let url = match active {
            Some(t) if !t.is_new_tab => t.url.clone(),
            _ => String::new(),
        };

        let marked = self
            .bookmarks
            .iter()
            .any(|b| !url.is_empty() && b.url == url);

        let bms: Vec<Value> = self
            .bookmarks
            .iter()
            .map(|b| json!({ "title": b.title, "url": b.url }))
            .collect();

        let mut engines: Vec<Value> = rc_core::SEARCH_ENGINES
            .iter()
            .map(|e| json!({ "id": e.0, "label": e.1 }))
            .collect();
        let custom: Vec<Value> = self
            .prefs
            .engines
            .iter()
            .enumerate()
            .map(|(i, e)| json!({ "id": e.id, "label": e.label, "custom": true, "index": i }))
            .collect();
        for c in &custom {
            engines.push(c.clone());
        }

        let closed: Vec<Value> = self
            .session
            .closed
            .iter()
            .rev()
            .map(|u| json!({ "url": u }))
            .collect();
        let hits: Vec<Value> = self
            .tab_search_hits()
            .iter()
            .enumerate()
            .filter_map(|(i, id)| {
                self.tabs.iter().find(|t| t.id == *id).map(|t| {
                    json!({ "index": i, "id": t.id, "title": if t.title.is_empty() { "New Tab" } else { t.title.as_str() }, "url": t.url })
                })
            })
            .collect();
        let site_rules: Vec<Value> = self
            .sites
            .iter()
            .enumerate()
            .map(|(i, r)| json!({ "index": i, "host": r.host, "kind": r.kind, "allow": r.allow }))
            .collect();

        let engine_label = self.search().1;
        // Which engine shows this page, or will show the next one.
        let shown_by = match active {
            Some(t) if !t.is_new_tab => t.rust_on,
            _ => self.rust_mode(),
        };
        let shown_by = if shown_by { "rust" } else { "webview" };

        json!({
            "tabs": tabs,
            "engine_label": engine_label,
            "shown_by": shown_by,
            "url": url,
            "can_back": can_back,
            "can_forward": can_forward,
            "loading": loading,
            "bookmarked": marked,
            "bookmarks": bms,
            "downloads": self.downloads_json(),
            "engines": engines,
            "themes": rc_core::themes::THEMES
                .iter()
                .map(|t| (t.id, t.label))
                .collect::<Vec<_>>(),
            "find": { "open": self.find_open, "count": self.find_count, "index": self.find_index },
            "prefs": {
                "theme": self.prefs.theme,
                "force_dark": self.prefs.force_dark,
                "antifp": self.prefs.antifp,
                "strict": self.prefs.strict,
                "keep_session": self.prefs.keep_session,
                "render_engine": self.prefs.render_engine,
                "show_bookmarks": self.prefs.show_bookmarks,
                "engine": self.prefs.engine,
                "zoom": active.map_or(self.prefs.zoom, |t| t.zoom),
                "block_ads": self.prefs.block_ads,
                "block_trackers": self.prefs.block_trackers,
                "tabs_in_titlebar": self.prefs.tabs_in_titlebar,
                "offer_passwords": self.prefs.offer_passwords,
                "history_days": self.prefs.history_days,
            },
            "clearing": self.clearing.is_some(),
            "titlebar": { "supported": self.titlebar_supported, "tabs": titlebar::enabled() },
            "shields": self.shields,
            "version": env!("CARGO_PKG_VERSION"),
            "runtime": self.runtime,
            "closed": closed,
            "tabsearch": { "open": self.tab_search_open, "query": self.tab_search_query, "hits": hits },
            "site_rules": site_rules,
            "extensions": self.extensions.iter().map(|e| json!({
                "id": e.id, "name": e.name, "version": e.version, "enabled": e.enabled,
                "popup": e.popup.is_some(), "options": e.options.is_some(),
            })).collect::<Vec<_>>(),
            "ext_pending": self.ext_pending.as_ref().map(|e| json!({
                "id": e.id, "name": e.name, "version": e.version, "permissions": e.permissions,
            })),
            "ext_busy": self.ext_busy,
            "vpn": {
                "profiles": self.vpn.snapshot(), "error": self.vpn_error,
                "offer": self.vpn_offer, "show": self.vpn_show,
                "chosen": self.vpn_chosen, "reload": !self.proxied,
            },
            "pw": {
                "ask": self.pw_ask.as_ref().map(|(t, offer)| json!({
                    "site": passwords::site(&t.origin),
                    "user": match offer { Offer::Update(u) => u, _ => &t.user },
                    "update": matches!(offer, Offer::Update(_)),
                })),
                // The logins for the page that is open.
                "here": active.filter(|t| !t.rust_on).and_then(|t| passwords::origin_of(&t.url)).map(|o| {
                    self.vault.for_origin(&o).iter()
                        .map(|l| json!({ "id": l.id, "user": l.user }))
                        .collect::<Vec<_>>()
                }).unwrap_or_default(),
                "pick": self.pw_pick,
            },
            // The extension whose store page is open.
            "ext_offer": active.and_then(|t| extensions::store_id(&t.url)),
            "custom_engines": custom,
            "notice": self.notice,
            "downloads_dir": downloads::downloads_dir().to_string_lossy(),
            "userscripts_dir": store::userscript_dir().to_string_lossy(),
        })
    }

    fn on_ui_message(&mut self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<chrome::Msg>(raw) else {
            return;
        };
        self.ui_msgs += 1;
        match msg.cmd.as_str() {
            "navigate" => {
                if let Some(text) = msg.text {
                    self.navigate_active(&text);
                }
            }
            "newtab" => self.new_tab(None, true),
            "incognito" => self.new_incognito_tab(),
            "toggleshield" => {
                let url = self
                    .tabs
                    .get(self.active)
                    .map(|t| t.url.clone())
                    .unwrap_or_default();
                if let Some(host) = rc_core::features::host_of(&url) {
                    rc_core::filter::toggle_shield(&host, &mut self.shields);
                    let _ = rc_core::filter::save_shields(&self.shields);
                    self.notice = Some(format!("Site shield for {host} toggled"));
                    for idx in 0..self.tabs.len() {
                        self.reinstall_scripts(idx);
                    }
                    self.push_state();
                }
            }
            "closetab" => {
                let id = msg.id.unwrap_or(0);
                self.close_tab(id);
            }
            "activate" => {
                if let Some(id) = msg.id {
                    self.activate(id);
                }
            }
            "reopen" => self.reopen_closed(),
            "reopenat" => {
                // The UI lists the newest first.
                let closed = &mut self.session.closed;
                let at = msg
                    .index
                    .and_then(|i| closed.len().checked_sub(i.checked_add(1)?));
                if let Some(at) = at {
                    let url = closed.remove(at);
                    self.new_tab(Some(url), true);
                }
            }
            "clearsession" => {
                self.session.closed.clear();
                let _ = self.session.save();
                self.push_state();
            }
            "tabsearch" => {
                self.tab_search_open = true;
                self.tab_search_query = msg.text.unwrap_or_default();
                self.push_state();
            }
            "tabsearchclose" => {
                self.tab_search_open = false;
                self.tab_search_query.clear();
                self.push_state();
            }
            "tabsearchpick" => {
                if let Some(i) = msg.index {
                    let hits = self.tab_search_hits();
                    if let Some(id) = hits.get(i).copied() {
                        self.tab_search_open = false;
                        self.tab_search_query.clear();
                        self.activate(id);
                    }
                }
            }
            "importbookmarks" => self.import_bookmarks(msg.path_or_text()),
            "exportbookmarks" => self.export_bookmarks(),
            "addengine" => {
                let label = msg.label.unwrap_or_default();
                let template = msg.template.unwrap_or_default();
                self.add_engine(&label, &template);
            }
            "removeengine" => {
                if let Some(i) = msg.index {
                    self.remove_engine(i);
                }
            }
            "addrule" => {
                let host = msg.text.unwrap_or_default();
                let kind = msg.kind.unwrap_or_else(|| "camera".into());
                let allow = msg.allow.unwrap_or(true);
                self.add_site_rule(&host, &kind, allow);
            }
            "removerule" => {
                if let Some(i) = msg.index.filter(|i| *i < self.sites.len()) {
                    self.sites.remove(i);
                    let _ = features::save_sites(&self.sites);
                    self.push_state();
                }
            }
            "history" => {
                self.prune_history();
                self.send_history();
            }
            "historyremove" => {
                let range = msg.value.unwrap_or_default();
                if let (Some(url), Some(from), Some(to)) =
                    (msg.text, range[0].as_u64(), range[1].as_u64())
                {
                    self.history.remove(from, to, Some(&url));
                    self.send_history();
                }
            }
            "historyopen" => {
                if let Some(url) = msg.text.filter(|u| is_web_url(u)) {
                    self.new_tab(Some(url), true);
                }
            }
            "cleardata" => self.clear_data(&msg.value.unwrap_or_default()),
            "canceldownload" => {
                if let Some(id) = msg.id {
                    self.cancel_download(id);
                }
            }
            "back" => self.go(true),
            "forward" => self.go(false),
            "switchpage" => self.switch_page(),
            "setengine" => self.set_engine(msg.text.as_deref().unwrap_or("")),
            "reload" => self.reload_active(),
            "stop" => self.stop_active(),
            "home" => {
                let idx = self.active;
                self.show_new_tab(idx);
                self.push_state();
            }
            "findopen" => {
                self.find_open = true;
                self.push_state();
            }
            "find" => {
                self.find_open = true;
                let text = msg.text.unwrap_or_default();
                self.find(text, msg.back);
                self.push_state();
            }
            "findclose" => self.close_find(),
            "zoom" => {
                let delta = msg.value.as_ref().and_then(|v| v.as_f64()).unwrap_or(0.0);
                let base = self.tabs.get(self.active).map(|t| t.zoom).unwrap_or(1.0);
                self.set_zoom(base + delta);
            }
            "zoomreset" => self.set_zoom(1.0),
            "bookmark" => self.toggle_bookmark(),
            "setpref" => {
                let key = msg.key.unwrap_or_default();
                if let Some(v) = msg.value {
                    if self.prefs.set_json(&key, &v) {
                        let _ = self.prefs.save();
                        self.apply_pref_side_effects(&key);
                        self.push_state();
                    }
                }
            }
            "height" => {
                let mut changed = false;
                if let (Some(h), Some(ch)) = (msg.height, &mut self.chrome) {
                    if h > 20.0 && (h - ch.height_css).abs() > 0.5 {
                        ch.height_css = h;
                        changed = true;
                    }
                }
                if changed {
                    self.relayout();
                }
            }
            "reveal" => {
                if let Some(id) = msg.id {
                    if let Some(d) = self.downloads.iter().find(|d| d.id == id) {
                        downloads::reveal(&d.path);
                    }
                }
            }
            "opendownloads" => downloads::open_dir(&downloads::downloads_dir()),
            "openuserscripts" => downloads::open_dir(&store::userscript_dir()),
            "openfolder" => {
                let which = msg.which.unwrap_or_default();
                let dir = if which == "userscripts" {
                    store::userscript_dir()
                } else {
                    downloads::downloads_dir()
                };
                downloads::open_dir(&dir);
            }
            "page" => {
                let which = msg.which.unwrap_or_default();
                self.show_internal_page(self.active, &which);
            }
            "reloaduserscripts" => {
                for idx in 0..self.tabs.len() {
                    self.reinstall_scripts(idx);
                    if let Some(wv) = self.tabs[idx].webview.clone() {
                        unsafe {
                            let _ = wv.Reload();
                        }
                    }
                }
                self.push_state();
            }
            "extinstall" => self.prepare_extension(&msg.text.unwrap_or_default()),
            "extconfirm" => self.install_extension(),
            "extcancel" => {
                self.ext_pending = None;
                extensions::discard_staged();
                self.push_state();
            }
            "exttoggle" => {
                let (id, on) = (msg.text.unwrap_or_default(), msg.allow.unwrap_or(false));
                self.toggle_extension(&id, on);
            }
            "extremove" => self.remove_extension(&msg.text.unwrap_or_default()),
            "extopen" => {
                let options = msg.which.as_deref() == Some("options");
                self.open_extension(&msg.text.unwrap_or_default(), options);
            }
            "vpnshown" => {
                self.vpn_show = false;
                self.vpn_offer = None;
            }
            "vpnchoose" => self.choose_vpn_file(),
            "vpnadd" => self.add_vpn(&msg.text.unwrap_or_default()),
            "vpnstart" => {
                // Passed on once, never stored.
                let password = msg.key.unwrap_or_default();
                let user = msg.label.unwrap_or_default();
                let id = msg.text.unwrap_or_default();
                self.vpn_error = self.vpn.start(&id, &user, &password).err();
                if self.vpn_error.is_none() && !self.proxied {
                    self.restart_with_cookies();
                }
                self.push_state();
            }
            "vpnstop" => self.vpn.stop(),
            "pwlist" => {
                self.pw_error = None;
                self.send_passwords();
            }
            "pwanswer" => self.answer_password(&msg.which.unwrap_or_default()),
            "pwfill" => self.fill_password(self.active, msg.id.unwrap_or(0)),
            "pwset" => {
                let (user, pass) = (msg.label.unwrap_or_default(), msg.key.unwrap_or_default());
                self.add_password(&msg.text.unwrap_or_default(), user.trim(), &pass);
            }
            "pwremove" => {
                self.pw_error = self.vault.remove(msg.id.unwrap_or(0)).err();
                self.send_passwords();
                self.push_state();
            }
            "pwaskagain" => {
                self.pw_error = self.vault.ask_again(&msg.text.unwrap_or_default()).err();
                self.send_passwords();
            }
            "pwshow" => {
                self.pw_wanted = Some((msg.id.unwrap_or(0), msg.which.as_deref() == Some("copy")));
                self.reveal_password();
            }
            "pwimport" => self.choose_password_file(),
            "vpnremove" => {
                self.vpn_error = self.vpn.remove(&msg.text.unwrap_or_default()).err();
                self.push_state();
            }
            "extstandard" => {
                self.use_standard_session();
                self.push_state();
            }
            "newidentity" => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_NEW_IDENTITY, WPARAM(0), LPARAM(0));
            },
            "focusurl" => {
                if let Some(ch) = &self.chrome {
                    unsafe {
                        let _ = ch
                            .controller
                            .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    }
                }
            }
            "quit" => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            _ => {}
        }
    }

    // ----------------------------------------------------------------------- vpn

    /// Ask for a profile file. The dialog blocks, so it gets its own thread.
    fn choose_vpn_file(&mut self) {
        if self.vpn_choosing {
            return;
        }
        self.vpn_choosing = true;
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            let path = vpn::choose_file(
                hwnd,
                h!("Choose a VPN profile"),
                h!("VPN profiles (*.ovpn, *.conf, *.tar)"),
                h!("*.ovpn;*.conf;*.tar"),
            );
            *VPN_FILE.lock().unwrap_or_else(|e| e.into_inner()) = path;
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_VPN_FILE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn on_vpn_file(&mut self) {
        self.vpn_choosing = false;
        self.vpn_chosen = VPN_FILE.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.push_state();
        // Told once: a later update must not undo what the user types.
        self.vpn_chosen = None;
    }

    fn add_vpn(&mut self, path: &str) {
        match self.vpn.add(path) {
            Ok(()) => self.vpn_error = None,
            Err(e) => self.vpn_error = Some(e),
        }
        self.push_state();
    }

    // ----------------------------------------------------------------- passwords

    /// The script in a page of tab `id` noticed something about a login.
    fn on_password_report(&mut self, id: u64, r: Report, context: i64) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.tabs[idx].pw_page = Some((r.origin.clone(), context));
        match r.t.as_str() {
            "name" => self.tabs[idx].pw_name = Some((r.origin, r.user)),
            "want" => self.offer_logins(idx, &r.origin, &r.user),
            "try" => {
                // An incognito tab leaves nothing behind.
                if self.tabs[idx].incognito || !self.prefs.offer_passwords {
                    return;
                }
                let earlier = self.tabs[idx].pw_name.as_ref();
                let user = match earlier.filter(|n| r.user.is_empty() && n.0 == r.origin) {
                    Some(n) => n.1.clone(),
                    None => r.user,
                };
                self.pw_typed = Some(Typed {
                    tab: id,
                    doc: r.doc,
                    origin: r.origin,
                    user,
                    pass: r.pass,
                    at: Instant::now(),
                });
            }
            "gone" => {
                if self.pw_typed.as_ref().is_some_and(|t| t.doc == r.doc) {
                    self.ask_to_save();
                }
            }
            "page" => {
                // The question went unanswered and the user moved on.
                let old = |t: &Typed| t.tab == id && t.at.elapsed() > ATTEMPT_FOR;
                if self.pw_ask.as_ref().is_some_and(|(t, _)| old(t)) {
                    self.pw_ask = None;
                    self.push_state();
                }
                let next = |t: &Typed| t.tab == id && t.doc != r.doc;
                if self.pw_typed.as_ref().is_some_and(next) {
                    // Another password field usually means it was refused.
                    if r.form {
                        self.pw_typed = None;
                    } else {
                        self.ask_to_save();
                    }
                }
            }
            _ => {}
        }
    }

    fn ask_to_save(&mut self) {
        let Some(t) = self.pw_typed.take() else {
            return;
        };
        if t.at.elapsed() > ATTEMPT_FOR {
            return;
        }
        let offer = self.vault.offer(&t.origin, &t.user, &t.pass);
        if offer != Offer::Nothing {
            self.pw_ask = Some((t, offer));
            self.push_state();
        }
    }

    fn answer_password(&mut self, answer: &str) {
        let Some((t, offer)) = self.pw_ask.take() else {
            return;
        };
        let r = match answer {
            "save" => {
                let user = match offer {
                    Offer::Update(user) => user,
                    _ => t.user,
                };
                self.vault
                    .set(&t.origin, &user, &t.pass)
                    .map(|()| Some("Password saved"))
            }
            "never" => self.vault.never(&t.origin).map(|()| None),
            _ => Ok(None),
        };
        match r {
            Ok(None) => {}
            Ok(Some(done)) => self.notice = Some(done.into()),
            Err(e) => self.notice = Some(e),
        }
        self.push_state();
        self.notice = None;
    }

    /// The user clicked an empty login field. One login is filled in, several
    /// are offered in our own UI, where the page cannot see them.
    fn offer_logins(&mut self, idx: usize, origin: &str, user: &str) {
        let known = self.vault.for_origin(origin);
        let fits: Vec<u64> = known
            .iter()
            .filter(|l| user.is_empty() || l.user.eq_ignore_ascii_case(user))
            .map(|l| l.id)
            .collect();
        match fits.as_slice() {
            [] => {}
            [only] => self.fill_password(idx, *only),
            _ if idx == self.active => {
                self.pw_pick = true;
                self.push_state();
                self.pw_pick = false;
            }
            _ => {}
        }
    }

    fn fill_password(&mut self, idx: usize, login: u64) {
        let (Some(login), Some(t)) = (self.vault.get(login), self.tabs.get(idx)) else {
            return;
        };
        let (Some(wv), Some((origin, context))) = (&t.webview, &t.pw_page) else {
            return;
        };
        // What the engine shows decides, not what a page says about itself.
        let mut p = PWSTR::null();
        let shown = unsafe { wv.Source(&mut p).is_ok().then(|| webview::take(p)) };
        let shown = shown.and_then(|u| passwords::origin_of(&u));
        if shown.as_ref() != Some(&login.origin) || *origin != login.origin {
            return;
        }
        passwords::fill(wv, *context, login, |ok| {
            if !ok {
                with_app(|a| {
                    a.notice = Some("There is no login field on this page".into());
                    a.push_state();
                    a.notice = None;
                });
            }
        });
        if let Some(c) = &t.controller {
            unsafe {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    fn add_password(&mut self, site: &str, user: &str, pass: &str) {
        self.pw_error = match passwords::typed_origin(site) {
            Some(_) if pass.is_empty() => Some("Type a password".into()),
            Some(origin) => self.vault.set(&origin, user, pass).err(),
            None => Some("Type the address of the site, like example.com".into()),
        };
        self.send_passwords();
        self.push_state();
    }

    /// Fill the panel. Not part of the state, which is sent all the time.
    fn send_passwords(&self) {
        let Some(ch) = &self.chrome else { return };
        let mut list = self.vault.list();
        list["error"] = json!(self.pw_error);
        list["unreadable"] = json!(self.vault.unreadable());
        chrome::post(&ch.webview, &json!({ "passwords": list }).to_string());
    }

    /// Show or copy the wanted password, after Windows has confirmed the user.
    fn reveal_password(&mut self) {
        let fresh = |t: Instant| t.elapsed() < CONFIRMED_FOR;
        if !self.pw_confirmed.is_some_and(fresh) {
            self.in_background(|hwnd| PasswordEvent::Confirmed(passwords::confirm_user(hwnd)));
            return;
        }
        let Some((id, copy)) = self.pw_wanted.take() else {
            return;
        };
        let (Some(Login { pass, .. }), Some(ch)) = (self.vault.get(id), &self.chrome) else {
            return;
        };
        if copy {
            let ok = passwords::copy(self.hwnd, pass);
            let text = if ok {
                "Password copied"
            } else {
                "The password could not be copied"
            };
            self.notice = Some(text.into());
            self.push_state();
            self.notice = None;
        } else {
            let secret = json!({ "password": { "id": id, "text": pass } });
            chrome::post(&ch.webview, &secret.to_string());
        }
    }

    fn choose_password_file(&mut self) {
        self.in_background(|hwnd| {
            PasswordEvent::File(vpn::choose_file(
                hwnd,
                h!("Choose a password export"),
                h!("Exported passwords (*.csv)"),
                h!("*.csv"),
            ))
        });
    }

    /// Dialogs block, so they get their own thread. One at a time.
    fn in_background(&mut self, f: impl FnOnce(HWND) -> PasswordEvent + Send + 'static) {
        if std::mem::replace(&mut self.pw_busy, true) {
            return;
        }
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            let event = f(hwnd);
            *PASSWORD_EVENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(event);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_PASSWORDS, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn on_password_event(&mut self) {
        self.pw_busy = false;
        let event = PASSWORD_EVENT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match event {
            Some(PasswordEvent::Confirmed(true)) => {
                self.pw_confirmed = Some(Instant::now());
                self.reveal_password();
            }
            Some(PasswordEvent::File(Some(path))) => {
                let r = std::fs::read(&path)
                    .map_err(|e| format!("Could not read the file: {e}"))
                    .and_then(|d| self.vault.import(&String::from_utf8_lossy(&d)));
                self.pw_error = match r {
                    Ok((added, known)) => {
                        let known = match known {
                            0 => String::new(),
                            n => format!(", {n} already here"),
                        };
                        self.notice = Some(format!(
                            "{added} added{known}. Delete the CSV file now: anyone can read it"
                        ));
                        None
                    }
                    Err(e) => Some(e),
                };
                self.send_passwords();
                self.push_state();
                self.notice = None;
            }
            _ => self.pw_wanted = None,
        }
    }

    /// Restart the engine for the VPN without signing the user out: a Private
    /// Session only lives in the engine's memory and would end with it. The
    /// cookies stay in our memory meanwhile and are never written to disk.
    fn restart_with_cookies(&mut self) {
        if let Some(g) = &mut self.gathering {
            // Connected without the proxy, the pages would bypass the VPN.
            g.then_restart = true;
            return;
        }
        if self.recovering {
            return;
        }
        let mut from: Vec<(bool, ICoreWebView2)> = Vec::new();
        // The active tab first: the others may be asleep.
        let active = self.tabs.get(self.active);
        for t in active.into_iter().chain(&self.tabs) {
            if let Some(wv) = &t.webview {
                if !from.iter().any(|(p, _)| *p == t.in_private) {
                    from.push((t.in_private, wv.clone()));
                }
            }
        }
        let from = from
            .into_iter()
            .map(|(private, wv)| Source {
                wv,
                to_private: private,
                // A normal profile keeps the ones with an end date itself.
                only_session: !private,
                method: "Network.getAllCookies",
            })
            .collect();
        self.gather(from, true);
    }

    /// Read cookies, then restart the engine or move the tabs over to the
    /// normal profile.
    fn gather(&mut self, from: Vec<Source>, restart: bool) {
        self.gathering = Some(Gathering {
            left: from.len(),
            restart,
            then_restart: false,
        });
        if from.is_empty() {
            self.gathered();
            return;
        }
        for s in from {
            if let Ok(w3) = s.wv.cast::<ICoreWebView2_3>() {
                let _ = unsafe { w3.Resume() };
            }
            let (to_private, only_session) = (s.to_private, s.only_session);
            passwords::call(&s.wv, s.method, &json!({}), move |r| {
                with_app(move |a| a.gather_cookies(to_private, only_session, &r));
            });
        }
        self.deadline(Duration::from_secs(3));
    }

    fn gather_cookies(&mut self, to_private: bool, only_session: bool, r: &Value) {
        let Some(g) = &mut self.gathering else {
            return;
        };
        let all = r["cookies"].as_array().map_or(&[][..], Vec::as_slice);
        let list: Vec<Value> = all
            .iter()
            .filter(|c| !only_session || c["session"] == true)
            .map(cookie_param)
            .collect();
        g.left = g.left.saturating_sub(1);
        let done = g.left == 0;
        if !list.is_empty() {
            match self.cookies.iter_mut().find(|(p, _)| *p == to_private) {
                Some((_, known)) => known.extend(list),
                None => self.cookies.push((to_private, list)),
            }
        }
        if done {
            // Not from here: this is a callback of a webview that is going to be
            // closed, which a sleeping one does not survive.
            let id = WPARAM(self.deadline_id);
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_RESTART_ENGINE, id, LPARAM(0));
            }
        }
    }

    fn gathered(&mut self) {
        let Some(g) = self.gathering.take() else {
            return;
        };
        if g.restart {
            self.restart_engine();
            return;
        }
        self.move_to_standard();
        if g.then_restart {
            self.restart_with_cookies();
        }
        self.push_state();
    }

    /// Give the profile of a new tab its cookies back. `true` when the tab has
    /// to wait for them: a page that loads first would see a signed-out user.
    fn restore_cookies(&mut self, idx: usize) -> bool {
        let in_private = self.tabs[idx].in_private;
        if let Some(i) = self.cookies.iter().position(|(p, _)| *p == in_private) {
            if let Some(wv) = self.tabs[idx].webview.clone() {
                let (_, list) = self.cookies.swap_remove(i);
                self.restoring.push((in_private, list.len()));
                for c in &list {
                    passwords::call(&wv, "Network.setCookie", c, move |_| {
                        with_app(move |a| a.cookie_restored(in_private));
                    });
                }
                self.deadline(Duration::from_secs(5));
            }
        }
        self.restoring.iter().any(|(p, _)| *p == in_private)
    }

    fn cookie_restored(&mut self, in_private: bool) {
        let Some(i) = self.restoring.iter().position(|(p, _)| *p == in_private) else {
            return;
        };
        self.restoring[i].1 -= 1;
        if self.restoring[i].1 == 0 {
            self.restoring.swap_remove(i);
            self.open_waiting(in_private);
        }
    }

    fn open_waiting(&mut self, in_private: bool) {
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].in_private == in_private && self.tabs[idx].webview.is_some() {
                self.open_wanted(idx);
            }
        }
    }

    /// The engine did not answer in time: go on without the cookies.
    fn on_deadline(&mut self, id: usize) {
        if id != self.deadline_id {
            return;
        }
        self.gathered();
        for (in_private, _) in std::mem::take(&mut self.restoring) {
            self.open_waiting(in_private);
        }
    }

    /// Only the latest one counts.
    fn deadline(&mut self, after: Duration) {
        self.deadline_id += 1;
        let (id, hwnd) = (self.deadline_id, self.hwnd.0 as isize);
        std::thread::spawn(move || {
            std::thread::sleep(after);
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_RESTART_ENGINE, WPARAM(id), LPARAM(0));
            }
        });
    }

    /// Start the web engine again with the VPN proxy, which it only accepts at
    /// its start. All its windows must be closed before.
    fn restart_engine(&mut self) {
        let mut pid = 0u32;
        if let Some(ch) = &self.chrome {
            unsafe {
                let _ = ch.webview.BrowserProcessId(&mut pid);
            }
        }
        self.gathering = None;
        self.recovering = true;
        self.vpn_show = true;
        for t in &mut self.tabs {
            t.webview = None;
            t.scripts.clear();
            t.popup = None;
            if let Some(c) = t.controller.take() {
                unsafe {
                    let _ = c.Close();
                }
            }
        }
        if let Some(ch) = self.chrome.take() {
            unsafe {
                let _ = ch.controller.Close();
            }
        }
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || unsafe {
            if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) {
                if WaitForSingleObject(p, 8000) != WAIT_OBJECT_0 {
                    let _ = TerminateProcess(p, 1);
                    let _ = WaitForSingleObject(p, 2000);
                }
                let _ = CloseHandle(p);
            }
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            let _ = PostMessageW(Some(hwnd), WM_RESTART_ENGINE, WPARAM(0), LPARAM(0));
        });
    }

    // ---------------------------------------------------------------- extensions

    /// Download or read a package on its own thread. The user is asked about
    /// its permissions before anything is installed.
    fn prepare_extension(&mut self, input: &str) {
        if self.ext_busy {
            return;
        }
        let Some(source) = extensions::parse_source(input) else {
            self.notice = Some("Paste a Chrome Web Store link, or the path of a folder".into());
            self.push_state();
            return;
        };
        self.ext_busy = true;
        self.ext_pending = None;
        self.push_state();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let r = extensions::prepare(&source);
            *PREPARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_EXTENSION, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn on_extension_prepared(&mut self) {
        let Some(r) = PREPARED.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        self.ext_busy = false;
        match r {
            Ok(e) => self.ext_pending = Some(e),
            Err(e) => self.notice = Some(format!("Could not add the extension: {e}")),
        }
        self.push_state();
    }

    fn install_extension(&mut self) {
        let Some(ext) = self.ext_pending.take() else {
            return;
        };
        match extensions::commit_staged(&ext.id) {
            Ok(dir) => {
                self.extensions = extensions::installed();
                self.use_standard_session();
                // Without a tab in the normal profile the first one loads it.
                if let Some(profile) = self.extension_profile() {
                    self.load_extension(&profile, &ext.id, &dir, true, true);
                } else {
                    self.ext_synced = false;
                    self.ext_new = Some(ext.id);
                }
            }
            Err(e) => self.notice = Some(format!("Could not add the extension: {e}")),
        }
        self.push_state();
    }

    /// The engine blocks extensions in InPrivate tabs, so using one means a
    /// Standard Session. The normal tabs move over with their cookies, which are
    /// stored on disk from then on, and load their page again. Incognito tabs
    /// stay as they are.
    fn use_standard_session(&mut self) {
        if !self.prefs.keep_session {
            self.prefs.keep_session = true;
            let _ = self.prefs.save();
        }
        if self.gathering.is_some() || self.recovering {
            return;
        }
        // What was done in an incognito tab must not end up on disk. Once there
        // was one, only the cookies of the pages in the normal tabs are taken.
        let (most, method) = if self.incognito_used {
            (usize::MAX, "Network.getCookies")
        } else {
            (1, "Network.getAllCookies")
        };
        let from: Vec<Source> = self
            .tabs
            .iter()
            .filter(|t| t.in_private && !t.incognito)
            .filter_map(|t| t.webview.clone())
            .take(most)
            .map(|wv| Source {
                wv,
                to_private: false,
                only_session: false,
                method,
            })
            .collect();
        self.gather(from, false);
    }

    fn move_to_standard(&mut self) {
        for idx in 0..self.tabs.len() {
            let t = &mut self.tabs[idx];
            if !t.in_private || t.incognito {
                continue;
            }
            if let Some(c) = t.controller.take() {
                unsafe {
                    let _ = c.Close();
                }
            }
            t.in_private = false;
            t.webview = None;
            t.scripts.clear();
            t.popup = None;
            t.opener = None;
            t.loading = false;
            t.retries = 0;
            if t.wants.is_none() {
                t.wants = Some(t.url.clone());
            }
            let id = t.id;
            self.create_tab_view(id, false);
        }
    }

    /// The profile extensions live in, once a normal tab has opened it.
    fn extension_profile(&self) -> Option<ICoreWebView2Profile7> {
        let wv = self
            .tabs
            .iter()
            .filter(|t| !t.in_private)
            .find_map(|t| t.webview.as_ref())?;
        unsafe {
            wv.cast::<ICoreWebView2_13>()
                .ok()?
                .Profile()
                .ok()?
                .cast()
                .ok()
        }
    }

    /// Once per engine: load what is installed here but unknown to the profile
    /// and bring its on/off state in line.
    fn sync_extensions(&mut self) {
        if self.ext_synced || self.extensions.is_empty() {
            return;
        }
        let Some(profile) = self.extension_profile() else {
            return;
        };
        self.ext_synced = true;
        for_each_extension(&profile.clone(), move |known| {
            with_app(move |a| {
                for e in a.extensions.clone() {
                    match known.iter().find(|(id, _)| *id == e.id) {
                        Some((_, ext)) => enable_extension(ext, e.enabled),
                        None => {
                            let new = a.ext_new.as_ref() == Some(&e.id);
                            a.load_extension(&profile, &e.id, &e.dir, e.enabled, new);
                        }
                    }
                }
            });
        });
    }

    fn load_extension(
        &mut self,
        profile: &ICoreWebView2Profile7,
        id: &str,
        dir: &std::path::Path,
        enabled: bool,
        announce: bool,
    ) {
        let id = id.to_string();
        let h = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |hr, ext| {
            let error = match (&ext, hr) {
                (Some(ext), _) => {
                    if !enabled {
                        enable_extension(ext, false);
                    }
                    None
                }
                (None, Err(e)) => Some(e.message()),
                (None, Ok(())) => Some("unknown error".into()),
            };
            with_app(move |a| a.on_extension_loaded(&id, error, announce));
            Ok(())
        }));
        let r = unsafe { profile.AddBrowserExtension(&HSTRING::from(dir.as_os_str()), &h) };
        if let Err(e) = r {
            self.notice = Some(format!("Could not load the extension: {}", e.message()));
        }
    }

    fn on_extension_loaded(&mut self, id: &str, error: Option<String>, announce: bool) {
        let name = self
            .extensions
            .iter()
            .find(|e| e.id == id)
            .map_or_else(|| id.to_string(), |e| e.name.clone());
        if let Some(e) = error {
            self.notice = Some(format!("{name} could not be loaded: {e}"));
            if announce {
                extensions::delete(id);
                self.extensions = extensions::installed();
            }
        } else if announce {
            self.notice = Some(format!("{name} added. Reload open pages to use it there."));
            // The tabs were reopened for it a moment ago, possibly before it
            // was ready.
            if self.ext_new.take().is_some() {
                if let Some(t) = self.tabs.get(self.active).filter(|t| is_web_url(&t.url)) {
                    if let Some(wv) = &t.webview {
                        unsafe {
                            let _ = wv.Reload();
                        }
                    }
                }
            }
        }
        self.push_state();
    }

    fn toggle_extension(&mut self, id: &str, on: bool) {
        let Some(e) = self.extensions.iter_mut().find(|e| e.id == id) else {
            return;
        };
        e.enabled = on;
        extensions::set_enabled(id, on);
        self.find_extension(id, move |ext| enable_extension(&ext, on));
        self.push_state();
    }

    fn remove_extension(&mut self, id: &str) {
        if !self.extensions.iter().any(|e| e.id == id) {
            return;
        }
        self.find_extension(id, |ext| {
            let h = BrowserExtensionRemoveCompletedHandler::create(Box::new(|_hr| Ok(())));
            unsafe {
                let _ = ext.Remove(&h);
            }
        });
        // Also covers a private session, where the engine cannot be asked: it
        // drops an extension whose folder is gone.
        extensions::delete(id);
        self.extensions.retain(|e| e.id != id);
        self.push_state();
    }

    fn find_extension(&self, id: &str, f: impl FnOnce(ICoreWebView2BrowserExtension) + 'static) {
        let Some(profile) = self.extension_profile() else {
            return;
        };
        let id = id.to_string();
        for_each_extension(&profile, move |known| {
            if let Some((_, ext)) = known.into_iter().find(|(i, _)| *i == id) {
                f(ext);
            }
        });
    }

    /// Open the extension's popup or settings page in a tab.
    fn open_extension(&mut self, id: &str, options: bool) {
        let Some(e) = self.extensions.iter().find(|e| e.id == id && e.enabled) else {
            return;
        };
        let page = if options { &e.options } else { &e.popup };
        if let Some(page) = page {
            let url = format!("chrome-extension://{id}/{}", page.trim_start_matches('/'));
            self.use_standard_session();
            self.new_tab(Some(url), true);
        }
    }

    fn with_active(&mut self, f: impl FnOnce(&ICoreWebView2)) {
        if let Some(wv) = self.tabs.get(self.active).and_then(|t| t.webview.clone()) {
            f(&wv);
        }
        self.push_state();
    }

    /// Close everything that belongs to the current identity and return the
    /// storage that still has to be wiped.
    fn end_identity(&mut self) -> Vec<ICoreWebView2Profile2> {
        self.cookies.clear();
        self.incognito_used = false;
        self.jars.iter().for_each(|j| j.clear());
        // A new identity means a new canvas key as well as fresh storage.
        self.seed.rotate();
        // Take the profiles while the webviews still exist, then close every
        // tab before clearing so no page can write data back afterwards. The
        // tabs are not closed through `close_tab`: that opens a replacement
        // and records them as recently closed.
        let profiles = self.profiles();
        for tab in self.tabs.drain(..) {
            if let Some(c) = tab.controller {
                unsafe {
                    let _ = c.Close();
                }
            }
        }
        self.active = 0;
        self.history.remove(0, u64::MAX, None);
        self.session.closed.clear();
        self.session.tabs.clear();
        let _ = self.session.save();
        self.bookmarks = store::load_bookmarks();
        self.downloads.clear();
        self.dl_ops.clear();
        self.find_open = false;
        self.push_state();
        profiles
    }

    /// The storage profiles reachable from the live webviews (the UI's and
    /// every tab's): at most one persistent and one InPrivate.
    fn profiles(&self) -> Vec<ICoreWebView2Profile2> {
        let mut seen: Vec<bool> = Vec::new();
        let mut out = Vec::new();
        let webviews = self
            .chrome
            .iter()
            .map(|c| &c.webview)
            .chain(self.tabs.iter().filter_map(|t| t.webview.as_ref()));
        for wv in webviews {
            let Ok(w13) = wv.cast::<ICoreWebView2_13>() else {
                continue;
            };
            let Ok(profile) = (unsafe { w13.Profile() }) else {
                continue;
            };
            let mut in_private = BOOL(0);
            let _ = unsafe { profile.IsInPrivateModeEnabled(&mut in_private) };
            if seen.contains(&in_private.as_bool()) {
                continue;
            }
            if let Ok(p2) = profile.cast::<ICoreWebView2Profile2>() {
                seen.push(in_private.as_bool());
                out.push(p2);
            }
        }
        out
    }

    // ---------------------------------------------------------------- keyboard

    fn on_key(&mut self, vk: u32) -> bool {
        let (ctrl, shift, alt) = unsafe {
            (
                GetKeyState(0x11) < 0,
                GetKeyState(0x10) < 0,
                GetKeyState(0x12) < 0,
            )
        };
        const F5: u32 = 0x74;
        const ESC: u32 = 0x1B;
        const TAB: u32 = 0x09;
        const LEFT: u32 = 0x25;
        const RIGHT: u32 = 0x27;
        const PLUS: u32 = 0xBB;
        const MINUS: u32 = 0xBD;
        const ADD: u32 = 0x6B;
        const SUB: u32 = 0x6D;
        const ZERO: u32 = 0x30;

        const DELETE: u32 = 0x2E;
        if ctrl && shift && vk == DELETE {
            self.open_panel("clear");
            return true;
        }
        if ctrl && shift && (vk == 0x54 || vk == 0x09 || vk == 0x4E || vk == 0x42) {
            // Ctrl+Shift+T (reopen), Ctrl+Shift+Tab (previous tab),
            // Ctrl+Shift+N (incognito tab), Ctrl+Shift+B (bookmarks bar)
            if vk == 0x54 {
                self.reopen_closed();
            } else if vk == 0x4E {
                self.new_incognito_tab();
            } else if vk == 0x42 {
                if self
                    .prefs
                    .set_json("show_bookmarks", &json!(!self.prefs.show_bookmarks))
                {
                    let _ = self.prefs.save();
                    self.apply_pref_side_effects("show_bookmarks");
                    self.push_state();
                }
            } else {
                self.cycle_tab(-1);
            }
            return true;
        }
        if ctrl && !shift {
            match vk {
                0x54 => {
                    self.new_tab(None, true);
                    return true;
                }
                0x57 => {
                    let id = self.tabs.get(self.active).map(|t| t.id).unwrap_or(0);
                    if id != 0 {
                        self.close_tab(id);
                    }
                    return true;
                }
                0x4C => {
                    self.focus_ui("omnibox");
                    return true;
                }
                0x52 => {
                    self.reload_active();
                    return true;
                }
                0x48 => {
                    self.open_panel("history");
                    return true;
                }
                0x4A => {
                    self.open_panel("downloads");
                    return true;
                }
                0x46 => {
                    self.find_open = true;
                    self.focus_ui("findinput");
                    return true;
                }
                0x44 => {
                    self.toggle_bookmark();
                    return true;
                }
                TAB => {
                    self.cycle_tab(1);
                    return true;
                }
                PLUS | ADD => {
                    let base = self.tabs.get(self.active).map(|t| t.zoom).unwrap_or(1.0);
                    self.set_zoom(base + 0.1);
                    return true;
                }
                MINUS | SUB => {
                    let base = self.tabs.get(self.active).map(|t| t.zoom).unwrap_or(1.0);
                    self.set_zoom(base - 0.1);
                    return true;
                }
                ZERO => {
                    self.set_zoom(1.0);
                    return true;
                }
                _ => {}
            }
        }
        if !ctrl && !alt {
            match vk {
                F5 => {
                    self.reload_active();
                    return true;
                }
                ESC => {
                    if self.find_open {
                        self.close_find();
                        return true;
                    }
                    return false;
                }
                _ => {}
            }
        }
        if alt && vk == LEFT {
            self.go(true);
            return true;
        }
        if alt && vk == RIGHT {
            self.go(false);
            return true;
        }
        false
    }

    /// Move the keyboard focus from the page to a field of the browser UI.
    fn focus_ui(&mut self, field: &str) {
        self.push_state();
        if let Some(ch) = &self.chrome {
            unsafe {
                let _ = ch
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                let _ = ch.webview.ExecuteScript(
                    &HSTRING::from(format!(
                        "(()=>{{const e=document.getElementById('{field}');if(e){{e.focus();e.select();}}}})()"
                    )),
                    &ExecuteScriptCompletedHandler::create(Box::new(|_h, _r: String| Ok(()))),
                );
            }
        }
    }

    // ------------------------------------------------------------------ layout

    pub fn relayout(&self) {
        let (w, h) = window::client_size(self.hwnd);
        let scale = window::dpi_scale(self.hwnd);
        let top = titlebar::top_inset(self.hwnd);
        let chrome_px = ((self.chrome.as_ref().map(|c| c.height_css).unwrap_or(96.0)) * scale)
            .round()
            .clamp(0.0, (h - top).max(0) as f64) as i32;

        if self.smoke {
            self.trace(&format!(
                "relayout: client={}x{} scale={} chrome_px={} chrome_present={} ui_msgs={}",
                w,
                h,
                scale,
                chrome_px,
                self.chrome.is_some(),
                self.ui_msgs
            ));
        }

        let content = RECT {
            left: 0,
            top: top + chrome_px,
            right: w,
            bottom: h,
        };
        let mut lost_focus = false;
        for (i, t) in self.tabs.iter().enumerate() {
            if let Some(v) = &t.rust {
                let on = i == self.active && t.rust_on;
                lost_focus |= !on && v.has_focus();
                v.place(on.then_some(content));
            }
            if let Some(c) = &t.controller {
                webview::set_rasterization(c, scale);
                // SAFETY: same apartment and thread as the controller above.
                let hr = unsafe { c.SetBounds(content) };
                if hr.is_err() {
                    BOUNDS_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if self.smoke {
                    self.trace(&format!(
                        "tab {} bounds {{0,{},,{}}} hr={:?}",
                        t.id,
                        chrome_px,
                        h,
                        hr.map(|_| 0i32)
                    ));
                }
            }
        }

        // Lay the chrome out last so it stays above content webviews. The chrome
        // webview also grows to cover open panels (menus/settings) so they are not
        // hidden behind the page webview. See #15.
        if let Some(ch) = &self.chrome {
            let rect = RECT {
                left: 0,
                top,
                right: w,
                bottom: top + chrome_px,
            };
            webview::set_rasterization(&ch.controller, scale);
            // SAFETY: WebView2 controllers are apartment-threaded and every call
            // here happens on the UI thread that created them; `rect` is a plain
            // POD struct with no interior pointers.
            let hr = unsafe { ch.controller.SetBounds(rect) };
            // A failed SetBounds used to be indistinguishable from a working one:
            // the chrome webview existed, was visible, reported success to its
            // caller, and painted nothing. Count the failures instead.
            if hr.is_err() {
                BOUNDS_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if self.smoke {
                let title = unsafe {
                    let mut p = PWSTR::null();
                    if ch.webview.DocumentTitle(&mut p).is_ok() {
                        webview::take(p)
                    } else {
                        String::new()
                    }
                };
                self.trace(&format!(
                    "chrome bounds {{0,0,{},{}}} hr={:?} title={:?}",
                    w,
                    chrome_px,
                    hr.map(|_| 0i32),
                    title
                ));
            }
        }
        // New webviews are created on top of their siblings.
        titlebar::layout(self.hwnd);
        // Or the keyboard would go to a window that is not there any more.
        if lost_focus {
            self.focus_active_tab();
        }
    }

    fn on_dpi_changed(&mut self, suggested: Option<RECT>) {
        if let Some(r) = suggested {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.relayout();
    }

    fn finish_smoke(&self, ok: bool, status: i32) {
        let out = std::env::var("RUSTCHROME_SMOKE_OUT").unwrap_or_else(|_| "smoke.txt".into());
        let url = self.tabs.first().map(|t| t.url.clone()).unwrap_or_default();
        let text = if ok {
            format!("OK url={url} runtime={}\n", self.runtime)
        } else {
            format!("FAIL status={status} url={url}\n")
        };
        let _ = std::fs::write(out, text);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Whether the page `site` may not load `uri`, given the (ads, trackers) settings.
fn is_blocked(
    filters: &rc_core::filter::FilterList,
    shields: &[rc_core::filter::SiteShield],
    site: Option<&str>,
    uri: &str,
    (ads, trackers): (bool, bool),
) -> bool {
    // The page itself, as opposed to something the page loads.
    if (!ads && !trackers) || site == Some(uri) {
        return false;
    }
    let site_host = site.and_then(rc_core::features::host_of);
    let target_host = rc_core::features::host_of(uri);
    let third = target_host
        .as_deref()
        .zip(site_host.as_deref())
        .map(|(a, b)| rc_core::filter::is_third_party(a, b));
    rc_core::filter::should_block(
        filters,
        shields,
        uri,
        site_host.as_deref(),
        third,
        ads,
        trackers,
    )
}

/// A key pressed in a page of the Rust engine. `true` when it was a shortcut.
pub fn shortcut(vk: u32) -> bool {
    with_app_value(|a| a.on_key(vk)).unwrap_or(false)
}

/// Run `f` now and return its result; `None` while the app is busy.
fn with_app_value<T, F: FnOnce(&mut App) -> T>(f: F) -> Option<T> {
    let app = APP.with(|c| c.borrow().clone())?;
    let out = app.try_borrow_mut().ok().map(|mut a| f(&mut a));
    run_pending(&app);
    out
}

/// Sites that only work with Chromium: video, with or without copy protection,
/// and accounts that turn away browsers they do not know.
fn needs_chromium(host: &str) -> bool {
    const SITES: &[&str] = &[
        // Video and music
        "youtube.com",
        "youtu.be",
        "youtube-nocookie.com",
        "netflix.com",
        "primevideo.com",
        "disneyplus.com",
        "hotstar.com",
        "max.com",
        "hbomax.com",
        "hulu.com",
        "tv.apple.com",
        "music.apple.com",
        "crunchyroll.com",
        "vidio.com",
        "viu.com",
        "wetv.vip",
        "iq.com",
        "iqiyi.com",
        "visionplus.id",
        "rctiplus.com",
        "maxstream.tv",
        "catchplay.com",
        "mola.tv",
        "bstation.tv",
        "bilibili.tv",
        "bilibili.com",
        "vimeo.com",
        "dailymotion.com",
        "twitch.tv",
        "kick.com",
        "tiktok.com",
        "spotify.com",
        "soundcloud.com",
        "joox.com",
        "20.detik.com",
        // Accounts, mail and apps
        "accounts.google.com",
        "mail.google.com",
        "gmail.com",
        "drive.google.com",
        "docs.google.com",
        "meet.google.com",
        "maps.google.com",
        "calendar.google.com",
        "photos.google.com",
        "login.microsoftonline.com",
        "login.live.com",
        "outlook.live.com",
        "outlook.office.com",
        "teams.microsoft.com",
        "web.whatsapp.com",
        "web.telegram.org",
        "instagram.com",
        "facebook.com",
        "x.com",
        "twitter.com",
        "discord.com",
        "zoom.us",
        "figma.com",
        "canva.com",
    ];
    let host = host.trim_end_matches('.');
    SITES.iter().any(|s| {
        host.strip_suffix(s)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    })
}

/// Back from the first page of the Rust engine leads somewhere.
fn has_webview(t: &Tab) -> bool {
    t.webview.is_some()
}

/// Prefix of the addresses of our own pages.
const INTERNAL: &str = "about:rustchrome-";

type Known = Vec<(String, ICoreWebView2BrowserExtension)>;

/// Hand the extensions of a profile, with their ids, to `f`.
fn for_each_extension(profile: &ICoreWebView2Profile7, f: impl FnOnce(Known) + 'static) {
    let h = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |_hr, list| {
        let mut out = Vec::new();
        if let Some(list) = list {
            let mut n = 0u32;
            unsafe {
                let _ = list.Count(&mut n);
                for ext in (0..n).filter_map(|i| list.GetValueAtIndex(i).ok()) {
                    let mut p = PWSTR::null();
                    if ext.Id(&mut p).is_ok() {
                        out.push((webview::take(p), ext));
                    }
                }
            }
        }
        f(out);
        Ok(())
    }));
    unsafe {
        let _ = profile.GetBrowserExtensions(&h);
    }
}

fn enable_extension(ext: &ICoreWebView2BrowserExtension, on: bool) {
    let mut now = BOOL(0);
    unsafe {
        let _ = ext.IsEnabled(&mut now);
        if now.as_bool() != on {
            let h = BrowserExtensionEnableCompletedHandler::create(Box::new(|_hr| Ok(())));
            let _ = ext.Enable(on, &h);
        }
    }
}

/// What the engine reports for a page rendered with `NavigateToString`, and for
/// an empty webview.
fn is_own_address(url: &str) -> bool {
    url.is_empty()
        || url == "about:blank"
        || url
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// Addresses worth restoring in a later run.
fn is_web_url(url: &str) -> bool {
    ["http://", "https://", "file://"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

fn failure_kind(
    args: Option<ICoreWebView2ProcessFailedEventArgs>,
) -> COREWEBVIEW2_PROCESS_FAILED_KIND {
    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED;
    if let Some(args) = args {
        let _ = unsafe { args.ProcessFailedKind(&mut kind) };
    }
    kind
}

/// Permission kinds as stable names, used by the per-site rules.
fn permission_name(kind: COREWEBVIEW2_PERMISSION_KIND) -> &'static str {
    match kind.0 {
        1 => "microphone",
        2 => "camera",
        3 => "geolocation",
        4 => "notifications",
        5 => "sensors",
        6 => "clipboard",
        7 => "downloads",
        8 => "files",
        9 => "autoplay",
        10 => "midi",
        11 => "windows",
        _ => "unknown",
    }
}

fn build_find_js(term: &str, case: bool, back: Option<bool>) -> String {
    let t = serde_json::to_string(term).unwrap_or_else(|_| "\"\"".into());
    // The sheet is a constructed one because a page's security policy can forbid
    // <style> elements. The result must be an object, not a JSON string:
    // ExecuteScript serialises it once more.
    format!(
        r#"(() => {{
  try {{
    const term = {t}, cs = {case}, step = {step};
    if (!term) {{ CSS.highlights.delete('rc-find'); delete window.__rcFind; return {{count:0,index:0}}; }}
    if (!window.__rcFindSheet) {{
      const sheet = new CSSStyleSheet();
      sheet.replaceSync('::highlight(rc-find){{background:#ffe066;color:#000}}');
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
      window.__rcFindSheet = sheet;
    }}
    let f = window.__rcFind;
    if (!step || !f || f.term !== term || f.cs !== cs) {{
      const ranges = [];
      const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT);
      const needle = cs ? term : term.toLowerCase();
      let node;
      while (ranges.length < 3000 && (node = walker.nextNode())) {{
        if (/^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(node.parentNode && node.parentNode.nodeName)) continue;
        const text = node.nodeValue || '';
        const hay = cs ? text : text.toLowerCase();
        // A few letters change length in lower case, which shifts the offsets.
        if (hay.length !== text.length) continue;
        let from = 0, i;
        while (ranges.length < 3000 && (i = hay.indexOf(needle, from)) !== -1) {{
          const r = document.createRange();
          r.setStart(node, i); r.setEnd(node, i + needle.length);
          ranges.push(r); from = i + needle.length;
        }}
      }}
      f = window.__rcFind = {{ term, cs, ranges, at: 0 }};
      CSS.highlights.set('rc-find', new Highlight(...ranges));
    }} else if (f.ranges.length) {{
      f.at = (f.at + step + f.ranges.length) % f.ranges.length;
    }}
    const r = f.ranges[f.at];
    const el = r && r.startContainer.parentElement;
    if (el) el.scrollIntoView({{block:'center', behavior:'instant'}});
    return {{count: f.ranges.length, index: f.ranges.length ? f.at + 1 : 0}};
  }} catch (e) {{ return {{count:0,index:0,error:String(e)}}; }}
}})()"#,
        step = match back {
            None => 0,
            Some(false) => 1,
            Some(true) => -1,
        },
    )
}

/// Put "Open link in new tab" where the engine offers a new window, which this
/// browser does not have.
unsafe fn offer_new_tab(
    env: &ICoreWebView2Environment,
    args: &ICoreWebView2ContextMenuRequestedEventArgs,
    id: u64,
) -> windows::core::Result<()> {
    let target = args.ContextMenuTarget()?;
    let mut is_link = BOOL(0);
    target.HasLinkUri(&mut is_link)?;
    if !is_link.as_bool() {
        return Ok(());
    }
    let mut p = PWSTR::null();
    target.LinkUri(&mut p)?;
    let uri = webview::take(p);
    if !rc_core::is_allowed_navigation(&uri) {
        return Ok(());
    }
    let item = env
        .cast::<ICoreWebView2Environment9>()?
        .CreateContextMenuItem(
            h!("Open link in new tab"),
            None,
            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
        )?;
    let chosen = CustomItemSelectedEventHandler::create(Box::new(move |_s, _a| {
        let uri = uri.clone();
        with_app(move |a| a.open_behind(id, uri));
        Ok(())
    }));
    let mut t = 0i64;
    item.add_CustomItemSelected(&chosen, &mut t)?;

    let items = args.MenuItems()?;
    let mut count = 0u32;
    items.Count(&mut count)?;
    let mut at = 0;
    for i in 0..count {
        let mut p = PWSTR::null();
        items.GetValueAtIndex(i)?.Name(&mut p)?;
        if webview::take(p) == "openLinkInNewWindow" {
            items.RemoveValueAtIndex(i)?;
            at = i;
            break;
        }
    }
    items.InsertValueAtIndex(at, &item)
}

/// A cookie as `Network.getAllCookies` tells it, the way `Network.setCookie`
/// wants it.
fn cookie_param(c: &Value) -> Value {
    let mut p = json!({});
    for k in [
        "name",
        "value",
        "path",
        "secure",
        "httpOnly",
        "sameSite",
        "priority",
        "sourceScheme",
        "sourcePort",
        "partitionKey",
    ] {
        if !c[k].is_null() {
            p[k] = c[k].clone();
        }
    }
    if c["session"] != true {
        p["expires"] = c["expires"].clone();
    }
    let domain = c["domain"].as_str().unwrap_or_default();
    if domain.starts_with('.') {
        p["domain"] = json!(domain);
    } else {
        // Only for this host. With a domain it would become one for its
        // subdomains too, which a `__Host-` cookie may not be.
        let scheme = if c["secure"] == true { "https" } else { "http" };
        let path = c["path"].as_str().unwrap_or("/");
        p["url"] = json!(format!("{scheme}://{domain}{path}"));
    }
    p
}

/// The engine only gives access to a profile while a webview uses it. When the
/// last tab on the disk profile is gone, open it once more so that it is wiped
/// too. The caller closes the returned controller afterwards.
fn add_disk_profile(profiles: &mut Vec<ICoreWebView2Profile2>) -> Option<ICoreWebView2Controller> {
    let (env, hwnd) = with_app_value(|a| a.on_disk.then(|| (a.env.clone(), a.hwnd)))??;
    let on_disk = |p: &ICoreWebView2Profile2| {
        let mut in_private = BOOL(1);
        let _ = unsafe { p.IsInPrivateModeEnabled(&mut in_private) };
        !in_private.as_bool()
    };
    if profiles.iter().any(on_disk) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let made = Rc::new(RefCell::new(None));
    let slot = made.clone();
    webview::create_controller(&env, hwnd, false, move |res| {
        *slot.borrow_mut() = res.ok();
        let _ = tx.send(());
    })
    .ok()?;
    pump_until(rx, Duration::from_secs(3));
    let created = made.borrow_mut().take()?;
    let profile = created
        .webview
        .cast::<ICoreWebView2_13>()
        .and_then(|w| unsafe { w.Profile() })
        .and_then(|p| p.cast());
    profiles.extend(profile);
    Some(created.controller)
}

/// Delete what the user chose, in every profile, and report back when all of
/// them are done. The pages stay open.
fn clear_chosen_data() {
    let Some((Some(what), mut profiles)) = with_app_value(|a| (a.clearing, a.profiles())) else {
        return;
    };
    let opened = add_disk_profile(&mut profiles);
    let left = Rc::new(Cell::new(profiles.len()));
    let all_ok = Rc::new(Cell::new(true));
    let finished = {
        let (left, all_ok) = (left.clone(), all_ok.clone());
        Rc::new(move |ok: bool| {
            all_ok.set(all_ok.get() && ok);
            left.set(left.get() - 1);
            if left.get() == 0 {
                if let Some(c) = &opened {
                    let _ = unsafe { c.Close() };
                }
                let ok = all_ok.get();
                with_app(move |a| a.data_cleared(ok));
            }
        })
    };
    for p in &profiles {
        let report = finished.clone();
        let h = ClearBrowsingDataCompletedHandler::create(Box::new(move |r| {
            report(r.is_ok());
            Ok(())
        }));
        let started = unsafe {
            if what.from == 0 {
                p.ClearBrowsingData(what.kinds, &h)
            } else {
                let (from, to) = (what.from as f64 / 1000.0, history::now() as f64 / 1000.0);
                p.ClearBrowsingDataInTimeRange(what.kinds, from, to, &h)
            }
        };
        if started.is_err() {
            finished(false);
        }
    }
}

/// Wipe the browsing data of each profile, waiting at most `timeout` for each.
fn clear_profiles(profiles: &[ICoreWebView2Profile2], timeout: Duration) {
    for profile in profiles {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let h = ClearBrowsingDataCompletedHandler::create(Box::new(move |_hr| {
            let _ = tx.send(());
            Ok(())
        }));
        if unsafe { profile.ClearBrowsingDataAll(&h) }.is_ok() {
            pump_until(rx, timeout);
        }
    }
}

/// Dispatch messages while waiting for an async completion, with a deadline so
/// shutdown can never hang on a stuck WebView2 call.
fn pump_until(rx: std::sync::mpsc::Receiver<()>, timeout: Duration) {
    let start = Instant::now();
    loop {
        if rx.try_recv().is_ok() {
            return;
        }
        if start.elapsed() > timeout {
            return;
        }
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                // Meant for the main loop; swallowing it would leave the
                // process running without a window.
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if rx.try_recv().is_ok() {
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ------------------------------------------------------------- window messages

pub unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(res) = titlebar::handle_frame_message(hwnd, msg, wp, lp) {
        return res;
    }
    match msg {
        WM_SIZE => {
            with_app(|a| a.relayout());
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // lParam points at a RECT suggested by Windows. Copied here: it is
            // only valid during this message.
            let suggested = (lp.0 != 0).then(|| *(lp.0 as *const RECT));
            with_app(move |a| a.on_dpi_changed(suggested));
            LRESULT(0)
        }
        WM_SETFOCUS => {
            // Not deferred: late, it would take the focus back from the UI.
            with_app_value(|a| a.focus_active_tab());
            LRESULT(0)
        }
        WM_CLOSE => {
            match with_app_value(|a| std::mem::replace(&mut a.closing, true)) {
                Some(false) => run_shutdown(hwnd),
                // Asked again while shutting down: stop waiting.
                Some(true) => {
                    let _ = DestroyWindow(hwnd);
                }
                // In the middle of something; close when it is done.
                None => with_app(|a| {
                    let _ = PostMessageW(Some(a.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }),
            }
            LRESULT(0)
        }
        WM_NEW_IDENTITY => {
            if let Some(mut profiles) = with_app_value(App::end_identity) {
                let opened = add_disk_profile(&mut profiles);
                clear_profiles(&profiles, Duration::from_secs(2));
                if let Some(c) = opened {
                    let _ = unsafe { c.Close() };
                }
                with_app(|a| {
                    if !a.closing {
                        a.new_tab(None, true);
                    }
                });
            }
            LRESULT(0)
        }
        WM_CLEAR_DATA => {
            clear_chosen_data();
            LRESULT(0)
        }
        WM_RUST => {
            with_app(App::on_rust_events);
            LRESULT(0)
        }
        WM_VPN => {
            with_app(|a| a.push_state());
            LRESULT(0)
        }
        WM_VPN_FILE => {
            with_app(App::on_vpn_file);
            LRESULT(0)
        }
        WM_PASSWORDS => {
            with_app(App::on_password_event);
            LRESULT(0)
        }
        WM_RESTART_ENGINE if wp.0 != 0 => {
            with_app(move |a| a.on_deadline(wp.0));
            LRESULT(0)
        }
        WM_RESTART_ENGINE => {
            start_engine_again("The VPN is ready");
            LRESULT(0)
        }
        WM_EXTENSION => {
            with_app(App::on_extension_prepared);
            LRESULT(0)
        }
        WM_RECOVER_ENGINE => {
            recover_engine();
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl App {
    fn focus_active_tab(&self) {
        if let Some(v) = self.active_rust() {
            return v.focus();
        }
        if let Some(c) = self
            .tabs
            .get(self.active)
            .and_then(|t| t.controller.clone())
        {
            unsafe {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }
}

/// The engine process is gone and took every webview with it: start another and
/// reopen the tabs.
fn recover_engine() {
    if with_app_value(|a| a.note_crash() && !a.closing) != Some(true) {
        return;
    }
    start_engine_again("The browser engine was restarted");
}

fn start_engine_again(notice: &'static str) {
    let Some(Some(proxy)) = with_app_value(|a| (!a.closing).then(|| a.vpn.port())) else {
        return;
    };
    let env = webview::create_environment(proxy);
    with_app(move |a| match env {
        Ok(env) => {
            a.proxied = proxy.is_some();
            a.rebuild(env);
            a.notice = Some(notice.into());
        }
        Err(e) => a.fatal(&e),
    });
}

/// Close controllers, clear browsing data (bounded), then destroy the window.
fn run_shutdown(hwnd: HWND) {
    let mut profiles: Vec<ICoreWebView2Profile2> = Vec::new();
    let mut controllers: Vec<ICoreWebView2Controller> = Vec::new();

    with_app_value(|a| {
        for t in &a.tabs {
            if let Some(c) = &t.controller {
                controllers.push(c.clone());
            }
        }
        // A Standard Session keeps cookies and logins between launches.
        if a.prefs.clear_on_exit() {
            profiles = a.profiles();
        }
    });

    let clear = with_app_value(|a| a.prefs.clear_on_exit()) == Some(true);
    controllers.extend(clear.then(|| add_disk_profile(&mut profiles)).flatten());
    clear_profiles(&profiles, Duration::from_secs(3));

    // A clean exit: the session is no longer "dirty", so the next start does
    // not treat this as a crash.
    with_app_value(|a| {
        a.session.dirty = false;
        a.session.tabs.clear();
        if a.prefs.clear_on_exit() {
            a.history.remove(0, u64::MAX, None);
            a.session.closed.clear();
        }
        let _ = a.session.save();
    });

    for c in controllers {
        unsafe {
            let _ = c.Close();
        }
    }
    // Lets the VPN server know, so it frees the address at once.
    if with_app_value(|a| a.vpn.is_on().then(|| a.vpn.stop()))
        .flatten()
        .is_some()
    {
        std::thread::sleep(Duration::from_millis(150));
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn watch_passwords(wv: &ICoreWebView2, id: u64) {
    passwords::watch(wv, move |r, context| {
        with_app(move |a| a.on_password_report(id, r, context));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_and_accounts_open_with_chromium() {
        for h in ["youtube.com", "www.netflix.com", "mail.google.com", "x.com"] {
            assert!(needs_chromium(h), "{h}");
        }
        for h in [
            "www.detik.com",
            "netflix.com.evil.test",
            "fox.com",
            "google.com",
        ] {
            assert!(!needs_chromium(h), "{h}");
        }
    }

    #[test]
    fn own_pages_never_look_like_addresses() {
        assert!(is_own_address("data:text/html;charset=utf-8;base64,PCFk"));
        assert!(is_own_address("about:blank") && is_own_address(""));
        assert!(!is_own_address("https://a.test/?u=data:x"));
        assert!(is_web_url("https://a.test/"));
        assert!(!is_web_url("data:text/html,x") && !is_web_url("about:blank"));
    }

    #[test]
    fn find_script_steps_in_the_asked_direction() {
        assert!(build_find_js("a", false, None).contains("step = 0"));
        assert!(build_find_js("a", false, Some(false)).contains("step = 1"));
        assert!(build_find_js("a", false, Some(true)).contains("step = -1"));
    }
}
