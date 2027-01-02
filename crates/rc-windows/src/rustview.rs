//! A page shown by our own engine (`peramban-engine`) instead of WebView2: a
//! child window that paints, scrolls and passes on what the user does. Loading,
//! layout and the page's scripts happen in a process per page, see [`serve`].
//!
//! # Unsafe contract
//!
//! Same as `window.rs`: windows are only touched on the UI thread. The state
//! lives in this module because Windows sends messages to the view while `App`
//! is borrowed, and it is never borrowed across a call that can send one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peramban_engine::layout::Picture;
use peramban_engine::page::{self, Event, Msg, Options, Start};
use peramban_engine::paint::{Bar, Painter, Target};
use peramban_engine::scene::{Draw, Rect, Scene, Shape};
use peramban_engine::wire::{self, Remote};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyState, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{app, window};

const CLASS: PCWSTR = w!("PerambanRustView");
/// Sites send what they know to work in Chrome. Our own name comes last.
pub const AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36 PerambanEngine/0.1";
/// The argument that makes this program the process of a page.
const PAGE: &str = "--rust-page";
/// Memory for one page.
const MEMORY: usize = 2 << 30;
/// CSS pixels for an arrow key.
const LINE: f32 = 48.0;

/// What the page threads report: tab, load and event. `WM_RUST` announces it.
static EVENTS: Mutex<Vec<(u64, u32, Event)>> = Mutex::new(Vec::new());

pub fn take_events() -> Vec<(u64, u32, Event)> {
    std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Was this process started for a page? Then it ends here.
pub fn serve() {
    if std::env::args_os().nth(1).is_some_and(|a| a == PAGE) {
        wire::serve();
        std::process::exit(0);
    }
}

/// Processes of pages end together with the browser, whatever happens to it.
fn guard(child: &std::process::Child) {
    thread_local! {
        static JOB: Option<HANDLE> = unsafe {
            CreateJobObjectW(None, None).ok().filter(|job| {
                let mut i = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
                i.ProcessMemoryLimit = MEMORY;
                SetInformationJobObject(
                    *job,
                    JobObjectExtendedLimitInformation,
                    (&raw const i).cast(),
                    std::mem::size_of_val(&i) as u32,
                )
                .is_ok()
            })
        };
    }
    JOB.with(|job| {
        if let Some(job) = job {
            let _ = unsafe { AssignProcessToJobObject(*job, HANDLE(child.as_raw_handle())) };
        }
    });
}

/// A `<select>`: its number, place in the window, and choices with the current.
pub type Choice = (usize, f32, f32, Vec<String>, usize);

const WM_CHOOSE: u32 = WM_APP + 1;

fn choose(hwnd: HWND) {
    let Some(((id, x, y, list, now), k)) =
        with(hwnd, |s| Some((s.choice.take()?, s.scale(hwnd)))).flatten()
    else {
        return;
    };
    let mut at = POINT {
        x: (x * k) as i32,
        y: (y * k) as i32,
    };
    let picked = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        for (i, text) in list.iter().enumerate() {
            let on = if i == now { MF_CHECKED } else { MF_STRING };
            let text = text.replace('&', "&&");
            let _ = AppendMenuW(m, on, i + 1, &HSTRING::from(text));
        }
        let _ = ClientToScreen(hwnd, &mut at);
        let flags = TPM_RETURNCMD | TPM_LEFTBUTTON;
        let picked = TrackPopupMenu(m, flags, at.x, at.y, None, hwnd, None);
        let _ = DestroyMenu(m);
        picked.0
    };
    if picked > 0 {
        tell(hwnd, Msg::Chosen(id, picked as usize - 1));
    }
}

/// What the user did in the page.
pub enum Act {
    Open(String),
    OpenBehind(String),
    /// Show this page with the other engine.
    Switch,
    Back,
    Reload,
}

/// Where to go once there is enough of the page.
enum Want {
    Nothing,
    To(f32),
    Name(String),
}

struct State {
    tab: u64,
    scene: Option<Arc<Scene>>,
    /// A page of our own, laid out here.
    own: Option<(String, String)>,
    zoom: f64,
    dark: bool,
    x: f32,
    y: f32,
    want: Want,
    needle: String,
    hits: Vec<Rect>,
    hit: usize,
    painter: Painter,
    pixels: Vec<u32>,
    /// The size for which `pixels` are.
    drawn: (usize, usize),
    pressed: Option<String>,
    remote: Option<Remote>,
    sent: Option<page::View>,
    /// How far the page knows that it is scrolled.
    told: (f32, f32),
    /// Keys go to a text field.
    typing: bool,
    moved: Instant,
    shown: bool,
    choice: Option<Choice>,
}

thread_local! {
    static STATES: RefCell<HashMap<isize, Rc<RefCell<State>>>> = RefCell::default();
}

/// Run `f` on the state of a view, unless it is gone or in use.
fn with<T>(hwnd: HWND, f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let s = STATES
        .try_with(|m| m.borrow().get(&(hwnd.0 as isize)).cloned())
        .ok()??;
    let mut s = s.try_borrow_mut().ok()?;
    Some(f(&mut s))
}

impl State {
    fn scale(&self, hwnd: HWND) -> f32 {
        (window::dpi_scale(hwnd) * self.zoom) as f32
    }

    /// The size of the window in CSS pixels.
    fn view(&self, hwnd: HWND) -> page::View {
        let (w, h) = window::client_size(hwnd);
        let scale = self.scale(hwnd);
        page::View {
            width: (w as f32 / scale).max(50.0),
            height: (h as f32 / scale).max(50.0),
            dark: self.dark,
        }
    }

    fn set_scene(&mut self, scene: Arc<Scene>, hwnd: HWND) {
        // It remembers pictures by their address, which can be used again.
        if self.own.is_some() {
            self.painter.forget_images();
        }
        self.hits = scene.find(&self.needle);
        self.hit = self.hit.min(self.hits.len().saturating_sub(1));
        match &self.want {
            Want::To(y) => self.y = *y,
            Want::Name(n) => self.y = scene.anchors.get(n).copied().unwrap_or(self.y),
            Want::Nothing => {}
        }
        self.scene = Some(scene);
        self.clamp(hwnd);
    }

    fn clamp(&mut self, hwnd: HWND) {
        let v = self.view(hwnd);
        let (w, h) = self
            .scene
            .as_ref()
            .map_or((0.0, 0.0), |s| (s.width, s.height));
        self.x = self.x.clamp(0.0, (w - v.width).max(0.0));
        self.y = self.y.clamp(0.0, (h - v.height).max(0.0));
    }

    fn link_at(&self, hwnd: HWND, lp: LPARAM) -> Option<String> {
        let (x, y) = point(lp);
        let k = self.scale(hwnd);
        self.scene
            .as_ref()?
            .link_at(x as f32 / k, y as f32 / k, (self.x, self.y))
            .map(str::to_string)
    }
}

/// Pass something on to the page. `false` if none of a website is shown.
fn tell(hwnd: HWND, m: Msg) -> bool {
    with(hwnd, |s| s.remote.as_ref().map(|r| r.send(m)))
        .flatten()
        .is_some()
}

fn held() -> u8 {
    let down = |k: i32| unsafe { GetKeyState(k) < 0 };
    u8::from(down(0x11)) | u8::from(down(0x10)) << 1 | u8::from(down(0x12)) << 2
}

fn mouse(hwnd: HWND, what: &'static str, lp: LPARAM, button: u8) -> bool {
    let (x, y) = point(lp);
    let Some(k) = with(hwnd, |s| s.scale(hwnd)) else {
        return false;
    };
    let m = Msg::Mouse(what, x as f32 / k, y as f32 / k, button, held());
    tell(hwnd, m)
}

fn point(lp: LPARAM) -> (i32, i32) {
    (
        i32::from(lp.0 as u16 as i16),
        i32::from((lp.0 >> 16) as u16 as i16),
    )
}

struct Entry {
    url: String,
    y: f32,
}

/// Which page of the tab's list to load.
#[derive(Clone, Copy, PartialEq)]
pub enum Go {
    New,
    /// This many steps from the current one.
    Step(isize),
}

pub struct View {
    hwnd: HWND,
    tab: u64,
    entries: Vec<Entry>,
    at: usize,
    load: u32,
}

impl Drop for View {
    fn drop(&mut self) {
        let _ = STATES.try_with(|m| m.borrow_mut().remove(&(self.hwnd.0 as isize)));
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl View {
    pub fn new(parent: HWND, tab: u64) -> Option<View> {
        static CLASS_READY: std::sync::Once = std::sync::Once::new();
        let hinst = window::instance();
        CLASS_READY.call_once(|| unsafe {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst,
                lpszClassName: CLASS,
                ..Default::default()
            });
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("Peramban Rust engine"),
                WS_CHILD | WS_CLIPSIBLINGS | WS_VSCROLL,
                0,
                0,
                100,
                100,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
        }
        .ok()?;
        let state = State {
            tab,
            scene: None,
            own: None,
            zoom: 1.0,
            dark: false,
            x: 0.0,
            y: 0.0,
            want: Want::Nothing,
            needle: String::new(),
            hits: Vec::new(),
            hit: 0,
            painter: Painter::default(),
            pixels: Vec::new(),
            drawn: (0, 0),
            pressed: None,
            remote: None,
            sent: None,
            told: (0.0, 0.0),
            typing: false,
            moved: Instant::now(),
            shown: false,
            choice: None,
        };
        STATES.with(|m| {
            m.borrow_mut()
                .insert(hwnd.0 as isize, Rc::new(RefCell::new(state)))
        });
        Some(View {
            hwnd,
            tab,
            entries: Vec::new(),
            at: 0,
            load: 0,
        })
    }

    pub fn is_current(&self, load: u32) -> bool {
        self.load == load
    }

    pub fn url(&self, step: isize) -> Option<&str> {
        let i = self.at.checked_add_signed(step)?;
        self.entries.get(i).map(|e| e.url.as_str())
    }

    pub fn set_url(&mut self, url: &str) {
        if let Some(e) = self.entries.get_mut(self.at) {
            e.url = url.to_string();
        }
    }

    /// Forget the page that turned out not to be one. Is there another?
    pub fn drop_current(&mut self) -> bool {
        if self.at < self.entries.len() {
            self.entries.remove(self.at);
        }
        self.at = self.at.saturating_sub(1);
        !self.entries.is_empty()
    }

    /// Start as if nothing was opened yet.
    pub fn forget(&mut self) {
        self.entries.clear();
        self.at = 0;
    }

    /// Load a page; `hwnd_main` is told about the progress.
    pub fn load(&mut self, hwnd_main: HWND, from: &Start, go: Go, o: Options, dark: bool) {
        let url = from.url.as_str();
        let y = with(self.hwnd, |s| s.y).unwrap_or(0.0);
        if let Some(e) = self.entries.get_mut(self.at) {
            e.y = y;
        }
        let want = match go {
            Go::New => {
                let keep = (self.at + 1).min(self.entries.len());
                self.entries.truncate(keep);
                self.entries.push(Entry {
                    url: url.to_string(),
                    y: 0.0,
                });
                self.at = self.entries.len() - 1;
                match url.split_once('#') {
                    Some((_, name)) if !name.is_empty() => Want::Name(unescape(name)),
                    _ => Want::To(0.0),
                }
            }
            Go::Step(n) => {
                self.at = self
                    .at
                    .saturating_add_signed(n)
                    .min(self.entries.len().saturating_sub(1));
                Want::To(self.entries.get(self.at).map_or(0.0, |e| e.y))
            }
        };
        self.load = self.load.wrapping_add(1);
        let hwnd = self.hwnd;
        let view = with(hwnd, |s| {
            s.dark = dark;
            s.own = None;
            s.want = want;
            s.pressed = None;
            s.remote = None;
            s.typing = false;
            s.told = (0.0, 0.0);
            s.painter.forget_page();
            if go != Go::Step(0) {
                // Never the old page under the new address.
                s.scene = None;
                s.hits.clear();
            }
            let v = s.view(hwnd);
            s.sent = Some(v);
            v
        });
        let Some(view) = view else { return };
        self.refresh();
        let (tab, load, main) = (self.tab, self.load, hwnd_main.0 as isize);
        let tell = move |e: Event| {
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((tab, load, e));
            let main = HWND(main as *mut core::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(main), app::WM_RUST, WPARAM(0), LPARAM(0));
            }
        };
        let fail = tell;
        let remote = std::env::current_exe().and_then(|exe| {
            let mut c = std::process::Command::new(exe);
            // Without a console window.
            c.arg(PAGE).creation_flags(0x0800_0000);
            Remote::open(&mut c, guard, from, view, o, tell)
        });
        match remote {
            Ok(r) => {
                with(hwnd, |s| {
                    if !s.shown {
                        r.send(Msg::Seen(false));
                    }
                    s.remote = Some(r);
                });
            }
            Err(e) => fail(Event::Failed(url.to_string(), e.to_string())),
        }
    }

    /// Load nothing more.
    pub fn stop(&self) {
        with(self.hwnd, |s| {
            if let Some(r) = &s.remote {
                r.stop();
            }
        });
    }

    /// Another engine shows this tab now: the page is not needed any longer.
    pub fn close(&self) {
        with(self.hwnd, |s| s.remote = None);
    }

    /// The page moves itself.
    pub fn scrolled(&self, x: f32, y: f32) {
        let hwnd = self.hwnd;
        with(hwnd, |s| {
            s.want = Want::Nothing;
            (s.x, s.y) = (x, y);
            s.told = (x, y);
            s.clamp(hwnd);
        });
        self.refresh();
    }

    pub fn set_typing(&self, on: bool) {
        with(self.hwnd, |s| s.typing = on);
    }

    /// A new frame of a video.
    pub fn film(&self, n: u64, frame: Arc<Picture>) {
        let hwnd = self.hwnd;
        with(hwnd, |s| {
            s.painter.films.entry(n).or_default().frame = Some(frame)
        });
        redraw_film(hwnd, n);
    }

    /// A large picture has come, or is not needed for now.
    pub fn picture(&self, n: u64, p: Option<Arc<Picture>>) {
        let hwnd = self.hwnd;
        let new = p.is_some();
        with(hwnd, |s| s.painter.set_picture(n, p));
        if new {
            redraw(
                hwnd,
                |d| matches!(&d.shape, Shape::Image(p, ..) if p.id == n),
            );
        }
    }

    /// The buttons below a video or sound.
    pub fn bar(&self, n: u64, bar: Option<Bar>) {
        let hwnd = self.hwnd;
        with(hwnd, |s| s.painter.films.entry(n).or_default().bar = bar);
        redraw_film(hwnd, n);
    }

    pub fn has_scene(&self) -> bool {
        with(self.hwnd, |s| s.scene.is_some()).unwrap_or(false)
    }

    /// Let the user pick from a list. Not right now: the menu waits for the
    /// user, and the caller has borrowed `App`.
    pub fn choose(&self, list: Choice) {
        with(self.hwnd, |s| s.choice = s.shown.then_some(list));
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CHOOSE, WPARAM(0), LPARAM(0));
        }
    }

    pub fn set_scene(&self, scene: Arc<Scene>, done: bool) {
        let hwnd = self.hwnd;
        with(hwnd, |s| {
            s.set_scene(scene, hwnd);
            if done {
                s.want = Want::Nothing;
            }
        });
        self.refresh();
    }

    /// Show a page of our own, such as an error.
    pub fn show_own(&self, html: String, url: &str) {
        let hwnd = self.hwnd;
        with(hwnd, |s| {
            s.remote = None;
            s.typing = false;
            s.want = Want::To(0.0);
            let scene = page::render(&html, url, s.view(hwnd));
            s.own = Some((html, url.to_string()));
            s.set_scene(Arc::new(scene), hwnd);
        });
        self.refresh();
    }

    fn refresh(&self) {
        update_bar(self.hwnd);
    }

    /// Scroll to `#name` in the page that is shown.
    pub fn jump(&self, name: &str) {
        let (hwnd, name) = (self.hwnd, unescape(name));
        with(hwnd, |s| {
            let Some(scene) = &s.scene else { return };
            let top = name.is_empty() || name == "top";
            if let Some(y) = scene.anchors.get(&name).copied().or(top.then_some(0.0)) {
                s.y = y;
                s.clamp(hwnd);
            }
        });
        self.refresh();
    }

    pub fn set_zoom(&self, zoom: f64) {
        if with(self.hwnd, |s| std::mem::replace(&mut s.zoom, zoom) != zoom) == Some(true) {
            changed(self.hwnd);
        }
    }

    pub fn set_dark(&self, dark: bool) {
        with(self.hwnd, |s| s.dark = dark);
        changed(self.hwnd);
    }

    /// Show in `place`, below the browser's own UI, or hide.
    pub fn place(&self, place: Option<RECT>) {
        with(self.hwnd, |s| {
            if std::mem::replace(&mut s.shown, place.is_some()) != place.is_some() {
                if let Some(r) = &s.remote {
                    r.send(Msg::Seen(place.is_some()));
                }
            }
        });
        unsafe {
            match place {
                Some(r) => {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_BOTTOM),
                        r.left,
                        r.top,
                        (r.right - r.left).max(0),
                        (r.bottom - r.top).max(0),
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                None => {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
    }

    pub fn focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    pub fn has_focus(&self) -> bool {
        unsafe { GetFocus() == self.hwnd }
    }

    /// Number of matches, and which one (from 0) is the current one.
    pub fn find(&self, text: &str, back: Option<bool>) -> (i32, i32) {
        let hwnd = self.hwnd;
        let out = with(hwnd, |s| {
            let same = s.needle == text && back.is_some();
            if !same {
                s.needle = text.to_string();
                s.hits = s.scene.as_ref().map(|p| p.find(text)).unwrap_or_default();
                // Start with what is on the screen.
                s.hit = s.hits.iter().position(|h| h.y >= s.y).unwrap_or(0);
            }
            let n = s.hits.len();
            if n == 0 {
                return (0, 0);
            }
            match back.filter(|_| same) {
                Some(true) => s.hit = (s.hit + n - 1) % n,
                Some(false) => s.hit = (s.hit + 1) % n,
                None => {}
            }
            let (h, v) = (s.hits[s.hit], s.view(hwnd));
            if h.y < s.y || h.y + h.h > s.y + v.height {
                s.y = h.y - v.height / 3.0;
            }
            s.want = Want::Nothing;
            s.clamp(hwnd);
            (n as i32, s.hit as i32)
        });
        self.refresh();
        out.unwrap_or((0, 0))
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Size, zoom or theme may have changed: lay the page out again.
fn changed(hwnd: HWND) {
    with(hwnd, |s| {
        // Behind an open menu it has no size, but soon the old one again.
        if window::client_size(hwnd).1 <= 0 {
            return;
        }
        let v = s.view(hwnd);
        if s.sent.replace(v) == Some(v) {
            return;
        }
        if let Some((html, url)) = &s.own {
            let scene = page::render(html, url, v);
            s.set_scene(Arc::new(scene), hwnd);
        } else if let Some(r) = &s.remote {
            r.send(Msg::View(v));
        }
    });
    with(hwnd, |s| s.clamp(hwnd));
    update_bar(hwnd);
}

fn update_bar(hwnd: HWND) {
    let Some((h, page, y)) = with(hwnd, |s| {
        let v = s.view(hwnd);
        if s.told != (s.x, s.y) && s.scene.is_some() {
            s.told = (s.x, s.y);
            if let Some(r) = &s.remote {
                r.send(Msg::Scroll(s.x, s.y));
            }
        }
        (s.scene.as_ref().map_or(0.0, |s| s.height), v.height, s.y)
    }) else {
        return;
    };
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
        nMin: 0,
        nMax: (h.ceil() as i32 - 1).max(0),
        nPage: page.max(1.0) as u32,
        nPos: y.round() as i32,
        nTrackPos: 0,
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &info, true);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn scroll(hwnd: HWND, to: impl FnOnce(&State, page::View) -> (f32, f32)) {
    with(hwnd, |s| {
        (s.x, s.y) = to(s, s.view(hwnd));
        // The user decides from here on.
        s.want = Want::Nothing;
        s.clamp(hwnd);
    });
    update_bar(hwnd);
}

fn redraw_film(hwnd: HWND, n: u64) {
    redraw(hwnd, |d| matches!(d.shape, Shape::Film(f, _) if f == n));
}

/// Draw only the places of these things again.
fn redraw(hwnd: HWND, is: impl Fn(&Draw) -> bool) {
    let places = with(hwnd, |s| {
        let Some(scene) = &s.scene else {
            return Vec::new();
        };
        let k = s.scale(hwnd);
        let films = scene.draws.iter().filter(|d| is(d));
        films
            .map(|d| {
                let (x, y) = if d.fixed { (0.0, 0.0) } else { (s.x, s.y) };
                RECT {
                    left: ((d.at.x - x) * k).floor() as i32 - 1,
                    top: ((d.at.y - y) * k).floor() as i32 - 1,
                    right: ((d.at.x + d.at.w - x) * k).ceil() as i32 + 1,
                    bottom: ((d.at.y + d.at.h - y) * k).ceil() as i32 + 1,
                }
            })
            .collect()
    });
    for r in places.unwrap_or_default() {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&r), false);
        }
    }
}

fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    let (w, h) = window::client_size(hwnd);
    if w > 0 && h > 0 {
        with(hwnd, |s| {
            let scale = s.scale(hwnd);
            let (w, h) = (w as usize, h as usize);
            // What is there is still right, except for the part to paint.
            let r = ps.rcPaint;
            let mut part = [r.left, r.top, r.right, r.bottom];
            if s.drawn != (w, h) {
                s.drawn = (w, h);
                part = [0, 0, w as i32, h as i32];
            }
            let part = [
                part[0].clamp(0, w as i32),
                part[1].clamp(0, h as i32),
                part[2].clamp(0, w as i32),
                part[3].clamp(0, h as i32),
            ];
            s.pixels.resize(w * h, 0);
            let State {
                painter,
                pixels,
                scene,
                ..
            } = s;
            match scene {
                Some(scene) => {
                    let mut t = Target { pixels, w, h };
                    // Whole pixels, or letters would change while scrolling.
                    let at = [s.x, s.y].map(|v| (v * scale).round() / scale);
                    let drawn = catch_unwind(AssertUnwindSafe(|| {
                        painter.paint_part(scene, &mut t, (at[0], at[1]), scale, part)
                    }));
                    if drawn.is_err() {
                        painter.restart();
                    }
                }
                None => pixels.fill(if s.dark { 0x20_21_24 } else { 0xff_ff_ff }),
            }
            for (i, r) in s.hits.iter().enumerate() {
                let edge = |v: f32, side: usize| {
                    ((v * scale) as i32).clamp(part[side], part[side + 2]) as usize
                };
                let (x0, x1) = (edge(r.x - s.x, 0), edge(r.x + r.w - s.x, 0));
                let (y0, y1) = (edge(r.y - s.y, 1), edge(r.y + r.h - s.y, 1));
                // Like a marker pen: dark letters stay dark.
                let pen: [u32; 3] = if i == s.hit {
                    [255, 150, 50]
                } else {
                    [255, 224, 102]
                };
                for y in y0..y1 {
                    for p in &mut s.pixels[y * w + x0..y * w + x1] {
                        let c = [*p >> 16 & 255, *p >> 8 & 255, *p & 255];
                        let c = std::array::from_fn::<u32, 3, _>(|i| c[i] * pen[i] / 255);
                        *p = c[0] << 16 | c[1] << 8 | c[2];
                    }
                }
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: `pixels` holds exactly the `w * h` values that `info` tells of.
            unsafe {
                SetDIBitsToDevice(
                    dc,
                    0,
                    0,
                    w as u32,
                    h as u32,
                    0,
                    0,
                    0,
                    h as u32,
                    s.pixels.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                );
            }
            // Videos whose frame is on the screen now may send the next one.
            if let (Some(scene), Some(r)) = (&s.scene, &s.remote) {
                for d in &scene.draws {
                    let Shape::Film(n, _) = d.shape else { continue };
                    let top = (d.at.y - if d.fixed { 0.0 } else { s.y }) * scale;
                    let on = top < part[3] as f32 && top + d.at.h * scale > part[1] as f32;
                    if on && s.painter.films.get(&n).is_some_and(|f| f.frame.is_some()) {
                        r.send(Msg::Shown(n));
                    }
                }
            }
        });
    }
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

/// The menu for the right mouse button.
fn menu(hwnd: HWND, lp: LPARAM) {
    let Some((tab, link)) = with(hwnd, |s| (s.tab, s.link_at(hwnd, lp))) else {
        return;
    };
    let (x, y) = point(lp);
    let mut at = POINT { x, y };
    let picked = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str| {
            let _ = AppendMenuW(m, MF_STRING, id, &HSTRING::from(text));
        };
        if link.is_some() {
            add(1, "Open link in new tab");
            add(2, "Copy link address");
        } else {
            add(3, "Back");
            add(4, "Reload");
            add(5, "Open this page with Chromium");
        }
        let _ = ClientToScreen(hwnd, &mut at);
        let picked = TrackPopupMenu(
            m,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(m);
        picked.0
    };
    let act = match (picked, link) {
        (1, Some(l)) => Act::OpenBehind(l),
        (2, Some(l)) => {
            crate::passwords::copy(hwnd, &l);
            return;
        }
        (3, _) => Act::Back,
        (4, _) => Act::Reload,
        (5, _) => Act::Switch,
        _ => return,
    };
    app::with_app(move |a| a.on_rust_act(tab, act));
}

/// Names of the keys that are not letters, as scripts know them.
fn key_name(vk: u32) -> Option<&'static str> {
    Some(match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0d => "Enter",
        0x1b => "Escape",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "ArrowLeft",
        0x26 => "ArrowUp",
        0x27 => "ArrowRight",
        0x28 => "ArrowDown",
        0x2e => "Delete",
        _ => return None,
    })
}

fn key(hwnd: HWND, vk: u32) -> bool {
    let down = |k: i32| unsafe { GetKeyState(k) < 0 };
    let typing = with(hwnd, |s| s.typing).unwrap_or(false);
    if down(0x11) && !down(0x12) && typing {
        match vk {
            0x56 => {
                if let Some(t) = crate::passwords::paste(hwnd) {
                    tell(hwnd, Msg::Text(t));
                }
                return true;
            }
            0x41 => return tell(hwnd, Msg::Key(true, "a".into(), 1)),
            _ => {}
        }
    }
    if down(0x11) || down(0x12) {
        return false;
    }
    if let Some(n) = key_name(vk) {
        let sent = tell(hwnd, Msg::Key(true, n.into(), held()));
        if sent && (typing || matches!(vk, 0x08 | 0x09 | 0x0d | 0x1b | 0x2e)) {
            return true;
        }
    }
    if typing {
        // Arrives as a letter, see `WM_CHAR`.
        return false;
    }
    scroll(hwnd, |s, v| {
        let page = (v.height - LINE).max(LINE);
        match vk {
            0x25 => (s.x - LINE, s.y),
            0x26 => (s.x, s.y - LINE),
            0x27 => (s.x + LINE, s.y),
            0x28 => (s.x, s.y + LINE),
            0x21 => (s.x, s.y - page),
            0x22 => (s.x, s.y + page),
            0x20 if down(0x10) => (s.x, s.y - page),
            0x20 => (s.x, s.y + page),
            0x24 => (s.x, 0.0),
            0x23 => (s.x, f32::MAX),
            _ => (s.x, s.y),
        }
    });
    matches!(vk, 0x20..=0x28)
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let zero = LRESULT(0);
    match msg {
        WM_PAINT => {
            paint(hwnd);
            zero
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            changed(hwnd);
            zero
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let keys = wp.0 as u32 & 0xffff;
            let by = f32::from((wp.0 >> 16) as u16 as i16) / 120.0;
            let sideways = msg == WM_MOUSEHWHEEL;
            if keys & 8 != 0 && !sideways {
                app::with_app(move |a| a.zoom_by(if by > 0.0 { 0.1 } else { -0.1 }));
            } else {
                scroll(hwnd, |s, _| match (sideways, keys & 4 != 0) {
                    (true, _) => (s.x + by * 100.0, s.y),
                    (_, true) => (s.x - by * 100.0, s.y),
                    _ => (s.x, s.y - by * 100.0),
                });
            }
            zero
        }
        WM_VSCROLL => {
            let track = || {
                let mut i = SCROLLINFO {
                    cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                let _ = GetScrollInfo(hwnd, SB_VERT, &mut i);
                i.nTrackPos as f32
            };
            let what = SCROLLBAR_COMMAND(wp.0 as i32 & 0xffff);
            let to = (what == SB_THUMBTRACK || what == SB_THUMBPOSITION).then(track);
            scroll(hwnd, |s, v| {
                let y = match what {
                    SB_LINEUP => s.y - LINE,
                    SB_LINEDOWN => s.y + LINE,
                    SB_PAGEUP => s.y - v.height + LINE,
                    SB_PAGEDOWN => s.y + v.height - LINE,
                    SB_TOP => 0.0,
                    SB_BOTTOM => f32::MAX,
                    _ => to.unwrap_or(s.y),
                };
                (s.x, y)
            });
            zero
        }
        WM_SETCURSOR if lp.0 as u32 & 0xffff == HTCLIENT => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(hwnd, &mut p);
            let at = LPARAM(((p.y as u16 as isize) << 16) | p.x as u16 as isize);
            let link = with(hwnd, |s| s.link_at(hwnd, at)).flatten().is_some();
            let shape = if link { IDC_HAND } else { IDC_ARROW };
            SetCursor(LoadCursorW(None, shape).ok());
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let now = Instant::now();
            let due = with(hwnd, |s| {
                let due = now.duration_since(s.moved) > Duration::from_millis(40);
                if due {
                    s.moved = now;
                }
                due
            });
            if due == Some(true) {
                mouse(hwnd, "move", lp, 0);
            }
            zero
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            if msg == WM_LBUTTONDOWN && wp.0 & 8 == 0 && mouse(hwnd, "down", lp, 0) {
                return zero;
            }
            with(hwnd, |s| s.pressed = s.link_at(hwnd, lp));
            zero
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            if msg == WM_LBUTTONUP && wp.0 & 8 == 0 && mouse(hwnd, "up", lp, 0) {
                return zero;
            }
            let hit = with(hwnd, |s| {
                let was = s.pressed.take()?;
                (s.link_at(hwnd, lp)? == was).then_some((s.tab, was))
            });
            if let Some((tab, link)) = hit.flatten() {
                // With Ctrl or the middle button in a tab behind this one.
                let behind = msg == WM_MBUTTONUP || wp.0 & 8 != 0;
                let act = if behind {
                    Act::OpenBehind(link)
                } else {
                    Act::Open(link)
                };
                app::with_app(move |a| a.on_rust_act(tab, act));
            }
            zero
        }
        WM_RBUTTONUP => {
            let _ = SetFocus(Some(hwnd));
            menu(hwnd, lp);
            zero
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            // May close this very window.
            if app::shortcut(vk) || key(hwnd, vk) {
                return zero;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_KEYUP => {
            if let Some(n) = key_name(wp.0 as u32) {
                tell(hwnd, Msg::Key(false, n.into(), held()));
            }
            zero
        }
        WM_CHOOSE => {
            choose(hwnd);
            zero
        }
        WM_CHAR => {
            letter(hwnd, wp.0 as u16);
            zero
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// A letter that was typed. Rare ones come in two halves.
fn letter(hwnd: HWND, unit: u16) {
    thread_local! {
        static HALF: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
    }
    let units = match unit {
        0xd800..=0xdbff => return HALF.set(unit),
        0xdc00..=0xdfff => vec![HALF.take(), unit],
        // Enter and the like were sent as keys.
        0..=31 | 127 => return,
        _ => vec![unit],
    };
    if let Ok(c) = String::from_utf16(&units) {
        // What AltGr adds is part of the letter.
        tell(hwnd, Msg::Key(true, c.clone(), held() & 2));
        tell(hwnd, Msg::Key(false, c, held() & 2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_addresses() {
        assert_eq!(unescape("a%20b%zz%"), "a b%zz%");
        assert_eq!(unescape("%E2%82%AC\u{e9}"), "\u{20ac}\u{e9}");
    }
}
