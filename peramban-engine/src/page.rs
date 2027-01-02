//! Loads a page, runs its scripts, reacts to the user and keeps it laid out.

use crate::css::{self, Media, Selector, Sheet};
use crate::dom::{Dom, Id, Kind};
use crate::font::TextFont;
use crate::jar::{Cookies, How};
use crate::js::{Arg, Ret, Runtime};
use crate::layout::{self, Picture, Pictures};
use crate::net::{Ask, Client, Reply, Want};
use crate::paint::Bar;
use crate::scene::{self, Draw, Rect, Scene, Shape};
use crate::style::{self, Paint, Styles};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use url::Url;

mod api;
mod film;
mod near;

pub struct Options {
    /// A SOCKS5 proxy for every connection.
    pub proxy: Option<SocketAddr>,
    pub agent: String,
    /// Whether the page `.1` may not load the address `.0`.
    pub block: Blocker,
    pub cookies: Arc<dyn Cookies>,
    /// Large pictures are only unpacked near the screen, and arrive by
    /// [`Event::Picture`].
    pub lazy: bool,
}

/// For tests: never hand a page over to the other engine.
pub fn try_all() -> bool {
    std::env::var_os("PERAMBAN_RUST_ALL").is_some()
}

pub type Blocker = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;
pub type Tell = dyn Fn(Event) + Send + Sync;

/// The window, in CSS pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    pub width: f32,
    pub height: f32,
    pub dark: bool,
}

/// What to open. Only a form that changes something has a `method`.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Start {
    pub url: String,
    pub method: String,
    pub kind: String,
    pub body: Vec<u8>,
    /// The page that leads here.
    pub referrer: String,
}

pub enum Event {
    /// The page has another address than asked for.
    Address(String),
    /// Something to show. `true` when everything has loaded.
    Scene(Arc<Scene>, bool),
    /// Not a page: a download, for example.
    Other(String),
    Failed(String, String),
    /// The page wants to go somewhere, perhaps in a new tab.
    Go(Start, bool),
    Scroll(f32, f32),
    /// A list to choose from, at a place in the window.
    Choose(usize, f32, f32, Vec<String>, usize),
    /// Keys belong to a text field now, or no longer.
    Typing(bool),
    History(i32),
    Copy(String),
    /// Something that only the other engine can show.
    Better,
    /// What the video of this element shows now. Answered by [`Msg::Shown`].
    Frame(u64, Arc<Picture>),
    /// What a picture looks like, or that it is not needed for now.
    Picture(u64, Option<Arc<Picture>>),
    /// The buttons below a video, if they are to be seen.
    Bar(u64, Option<Bar>),
    /// Whether the page can be heard.
    Sound(bool),
}

/// What the page hears from outside.
pub enum Msg {
    View(View),
    Scroll(f32, f32),
    /// `down`, `up` or `move`, place in the window, button, and keys held: 1
    /// for Ctrl, 2 for Shift, 4 for Alt.
    Mouse(&'static str, f32, f32, u8, u8),
    Key(bool, String, u8),
    Text(String),
    Chosen(usize, usize),
    /// Whether the user can see the page.
    Seen(bool),
    /// The last frame of this video is on the screen.
    Shown(u64),
    /// Run a script, to look into a page while testing.
    #[doc(hidden)]
    Eval(String),
    #[doc(hidden)]
    Done(Box<Done>),
}

const PAGE_LIMIT: usize = 24 << 20;
const SHEET_LIMIT: usize = 6 << 20;
const SCRIPT_LIMIT: usize = 24 << 20;
const DATA_LIMIT: usize = 48 << 20;
const IMAGE_LIMIT: usize = 24 << 20;
/// For all decoded images of a page together.
const PIXEL_LIMIT: usize = 384 << 20;
const MAX_SHEETS: usize = 120;
const MAX_IMAGES: usize = 800;
const WORKERS: usize = 10;

struct Loaded {
    url: Url,
    base: Url,
    dom: Dom,
}

type Failure = (String, String);

fn load(
    client: &Client,
    from: &Start,
    cancel: &AtomicBool,
    tell: &Tell,
) -> Result<Option<Loaded>, Failure> {
    let url = &from.url;
    let mut at =
        Url::parse(url).map_err(|_| (url.into(), "This address makes no sense.".to_string()))?;
    let mut first = true;
    for _ in 0..6 {
        let showable = |r: &Reply| {
            let attached = r
                .header("content-disposition")
                .is_some_and(|d| d.to_ascii_lowercase().starts_with("attachment"));
            let m = r.mime();
            !attached
                && (m.is_empty()
                    || m.starts_with("text/")
                    || m.contains("html")
                    || m.contains("json")
                    || m.ends_with("xml")
                    || is_image(&m))
        };
        let want = Want {
            accept: "text/html,application/xhtml+xml,*/*;q=0.8",
            limit: PAGE_LIMIT,
            secure: false,
            go_on: &showable,
        };
        let post = !from.method.is_empty() && first;
        let ask = Ask {
            method: if post {
                from.method.clone()
            } else {
                String::new()
            },
            headers: (post && !from.kind.is_empty())
                .then(|| ("Content-Type".to_string(), from.kind.clone()))
                .into_iter()
                .collect(),
            body: if post { from.body.clone() } else { Vec::new() },
            site: Url::parse(&from.referrer).ok(),
            how: Some(How::Page(post)),
            ..Ask::default()
        };
        first = false;
        let r = client
            .ask(&at, &want, &ask, cancel)
            .map_err(|e| (at.to_string(), e))?;
        if r.url != at {
            at = r.url.clone();
            tell(Event::Address(at.to_string()));
        }
        if !showable(&r) {
            tell(Event::Other(at.to_string()));
            return Ok(None);
        }
        let mime = r.mime();
        let name = at
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .unwrap_or(at.as_str())
            .to_string();
        let html = if is_image(&mime) {
            format!(
                "<title>{}</title><body style='margin:0;background:#0e0e0e;text-align:center'><img src=\"{}\" style='max-width:100%'>",
                escape(&name),
                escape(at.as_str())
            )
        } else {
            let text = decode(&r);
            let html = mime.contains("html")
                || mime.is_empty() && text.trim_start().starts_with('<')
                || mime.ends_with("xml") && text.contains("<html");
            if html {
                text
            } else {
                format!(
                    "<title>{}</title><pre style='white-space:pre-wrap;overflow-wrap:anywhere'>\n{}</pre>",
                    escape(&name),
                    escape(&text)
                )
            }
        };
        let dom = crate::html::parse(&html);
        let base = dom
            .find("base")
            .and_then(|b| dom.attr(b, "href"))
            .and_then(|h| at.join(h).ok())
            .filter(|b| matches!(b.scheme(), "http" | "https"))
            .unwrap_or_else(|| at.clone());
        if let Some(next) = refresh(&dom, &base).filter(|n| *n != at) {
            at = next;
            tell(Event::Address(at.to_string()));
            continue;
        }
        return Ok(Some(Loaded { url: at, base, dom }));
    }
    Err((
        at.to_string(),
        "The site keeps sending the browser to another address.".into(),
    ))
}

fn is_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/svg+xml"
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// `<meta http-equiv=refresh>`, when it is quick.
fn refresh(dom: &Dom, base: &Url) -> Option<Url> {
    let m = (0..dom.nodes.len()).find(|n| {
        dom.tag(*n) == "meta"
            && dom
                .attr(*n, "http-equiv")
                .is_some_and(|h| h.eq_ignore_ascii_case("refresh"))
    })?;
    let c = dom.attr(m, "content")?;
    let (secs, rest) = c.split_once([';', ','])?;
    if secs.trim().parse::<f32>().ok()? > 3.0 {
        return None;
    }
    let at = rest.to_ascii_lowercase().find("url")?;
    let to = rest.get(at + 3..)?.trim_start().strip_prefix('=')?.trim();
    base.join(to.trim_matches(['"', '\''])).ok()
}

/// Text in the encoding that the server, the file or the page says it has.
fn decode(r: &Reply) -> String {
    let from = |label: &str| encoding_rs::Encoding::for_label(label.as_bytes());
    let header = r.header("content-type").and_then(|t| {
        let t = t.to_ascii_lowercase();
        let at = t.find("charset=")?;
        let v = t[at + 8..].split(';').next()?;
        from(v.trim().trim_matches(['"', '\'']))
    });
    let meta = || {
        let head = String::from_utf8_lossy(&r.body[..r.body.len().min(2048)]).to_ascii_lowercase();
        let at = head.find("charset")?;
        let v = head[at + 7..].trim_start().strip_prefix('=')?;
        let v = v.trim_start().trim_start_matches(['"', '\'']);
        from(v.split(['"', '\'', ' ', '>', '/', ';']).next()?)
    };
    let enc = header.or_else(meta).unwrap_or_else(|| {
        if std::str::from_utf8(&r.body).is_ok() {
            encoding_rs::UTF_8
        } else {
            encoding_rs::WINDOWS_1252
        }
    });
    enc.decode(&r.body).0.into_owned()
}

/// Make every `url(...)` in a style sheet a full address.
fn full_urls(css_text: &str, base: &Url) -> String {
    let mut out = String::with_capacity(css_text.len());
    let mut rest = css_text;
    while let Some(at) = rest.find("url(") {
        let inner = &rest[at + 4..];
        let quote = inner
            .trim_start()
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''));
        let end = match quote {
            Some(q) => {
                let from = inner.find(q).unwrap_or(0) + 1;
                inner[from..]
                    .find(q)
                    .and_then(|e| inner[from + e..].find(')').map(|c| from + e + c))
            }
            None => inner.find(')'),
        };
        let Some(end) = end else { break };
        out.push_str(&rest[..at]);
        let addr = css::unquote(&inner[..end]);
        let full = if addr.starts_with("data:") || addr.starts_with('#') {
            addr
        } else {
            base.join(&addr).map(String::from).unwrap_or(addr)
        };
        out.push_str(&format!("url(\"{}\")", full.replace('"', "%22")));
        rest = &inner[end + 1..];
    }
    out + rest
}

// ------------------------------------------------------------------- loading

enum Job {
    Sheet(String),
    /// A `<style>` that imports others: its key and text.
    Imports(String, String),
    Picture(String),
    /// For a script or a request of a script, by number.
    Data(u64, Box<Ask>, String, bool),
}

/// The result of a job.
pub enum Done {
    Sheet(String, Option<String>),
    Picture(String, Option<Arc<Picture>>),
    Data(u64, Option<Reply>),
    Film(Id, u64, film::Heard),
    Unpacked(u64, (u32, u32), Arc<Picture>),
}

struct Work {
    client: Client,
    o: Arc<Options>,
    page: Mutex<Url>,
    cancel: Arc<AtomicBool>,
    jobs: Mutex<VecDeque<Job>>,
    wake: Condvar,
    quit: AtomicBool,
    pixels: AtomicUsize,
    packed: Mutex<near::Packed>,
    sheets: AtomicUsize,
}

impl Work {
    fn add(&self, job: Job) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        // Pictures wait for everything that changes the page.
        if matches!(job, Job::Picture(_)) {
            jobs.push_back(job);
        } else {
            let at = jobs
                .iter()
                .position(|j| matches!(j, Job::Picture(_)))
                .unwrap_or(jobs.len());
            jobs.insert(at, job);
        }
        self.wake.notify_one();
    }

    fn run(&self, tx: &Sender<Msg>) {
        loop {
            let job = {
                let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if self.quit.load(Ordering::Relaxed) {
                        return;
                    }
                    match jobs.pop_front() {
                        Some(j) => break j,
                        None => jobs = self.wake.wait(jobs).unwrap_or_else(|e| e.into_inner()),
                    }
                }
            };
            let page = self.page.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let done = match job {
                Job::Sheet(u) => {
                    let text = Url::parse(&u)
                        .ok()
                        .and_then(|at| fetch_sheet(self, &at, &page, 0));
                    Done::Sheet(u, text)
                }
                Job::Imports(key, text) => {
                    Done::Sheet(key, Some(with_imports(self, text, &page, 0)))
                }
                Job::Picture(u) => {
                    // A broken image must not take the page with it.
                    let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.picture(&u, &page)
                    }));
                    Done::Picture(u, p.ok().flatten().map(Arc::new))
                }
                Job::Data(id, ask, url, secure) => {
                    Done::Data(id, self.data(&ask, &url, &page, secure).ok())
                }
            };
            if tx.send(Msg::Done(Box::new(done))).is_err() {
                return;
            }
        }
    }

    fn data(&self, ask: &Ask, url: &str, page: &Url, script: bool) -> Result<Reply, String> {
        let at = Url::parse(url).map_err(|e| e.to_string())?;
        if (self.o.block)(url, page.as_str()) {
            return Err("blocked".into());
        }
        let want = Want {
            accept: "*/*",
            limit: if script { SCRIPT_LIMIT } else { DATA_LIMIT },
            secure: page.scheme() == "https",
            go_on: &|_| true,
        };
        let r = self.client.ask(&at, &want, ask, &self.cancel);
        if std::env::var_os("PERAMBAN_LOG").is_some() {
            let got = r.as_ref().map(|r| (r.status, r.body.len()));
            eprintln!("asked {} {url} {got:?}", ask.method);
            if let Some(r) = r.as_ref().ok().filter(|r| r.status >= 400) {
                let text = |b: &[u8]| String::from_utf8_lossy(&b[..b.len().min(700)]).into_owned();
                eprintln!(
                    "  sent {:?} {} bytes {:?}\n  got {:?} {}",
                    ask.headers,
                    ask.body.len(),
                    text(&ask.body),
                    r.headers,
                    text(&r.body)
                );
            }
        }
        r
    }

    fn part(&self, page: &Url) -> Ask {
        Ask {
            site: Some(page.clone()),
            how: Some(How::Part),
            ..Ask::default()
        }
    }

    fn picture(&self, u: &str, page: &Url) -> Option<Picture> {
        if self.pixels.load(Ordering::Relaxed) > PIXEL_LIMIT {
            return None;
        }
        let bytes = if let Some(d) = u.strip_prefix("data:") {
            let (head, data) = d.split_once(',')?;
            if head.ends_with("base64") {
                base64(data)?
            } else {
                percent(data)
            }
        } else {
            let url = Url::parse(u).ok()?;
            if (self.o.block)(u, page.as_str()) {
                return None;
            }
            let want = Want {
                accept: "image/png,image/jpeg,image/webp,image/gif,image/svg+xml,*/*;q=0.5",
                limit: IMAGE_LIMIT,
                secure: page.scheme() == "https",
                go_on: &|r| r.status < 400 && !r.mime().starts_with("text/html"),
            };
            self.client
                .ask(&url, &want, &self.part(page), &self.cancel)
                .ok()
                .filter(|r| r.status < 400)?
                .body
        };
        let size = bytes.len();
        if !self.o.lazy {
            return self.whole(&bytes);
        }
        match near::pack(bytes, &self.packed) {
            Ok(p) => {
                self.pixels.fetch_add(size, Ordering::Relaxed);
                Some(p)
            }
            Err(bytes) => self.whole(&bytes),
        }
    }

    fn whole(&self, bytes: &[u8]) -> Option<Picture> {
        let p = picture(bytes)?;
        self.pixels.fetch_add(p.pixels.len(), Ordering::Relaxed);
        Some(p)
    }
}

fn fetch_sheet(w: &Work, u: &Url, page: &Url, depth: usize) -> Option<String> {
    if w.sheets.fetch_add(1, Ordering::Relaxed) > MAX_SHEETS
        || (w.o.block)(u.as_str(), page.as_str())
    {
        return None;
    }
    let want = Want {
        accept: "text/css,*/*;q=0.1",
        limit: SHEET_LIMIT,
        secure: page.scheme() == "https",
        go_on: &|r| r.status < 400 && matches!(&*r.mime(), "text/css" | ""),
    };
    let r = w.client.ask(u, &want, &w.part(page), &w.cancel).ok()?;
    if r.status >= 400 || !matches!(&*r.mime(), "text/css" | "") {
        return None;
    }
    let text = full_urls(&decode(&r), &r.url);
    Some(with_imports(w, text, page, depth))
}

/// Put imported style sheets in front of the one that asks for them.
fn with_imports(w: &Work, text: String, page: &Url, depth: usize) -> String {
    if depth >= 3 || !text.contains("@import") {
        return text;
    }
    let media = Media {
        width: 1280.0,
        height: 800.0,
        dark: false,
    };
    let mut out = String::new();
    for i in css::parse(&text, &media).imports.iter().take(20) {
        if let Ok(u) = page.join(i) {
            out += &fetch_sheet(w, &u, page, depth + 1).unwrap_or_default();
            out.push('\n');
        }
    }
    out + &text
}

// --------------------------------------------------------------------- page

/// An `<svg>` and the colours it was drawn with.
type Drawing = (Id, style::Color, Option<style::Color>);

/// The page as it was last laid out.
struct Laid {
    version: u64,
    view: View,
    scene: Arc<Scene>,
    styles: Styles,
    at: Instant,
    cost: Duration,
}

struct Core {
    url: Url,
    /// What relative addresses start from.
    base: Url,
    referrer: String,
    agent: String,
    dom: Dom,
    /// Text of style sheets by address; `None` while loading.
    sheets: HashMap<String, Option<String>>,
    /// Rules that scripts added, by element.
    extra: HashMap<Id, String>,
    parsed: HashMap<(usize, u64), (Media, Rc<Sheet>)>,
    pictures: Pictures,
    /// Asked for, or not to be had.
    tried: HashSet<String>,
    failed: HashSet<String>,
    drawn: HashMap<Drawing, Option<Arc<Picture>>>,
    view: View,
    scroll: (f32, f32),
    laid: Option<Laid>,
    /// The text field that is typed in, and where.
    caret: Option<(Id, usize)>,
    selectors: HashMap<String, Option<Rc<Vec<Selector>>>>,
    /// When the user last did something.
    touched: Option<Instant>,
    dropped: HashSet<u64>,
    films: film::Films,
    near: near::Near,
    unpack: Sender<(u64, (u32, u32))>,
    start: Instant,
    work: Arc<Work>,
    tell: Arc<Tell>,
    log: bool,
}

struct Shared(RefCell<Core>);

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

impl Core {
    fn media(&self) -> Media {
        Media {
            width: self.view.width,
            height: self.view.height,
            dark: self.view.dark,
        }
    }

    /// The style sheets of the page in order. Starts loading the missing ones.
    fn current_sheets(&mut self) -> Vec<Rc<Sheet>> {
        let media = self.media();
        let mut list: Vec<(String, String)> = Vec::new();
        for n in self.dom.descendants(0) {
            let m = self.dom.attr(n, "media").unwrap_or("").to_string();
            match self.dom.tag(n) {
                "style" => {
                    let mut text = full_urls(&self.dom.text(n), &self.base);
                    if text.contains("@import") {
                        let key = format!("style:{:x}", hash(&text));
                        text = match self.sheets.get(&key) {
                            Some(t) => t.clone().unwrap_or_default(),
                            None => {
                                self.sheets.insert(key.clone(), None);
                                self.work.add(Job::Imports(key, text));
                                String::new()
                            }
                        };
                    }
                    list.push((text, m.clone()));
                }
                "link" => {
                    let rel = self.dom.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                    let rel: Vec<&str> = rel.split_ascii_whitespace().collect();
                    let on = rel.contains(&"stylesheet")
                        && !rel.contains(&"alternate")
                        && self.dom.attr(n, "disabled").is_none();
                    let u = self.dom.attr(n, "href");
                    let u = u.filter(|_| on).and_then(|h| self.base.join(h.trim()).ok());
                    if let Some(u) = u {
                        list.push((self.sheet(u.as_str()).unwrap_or_default(), m.clone()));
                    }
                }
                _ => {}
            }
            if let Some(t) = self.extra.get(&n) {
                list.push((t.clone(), m));
            }
        }
        if let Some(t) = self.extra.get(&0) {
            list.push((t.clone(), String::new()));
        }
        let mut out = Vec::new();
        for (text, m) in list {
            if text.is_empty() || !css::matches_media(&m, &media) {
                continue;
            }
            let key = (text.len(), hash(&text));
            let sheet = match self.parsed.get(&key) {
                Some((m, s)) if *m == media => s.clone(),
                _ => {
                    let s = Rc::new(css::parse(&text, &media));
                    self.parsed.insert(key, (media, s.clone()));
                    s
                }
            };
            out.push(sheet);
        }
        out
    }

    /// The text of a style sheet, if it is here.
    fn sheet(&mut self, url: &str) -> Option<String> {
        match self.sheets.get(url) {
            Some(t) => t.clone(),
            None => {
                self.sheets.insert(url.to_string(), None);
                self.work.add(Job::Sheet(url.to_string()));
                None
            }
        }
    }

    fn is_laid(&self) -> bool {
        self.laid
            .as_ref()
            .is_some_and(|l| l.version == self.dom.version && l.view == self.view)
    }

    /// For scripts that ask where things are: lay out again, but not each time
    /// when that is a lot of work.
    fn fresh(&mut self) {
        let old = |l: &Laid| l.at.elapsed() > l.cost * 4 || l.cost < Duration::from_millis(12);
        if !self.is_laid() && self.laid.as_ref().is_none_or(old) {
            self.lay();
        }
    }

    fn want(&mut self, url: &str) {
        if self.tried.len() < MAX_IMAGES && self.tried.insert(url.to_string()) {
            self.work.add(Job::Picture(url.to_string()));
        }
    }

    /// Style, lay out and list what to draw.
    fn lay(&mut self) {
        let start = Instant::now();
        let version = self.dom.version;
        let (view, media) = (self.view, self.media());
        let sheets = self.current_sheets();
        let sheets: Vec<&Sheet> = sheets.iter().map(|s| &**s).collect();
        let styles = style::compute(&self.dom, &sheets, &media);
        let mut wanted = Vec::new();
        for (n, s) in styles.of.iter().enumerate() {
            let Some(s) = s else { continue };
            if let Some(u) = self
                .source(n)
                .filter(|u| !u.starts_with("svg:") && !u.starts_with("film:"))
            {
                wanted.push(u);
            }
            wanted.extend(s.mask.clone());
            for i in &s.images {
                if let Paint::Url(u) = i {
                    wanted.push(u.clone());
                }
            }
        }
        for u in wanted {
            if !self.pictures.contains_key(&u) {
                self.want(&u);
            }
        }
        // Drawings that are part of the page, in the colour of their text.
        let mut pictures = self.pictures.clone();
        self.film_sizes(&mut pictures);
        for (n, s) in styles.of.iter().enumerate() {
            let Some(s) = s.as_ref().filter(|_| self.dom.tag(n) == "svg") else {
                continue;
            };
            if self.drawn.len() > 2_000 {
                self.drawn.clear();
            }
            let fill = s.fill.map(|f| f.unwrap_or(s.color));
            let dom = &self.dom;
            let p = self
                .drawn
                .entry((n, s.color, fill))
                .or_insert_with(|| crate::svg::element(dom, n, s.color, fill).map(Arc::new));
            if let Some(p) = p {
                pictures.insert(format!("svg:{n}"), p.clone());
            }
        }
        let source = |n: Id| self.source(n);
        let mut scene = match layout::build(&self.dom, &styles, &pictures, &source) {
            Some(tree) => {
                let root = layout::layout(&tree, view.width, view.height);
                let link = |n: Id| self.link(n);
                let size = (view.width, view.height);
                scene::build(&root, &tree, &self.dom, &pictures, &link, size)
            }
            None => Scene {
                width: view.width,
                height: view.height,
                background: [255; 3],
                ..Scene::default()
            },
        };
        scene.url = self.url.to_string();
        let title = self.dom.find("title").map(|t| self.dom.label(t));
        scene.title = title.unwrap_or_default();
        self.draw_caret(&mut scene, &styles);
        self.laid = Some(Laid {
            version,
            view,
            scene: Arc::new(scene),
            styles,
            at: Instant::now(),
            cost: start.elapsed(),
        });
        self.fit_films();
    }

    /// The line that shows where typing goes.
    fn draw_caret(&self, scene: &mut Scene, styles: &Styles) {
        let Some((id, at)) = self.caret else { return };
        let Some((r, fixed)) = scene.places.get(&id).copied() else {
            return;
        };
        let Some(s) = styles.of.get(id).and_then(Option::as_ref) else {
            return;
        };
        let value = self.dom.value(id);
        let font = TextFont::get((s.family, s.bold, s.italic));
        let inner = |d: &&Draw| {
            matches!(d.shape, Shape::Text { .. })
                && d.fixed == fixed
                && r.has(d.at.x + 0.5, d.at.y + d.at.h / 2.0)
        };
        let lines: Vec<&Draw> = scene.draws.iter().filter(inner).collect();
        let area = self.dom.tag(id) == "textarea";
        let left = r.x + s.border_width(3) + s.padding[3].or_zero(r.w);
        let (mut x, mut y, mut h) = (left, r.y + (r.h - s.size * 1.3) / 2.0, s.size * 1.3);
        if let Some(d) = lines.first() {
            (y, h) = (d.at.y, d.at.h);
            x = if value.is_empty() { d.at.x } else { x };
        } else if area {
            y = r.y + 2.0;
        }
        if !value.is_empty() {
            // The place counts UTF-16 units, as scripts do.
            let mut left = at;
            let mut count = 0;
            for c in value.chars() {
                if left < c.len_utf16() {
                    break;
                }
                left -= c.len_utf16();
                count += 1;
            }
            for d in &lines {
                let Shape::Text {
                    text,
                    size,
                    spacing,
                    ..
                } = &d.shape
                else {
                    continue;
                };
                let n = text.chars().count();
                let before: String = text.chars().take(count).collect();
                x = d.at.x + font.width(&before, *size, *spacing);
                (y, h) = (d.at.y, d.at.h);
                if count <= n || !area {
                    break;
                }
                // The space or line break between two lines.
                count -= (n + 1).min(count);
            }
        }
        scene.draws.push(Draw {
            at: Rect {
                x: x.min(r.x + r.w - 2.0),
                y,
                w: 1.0,
                h,
            },
            radius: [0.0; 4],
            clip: Some(r),
            fixed,
            shape: Shape::Fill([s.color[0], s.color[1], s.color[2], 255]),
        });
    }

    /// Only web pages: a site must not lead to files on this computer.
    fn link(&self, n: Id) -> Option<String> {
        let u = self.base.join(self.dom.attr(n, "href")?.trim()).ok()?;
        matches!(u.scheme(), "http" | "https").then(|| u.to_string())
    }

    /// The image an element shows.
    fn source(&self, n: Id) -> Option<String> {
        let attr = |k: &str| self.dom.attr(n, k).filter(|v| !v.trim().is_empty());
        let src = match self.dom.tag(n) {
            "img" => {
                let src = attr("src");
                // Images that a script would load later.
                let lazy = || {
                    attr("data-src")
                        .or(attr("data-original"))
                        .or(attr("data-lazy-src"))
                };
                let first = |s: &str| -> Option<String> {
                    Some(s.split_whitespace().next()?.trim_end_matches(',').into())
                };
                match src {
                    Some(s) if !s.starts_with("data:") => Some(s.to_string()),
                    s => lazy()
                        .map(str::to_string)
                        .or_else(|| attr("srcset").or(attr("data-srcset")).and_then(first))
                        .or(s.map(str::to_string)),
                }
            }
            "svg" => return Some(format!("svg:{n}")),
            "video" if self.is_film(n, attr("poster").is_some()) => {
                return Some(format!("film:{n}"));
            }
            "video" => attr("poster").map(str::to_string),
            "input" if attr("type").is_some_and(|t| t.eq_ignore_ascii_case("image")) => {
                attr("src").map(str::to_string)
            }
            _ => None,
        }?;
        if src.starts_with("data:") {
            return Some(src);
        }
        self.base.join(src.trim()).ok().map(String::from)
    }

    fn clamp(&mut self) {
        let size = self.laid.as_ref();
        let (w, h) = size.map_or((0.0, 0.0), |l| (l.scene.width, l.scene.height));
        self.scroll.0 = self.scroll.0.clamp(0.0, (w - self.view.width).max(0.0));
        self.scroll.1 = self.scroll.1.clamp(0.0, (h - self.view.height).max(0.0));
    }

    fn by_user(&self) -> bool {
        self.touched
            .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
    }
}

struct Script {
    node: Id,
    url: Option<String>,
    /// Runs as soon as it is here.
    free: bool,
    /// The text, once loaded; `Err` if that failed.
    code: Option<Result<(String, String), ()>>,
}

/// The scripts that are part of the page, in the order to run them.
fn scripts(core: &mut Core, next: &mut u64) -> VecDeque<(u64, Script)> {
    let (mut now, mut later) = (VecDeque::new(), VecDeque::new());
    let dom = &core.dom;
    for n in dom.descendants(0) {
        if dom.tag(n) != "script" {
            continue;
        }
        let kind = dom
            .attr(n, "type")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let module = kind == "module";
        let plain = matches!(
            kind.split(';').next().unwrap_or(""),
            "" | "text/javascript"
                | "application/javascript"
                | "text/ecmascript"
                | "application/ecmascript"
                | "application/x-javascript"
                | "text/x-javascript"
        );
        let has = |a: &str| dom.attr(n, a).is_some();
        if !(module || plain && !has("nomodule")) {
            continue;
        }
        let url = match dom.attr(n, "src") {
            Some(s) => match core.base.join(s.trim()) {
                Ok(u) if !s.trim().is_empty() => Some(u.to_string()),
                _ => continue,
            },
            None => None,
        };
        let code = match &url {
            Some(_) => None,
            None => Some(Ok((dom.text(n), core.url.to_string()))),
        };
        let s = Script {
            node: n,
            free: has("async") && url.is_some(),
            code,
            url,
        };
        *next += 1;
        if let Some(u) = &s.url {
            let ask = Ask {
                cors: module,
                ..core.work.part(&core.url)
            };
            core.work
                .add(Job::Data(*next, Box::new(ask), u.clone(), true));
        }
        if module || has("defer") && s.url.is_some() {
            later.push_back((*next, s));
        } else {
            now.push_back((*next, s));
        }
    }
    now.append(&mut later);
    now
}

/// Scripts of the page count from here, requests of scripts from 1.
const OWN: u64 = 1 << 40;

/// Load a page and keep it going until the other end of `rx` is gone or sends
/// nothing more. `tx` is the same channel, for what is loaded meanwhile.
pub fn run(
    from: &Start,
    view: View,
    o: Arc<Options>,
    cancel: Arc<AtomicBool>,
    tx: &Sender<Msg>,
    rx: &Receiver<Msg>,
    tell: Arc<Tell>,
) {
    let client = Client::with_cookies(o.proxy, &o.agent, o.cookies.clone());
    let page = match load(&client, from, &cancel, &*tell) {
        Ok(Some(p)) => p,
        Ok(None) => return,
        Err((at, e)) => return tell(Event::Failed(at, e)),
    };
    let is_video = |n: Id| {
        page.dom.tag(n) == "meta"
            && page.dom.attr(n, "property") == Some("og:type")
            && page
                .dom
                .attr(n, "content")
                .is_some_and(|c| c.starts_with("video"))
    };
    if !try_all() && page.dom.descendants(0).into_iter().any(is_video) {
        return tell(Event::Better);
    }
    let work = Arc::new(Work {
        client,
        o: o.clone(),
        page: Mutex::new(page.url.clone()),
        cancel: cancel.clone(),
        jobs: Mutex::default(),
        wake: Condvar::new(),
        quit: AtomicBool::new(false),
        pixels: AtomicUsize::new(0),
        sheets: AtomicUsize::new(0),
        packed: Mutex::default(),
    });
    for _ in 0..WORKERS {
        let (w, tx) = (work.clone(), tx.clone());
        let _ = std::thread::Builder::new()
            .name("rust-load".into())
            .stack_size(8 << 20)
            .spawn(move || w.run(&tx));
    }
    // Of their own, as the others may all wait for a slow server.
    let (unpack, packed) = std::sync::mpsc::channel();
    let packed = Arc::new(Mutex::new(packed));
    for _ in 0..2 {
        let (w, rx, tx) = (work.clone(), packed.clone(), tx.clone());
        let _ = std::thread::Builder::new()
            .name("rust-unpack".into())
            .stack_size(8 << 20)
            .spawn(move || near::unpack(&w, &rx, &tx));
    }
    let core = Core {
        url: page.url,
        base: page.base,
        referrer: from.referrer.clone(),
        agent: o.agent.clone(),
        dom: page.dom,
        sheets: HashMap::new(),
        extra: HashMap::new(),
        parsed: HashMap::new(),
        pictures: Pictures::default(),
        tried: HashSet::new(),
        failed: HashSet::new(),
        drawn: HashMap::new(),
        view,
        scroll: (0.0, 0.0),
        laid: None,
        caret: None,
        selectors: HashMap::new(),
        touched: None,
        dropped: HashSet::new(),
        films: film::Films::new(tx.clone()),
        near: near::Near::default(),
        unpack,
        start: Instant::now(),
        work: work.clone(),
        tell: tell.clone(),
        log: std::env::var_os("PERAMBAN_LOG").is_some(),
    };
    Live {
        core: Rc::new(Shared(RefCell::new(core))),
        js: None,
        scripts: VecDeque::new(),
        ready: false,
        loaded: false,
        sheets_until: Some(Instant::now() + Duration::from_secs(6)),
        shown: None,
        frame: Instant::now(),
        seen: true,
        tell,
        typing: false,
        scrolled: false,
        next: Some(Duration::ZERO),
        frames: false,
    }
    .run(rx);
    work.quit.store(true, Ordering::Relaxed);
    work.cancel.store(true, Ordering::Relaxed);
    work.wake.notify_all();
}

struct Live {
    core: Rc<Shared>,
    js: Option<Runtime>,
    scripts: VecDeque<(u64, Script)>,
    /// All scripts of the page have run.
    ready: bool,
    loaded: bool,
    /// Wait for style sheets until then.
    sheets_until: Option<Instant>,
    /// What was last shown, and when.
    shown: Option<(u64, View, bool, Instant)>,
    frame: Instant,
    seen: bool,
    tell: Arc<Tell>,
    typing: bool,
    scrolled: bool,
    /// Time until a script wants to go on.
    next: Option<Duration>,
    frames: bool,
}

impl Live {
    fn hook(&mut self, name: &str, args: Vec<Ret>) -> Vec<Arg> {
        // Whatever ran may have set a timer.
        self.next = Some(Duration::ZERO);
        self.js
            .as_mut()
            .map(|j| j.hook(name, args))
            .unwrap_or_default()
    }

    fn cost(&self) -> Duration {
        let c = self.core.0.borrow();
        c.laid.as_ref().map_or(Duration::ZERO, |l| l.cost)
    }

    fn run(mut self, rx: &Receiver<Msg>) {
        self.step(true);
        loop {
            let wait = self.wait();
            let mut urgent = false;
            match rx.recv_timeout(wait) {
                Ok(m) => {
                    urgent |= self.on(m);
                    // Together with whatever else is there.
                    let more: Vec<Msg> = rx.try_iter().take(200).collect();
                    let is_move = |m: &Msg| matches!(m, Msg::Mouse("move", ..));
                    let last = more.iter().rposition(is_move);
                    for (i, m) in more.into_iter().enumerate() {
                        if !is_move(&m) || Some(i) == last {
                            urgent |= self.on(m);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.step(urgent);
        }
    }

    /// How long nothing has to be done unless something arrives.
    fn wait(&self) -> Duration {
        let mut t = Duration::from_secs(3600);
        if let Some(u) = self.sheets_until {
            return t.min(u.saturating_duration_since(Instant::now()));
        }
        if let Some(n) = self.next {
            t = t.min(if self.seen {
                n
            } else {
                n.max(Duration::from_secs(1))
            });
        }
        if self.seen {
            if self.frames {
                t = t.min(self.pause().saturating_sub(self.frame.elapsed()));
            }
            if self.is_old() {
                let at = self.shown.map_or(Duration::MAX, |s| s.3.elapsed());
                t = t.min(self.rest().saturating_sub(at));
            }
        }
        if !self.ready && self.scripts.front().is_some_and(|s| s.1.code.is_some()) {
            t = Duration::ZERO;
        }
        t
    }

    /// Time between two frames, depending on how much work they are.
    fn pause(&self) -> Duration {
        (self.cost() * 3).max(Duration::from_millis(16))
    }

    /// Time between drawing twice. Less often when the user does nothing, or
    /// moving banners would keep the processor busy.
    fn rest(&self) -> Duration {
        if !self.loaded {
            (self.cost() * 4).max(Duration::from_millis(250))
        } else if self.core.0.borrow().by_user() {
            (self.cost() * 2).max(Duration::from_millis(16))
        } else {
            (self.cost() * 10).max(Duration::from_millis(100))
        }
    }

    fn is_old(&self) -> bool {
        let c = self.core.0.borrow();
        self.shown
            .is_none_or(|(v, view, ..)| v != c.dom.version || view != c.view)
    }

    fn step(&mut self, urgent: bool) {
        if let Some(until) = self.sheets_until {
            let mut c = self.core.0.borrow_mut();
            c.current_sheets();
            let waiting = c.sheets.values().any(Option::is_none);
            if waiting && Instant::now() < until {
                return;
            }
            drop(c);
            self.sheets_until = None;
            self.draw();
            self.begin();
        }
        self.run_scripts();
        let frame = self.seen && self.frame.elapsed() >= self.pause();
        if frame {
            self.frame = Instant::now();
            if std::mem::take(&mut self.scrolled) {
                self.hook("scrolled", vec![]);
            }
        }
        let r = self.hook("tick", vec![Ret::Bool(frame)]);
        self.next = r
            .first()
            .map(Arg::num)
            .filter(|n| *n >= 0.0)
            .map(|n| Duration::from_secs_f64((n / 1000.0).min(3600.0)));
        self.frames = r.get(1).is_some_and(Arg::on) || self.scrolled;
        self.finish();
        let typing = self.core.0.borrow().caret.is_some();
        if typing != self.typing {
            self.typing = typing;
            (self.tell)(Event::Typing(typing));
        }
        let rested = self.shown.is_none_or(|s| s.3.elapsed() >= self.rest());
        if self.seen && self.is_old() && (urgent || rested) {
            self.draw();
        }
        self.core.0.borrow_mut().update_near();
        let new = self.core.0.borrow_mut().update_bars();
        for n in new {
            self.hook("media", vec![Ret::Num(n as f64), Ret::Num(0.0)]);
        }
    }

    fn draw(&mut self) {
        let mut c = self.core.0.borrow_mut();
        if !c.is_laid() {
            c.lay();
        }
        c.clamp();
        let Some(l) = &c.laid else { return };
        let (scene, state) = (l.scene.clone(), (l.version, l.view));
        drop(c);
        self.shown = Some((state.0, state.1, self.loaded, Instant::now()));
        (self.tell)(Event::Scene(scene, self.loaded));
    }

    /// The page is there without its scripts; now they start.
    fn begin(&mut self) {
        self.js = Some(Runtime::new(self.core.clone()));
        let mut next = OWN;
        self.scripts = scripts(&mut self.core.0.borrow_mut(), &mut next);
    }

    fn run_scripts(&mut self) {
        let start = Instant::now();
        loop {
            // The first one in line, or any that does not have to wait.
            let at = self
                .scripts
                .iter()
                .position(|(_, s)| s.code.is_some() && s.free);
            let first = self.scripts.iter().position(|(_, s)| !s.free);
            let at = match (first, at) {
                (Some(i), _) if self.scripts[i].1.code.is_some() => i,
                (_, Some(i)) => i,
                _ => break,
            };
            let Some((_, s)) = self.scripts.remove(at) else {
                break;
            };
            let (code, name) = match s.code {
                Some(Ok((code, name))) => (Ret::Str(code), name),
                _ => (Ret::Null, String::new()),
            };
            let t = Instant::now();
            let n = s.node;
            self.hook("pageScript", vec![Ret::Num(n as f64), code, Ret::Str(name)]);
            if self.core.0.borrow().log {
                eprintln!("script {:?} {:?}", s.url.unwrap_or_default(), t.elapsed());
            }
            if start.elapsed() > Duration::from_millis(150) {
                break;
            }
        }
        if !self.ready && self.js.is_some() && self.scripts.iter().all(|(_, s)| s.free) {
            self.ready = true;
            self.hook("ready", vec![]);
        }
    }

    /// Tell the page when everything is there.
    fn finish(&mut self) {
        if self.loaded || !self.ready || !self.scripts.is_empty() {
            return;
        }
        let c = self.core.0.borrow();
        let busy = |u: &String| !c.pictures.contains_key(u) && !c.failed.contains(u);
        if c.tried.iter().any(busy) && !c.work.cancel.load(Ordering::Relaxed) {
            return;
        }
        drop(c);
        self.loaded = true;
        self.hook("loaded", vec![]);
        self.shown = None;
    }

    /// Whether the user waits for the result.
    fn on(&mut self, m: Msg) -> bool {
        let touch = |s: &Self| {
            let mut c = s.core.0.borrow_mut();
            c.touched = Some(Instant::now());
            c.work.cancel.store(false, Ordering::Relaxed);
        };
        match m {
            Msg::View(v) => {
                let old = std::mem::replace(&mut self.core.0.borrow_mut().view, v);
                if old != v {
                    self.hook("resized", vec![]);
                }
                return true;
            }
            Msg::Scroll(x, y) => {
                let mut c = self.core.0.borrow_mut();
                if c.scroll != (x, y) {
                    c.scroll = (x, y);
                    self.scrolled = true;
                    self.frames = true;
                }
            }
            Msg::Mouse(what, x, y, button, mods) => {
                if what != "move" {
                    touch(self);
                }
                let id = {
                    let mut c = self.core.0.borrow_mut();
                    if what != "move" {
                        c.fresh();
                    }
                    let (l, scroll) = (c.laid.as_ref(), c.scroll);
                    l.and_then(|l| l.scene.element_at(x, y, scroll))
                };
                self.core.0.borrow_mut().over_film(id);
                let id = id.map_or(-1.0, |i| i as f64);
                let n = |v: f32| Ret::Num(f64::from(v));
                let args = vec![
                    Ret::Str(what.into()),
                    Ret::Num(id),
                    n(x),
                    n(y),
                    Ret::Num(f64::from(button)),
                    Ret::Num(f64::from(mods)),
                ];
                self.hook("mouse", args);
                return what != "move";
            }
            Msg::Key(down, key, mods) => {
                touch(self);
                let args = vec![Ret::Bool(down), Ret::Str(key), Ret::Num(f64::from(mods))];
                self.hook("key", args);
                return true;
            }
            Msg::Text(t) => {
                touch(self);
                self.hook("typeText", vec![Ret::Str(t)]);
                return true;
            }
            Msg::Chosen(id, i) => {
                touch(self);
                self.hook("chosen", vec![Ret::Num(id as f64), Ret::Num(i as f64)]);
                return true;
            }
            Msg::Seen(on) => {
                self.seen = on;
                self.core.0.borrow().see_films(on);
                self.hook("seen", vec![Ret::Bool(on)]);
            }
            Msg::Shown(n) => crate::media::shown(n),
            Msg::Eval(s) => {
                self.hook("debug", vec![Ret::Str(s)]);
            }
            Msg::Done(d) => self.done(*d),
        }
        false
    }

    fn done(&mut self, d: Done) {
        match d {
            Done::Sheet(u, text) => {
                let ok = text.is_some();
                {
                    let mut c = self.core.0.borrow_mut();
                    c.sheets.insert(u.clone(), Some(text.unwrap_or_default()));
                    c.dom.version += 1;
                }
                self.hook("sheetDone", vec![Ret::Str(u), Ret::Bool(ok)]);
            }
            Done::Picture(u, p) => {
                let ok = p.is_some();
                {
                    let mut c = self.core.0.borrow_mut();
                    match p {
                        Some(p) => {
                            c.pictures.insert(u.clone(), p);
                            c.dom.version += 1;
                        }
                        None => {
                            c.failed.insert(u.clone());
                        }
                    }
                }
                self.hook("pictureDone", vec![Ret::Str(u), Ret::Bool(ok)]);
            }
            Done::Unpacked(id, size, p) => self.core.0.borrow().unpacked(id, size, p),
            Done::Film(n, serial, h) => {
                let events = self.core.0.borrow_mut().film_news(n, serial, h);
                for e in events {
                    self.hook("media", vec![Ret::Num(n as f64), Ret::Num(f64::from(e))]);
                }
            }
            Done::Data(id, r) if id > OWN => {
                let ok = |r: &Reply| r.status < 400 && !r.mime().starts_with("text/html");
                let code = match r.filter(ok) {
                    Some(r) => Ok((decode(&r), r.url.to_string())),
                    None => Err(()),
                };
                if let Some(s) = self.scripts.iter_mut().find(|s| s.0 == id) {
                    s.1.code = Some(code);
                }
            }
            Done::Data(id, r) => {
                if self.core.0.borrow_mut().dropped.remove(&id) {
                    return;
                }
                let mut args = vec![Ret::Num(id as f64)];
                args.extend(api::reply(r));
                self.hook("answer", args);
            }
        }
    }
}

fn percent(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex.filter(|_| b[i] == b'%') {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    out
}

fn picture(bytes: &[u8]) -> Option<Picture> {
    let start = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    if start
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with('<')
    {
        return start
            .contains("<svg")
            .then(|| crate::svg::file(&String::from_utf8_lossy(bytes)))
            .flatten();
    }
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_000);
    limits.max_image_height = Some(16_000);
    limits.max_alloc = Some(300 << 20);
    r.limits(limits);
    let img = r.decode().ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let most = 4_000_000.0f32;
    let k = (most / (w as f32 * h as f32)).sqrt();
    let img = if k < 1.0 {
        let to = |v: u32| ((v as f32 * k) as u32).max(1);
        img.thumbnail_exact(to(w), to(h))
    } else {
        img
    };
    let img = img.into_rgba8();
    Some(Picture {
        id: 0,
        w,
        h,
        size: img.dimensions(),
        pixels: img.into_raw(),
    })
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0);
    let s = s
        .replace("%2B", "+")
        .replace("%2F", "/")
        .replace("%3D", "=");
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Lay out HTML that is already here, without loading anything or running
/// scripts.
pub fn render(html: &str, url: &str, view: View) -> Scene {
    struct None_;
    impl Cookies for None_ {
        fn get(&self, _: &Url, _: Option<&Url>, _: How) -> String {
            String::new()
        }
        fn set(&self, _: &Url, _: &str, _: How) {}
    }
    let url = Url::parse(url).unwrap_or_else(|_| Url::parse("http://localhost/").expect("valid"));
    let o = Options {
        proxy: None,
        agent: String::new(),
        block: Box::new(|_, _| true),
        cookies: Arc::new(None_),
        lazy: false,
    };
    let mut c = Core {
        base: url.clone(),
        referrer: String::new(),
        agent: String::new(),
        dom: crate::html::parse(html),
        sheets: HashMap::new(),
        extra: HashMap::new(),
        parsed: HashMap::new(),
        pictures: Pictures::default(),
        tried: HashSet::new(),
        failed: HashSet::new(),
        drawn: HashMap::new(),
        view,
        scroll: (0.0, 0.0),
        laid: None,
        caret: None,
        selectors: HashMap::new(),
        touched: None,
        dropped: HashSet::new(),
        films: film::Films::default(),
        near: near::Near::default(),
        unpack: std::sync::mpsc::channel().0,
        start: Instant::now(),
        work: Arc::new(Work {
            client: Client::new(None, ""),
            o: Arc::new(o),
            page: Mutex::new(url.clone()),
            cancel: Arc::default(),
            jobs: Mutex::default(),
            wake: Condvar::new(),
            quit: AtomicBool::new(true),
            pixels: AtomicUsize::new(0),
            sheets: AtomicUsize::new(0),
            packed: Mutex::default(),
        }),
        tell: Arc::new(|_| {}),
        log: false,
        url,
    };
    c.lay();
    let l = c.laid.take().map(|l| l.scene);
    l.and_then(Arc::into_inner).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_helpers() {
        let b = Url::parse("https://a.test/css/x.css").unwrap();
        assert_eq!(
            full_urls("a{b:url(../i.png)} c{d:url( 'q).png' )} e{f:url(data:x)", &b),
            "a{b:url(\"https://a.test/i.png\")} c{d:url(\"https://a.test/css/q).png\")} e{f:url(\"data:x\")"
        );
        assert_eq!(base64("aGVs\nbG8=").unwrap(), b"hello");
        let d = crate::html::parse("<meta http-equiv=Refresh content=\"0; URL='/n'\">");
        assert_eq!(refresh(&d, &b).unwrap().as_str(), "https://a.test/n");
    }

    #[test]
    fn links_never_leave_the_web() {
        let v = View {
            width: 800.0,
            height: 600.0,
            dark: false,
        };
        let s = render(
            "<a href=/x>one</a> <a href='file:///C:/x'>two</a> <a href='javascript:x'>three</a>",
            "https://a.test/",
            v,
        );
        let l: Vec<&str> = s.links.iter().map(|l| l.to.as_str()).collect();
        assert!(
            !l.is_empty() && l.iter().all(|l| *l == "https://a.test/x"),
            "{l:?}"
        );
    }

    /// Open `html` from a small server on this computer, send `steps`, and give
    /// back the title once `done` accepts it.
    fn live(html: &'static str, steps: Vec<Msg>, want: &str) -> (String, Vec<String>) {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}/", server.local_addr().expect("bound"));
        std::thread::spawn(move || {
            for s in server.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut s = s;
                    let mut b = [0; 4096];
                    while let Ok(n) = s.read(&mut b) {
                        if n == 0 {
                            return;
                        }
                        let ask = String::from_utf8_lossy(&b[..n]).into_owned();
                        let path = ask.split(' ').nth(1).unwrap_or("/");
                        let (kind, body) = match path {
                            "/" => ("text/html", html.to_string()),
                            "/data.json" => ("application/json", r#"{"n":42,"s":"halo"}"#.into()),
                            "/m.js" => (
                                "text/javascript",
                                "import {two} from './n.js'; export const four = two * 2; export const at = import.meta.url".into(),
                            ),
                            "/n.js" => ("text/javascript", "export const two = 2".into()),
                            "/x.css" => ("text/css", "u{}".into()),
                            "/late.js" => ("text/javascript", "window.late = 'late'".into()),
                            _ => ("text/plain", ask.clone()),
                        };
                        let r = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                        if s.write_all(r.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let o = Options {
            proxy: None,
            agent: "Test".into(),
            block: Box::new(|_, _| false),
            cookies: Arc::new(crate::jar::Jar::default()),
            lazy: false,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (out, seen) = std::sync::mpsc::channel();
        let keep = tx.clone();
        let from = Start {
            url,
            ..Start::default()
        };
        let view = View {
            width: 800.4,
            height: 600.3,
            dark: false,
        };
        let tell = move |e| {
            let _ = out.send(e);
        };
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn(move || {
                run(
                    &from,
                    view,
                    Arc::new(o),
                    Arc::default(),
                    &tx,
                    &rx,
                    Arc::new(tell),
                )
            })
            .expect("a thread");
        let (mut title, mut other) = (String::new(), Vec::new());
        let mut steps = steps.into_iter();
        let end = Instant::now() + Duration::from_secs(10);
        while title != want && Instant::now() < end {
            match seen.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Scene(s, all)) => {
                    title.clone_from(&s.title);
                    if all {
                        for m in steps.by_ref() {
                            let _ = keep.send(m);
                        }
                    }
                }
                Ok(Event::Go(s, _)) => other.push(format!(
                    "{} {} {}",
                    s.method,
                    s.url.rsplit_once('/').map_or("", |u| u.1),
                    String::from_utf8_lossy(&s.body)
                )),
                Ok(Event::Failed(_, e)) => other.push(e),
                Ok(Event::Better) => other.push("better".into()),
                _ => {}
            }
        }
        (title, other)
    }

    #[test]
    fn scripts_change_the_page() {
        let (t, _) = live(
            "<body><div id=a class=x><b>1</b></div><script>
             const a = document.getElementById('a'); a.innerHTML += '<i>2</i>';
             a.classList.add('y'); a.style.width = '120px';
             const s = document.createElement('style'); s.textContent = '#a{height:30px}'; document.head.append(s);
             const r = a.getBoundingClientRect();
             document.title = [a.children.length, a.className, r.width, r.height, a.querySelector('i').textContent, getComputedStyle(a).display, localStorage.length].join(' ');
             </script>",
            vec![],
            "2 x y 120 30 2 block 0",
        );
        assert_eq!(t, "2 x y 120 30 2 block 0");
    }

    #[test]
    fn names_are_variables() {
        let (t, _) = live(
            "<body><i id=it>x</i><script>fresh = 1; window.other = 2; function f() {}
             document.title = [it.textContent, typeof nothing, fresh + other, 'it' in window, window.f === f].join()</script>",
            vec![],
            "x,undefined,3,true,true",
        );
        assert_eq!(t, "x,undefined,3,true,true");
    }

    #[test]
    fn custom_elements_are_built_in_place() {
        let (t, _) = live(
            "<body><x-a n=1></x-a><x-b></x-b><script>const l = [], a = document.querySelector('x-a');
             customElements.define('x-a', class extends HTMLElement {
               static observedAttributes = ['n'];
               constructor() { super(); this.d = []; l.push(this === a); }
               attributeChangedCallback(k, o, v) { this.d.push(k + v); }
               connectedCallback() { l.push(this.d.join()); } });
             customElements.define('x-b', class extends HTMLElement {
               constructor() { super(); throw 1; } connectedCallback() { l.push('wrong'); } });
             const c = document.createElement('x-a'); l.push(c.d.length, CDATASection.prototype instanceof Text);
             document.title = l.join(' ')</script>",
            vec![],
            "true n1 false 0 true",
        );
        assert_eq!(t, "true n1 false 0 true");
    }

    #[test]
    fn scripts_load_things() {
        let want = "42 halo 4 true late loaded";
        let (t, _) = live(
            "<body><script src=/late.js defer></script><script type=module>
             import {four, at} from '/m.js';
             const d = await (await fetch('/data.json')).json();
             const n = await import('/n.js');
             const x = await new Promise(r => { const q = new XMLHttpRequest(); q.open('GET', '/data.json'); q.onload = () => r(JSON.parse(q.responseText).s); q.send(); });
             if (document.readyState !== 'complete') await new Promise(r => addEventListener('load', r));
             setTimeout(() => requestAnimationFrame(() => document.title = [d.n, x, four, at.endsWith('/m.js') && n.two === 2, late, 'loaded'].join(' ')), 20);
             </script>",
            vec![],
            want,
        );
        assert_eq!(t, want);
    }

    #[test]
    fn scripts_send_things() {
        let want = "POST hi x=1 | PUT yo hi | AB true";
        let (t, _) = live(
            "<script>
             const say = (t, x) => t.split(' ')[0] + ' ' + (/x-a: (.*)/.exec(t) || [])[1] + ' ' + x;
             (async () => {
               const o = [], h = {'x-a': 'hi'};
               let r = await fetch('/echo', {method: 'POST', headers: h, body: 'x=1'});
               o.push(say(await r.text(), 'x=1'));
               const q = new XMLHttpRequest(); q.open('PUT', '/echo', false); q.setRequestHeader('x-a', 'yo'); q.send('hi');
               o.push(say(q.responseText, q.responseText.split('\\r\\n\\r\\n')[1]));
               const s = () => new ReadableStream({start(c) { c.enqueue(new Uint8Array([65, 66])); c.close(); }});
               const z = s().pipeThrough(new CompressionStream('gzip')).pipeThrough(new DecompressionStream('gzip'));
               r = (await fetch('/data.json')).body.getReader();
               o.push(await new Response(z).text() + ' ' + ((await r.read()).value.length > 9 && (await r.read()).done));
               document.title = o.join(' | ');
             })().catch(e => document.title = String(e));
             </script>",
            vec![],
            want,
        );
        assert_eq!(t, want);
    }

    #[test]
    fn what_youtube_needs() {
        // A style sheet that is there already, white space between the items
        // of a flexbox, something fixed in something absolute, whole sizes.
        let want = "load 2 | 20 | 50,7 | true";
        let (t, _) = live(
            "<body style='margin:0;font:14px/20px Arial'><link rel=stylesheet href='/x.css'>
             <div id=f style='display:flex;white-space:pre'>\n<b>a</b>\n\n</div>
             <div style='position:absolute;left:0;right:0'><p><i id=x style='position:fixed;top:7px;width:50px'>a</i></p></div>
             <script>onload = async () => {
               const at = () => { const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '/x.css';
                 const p = new Promise(r => l.onload = r); document.head.append(l); return p; };
               await at(); await at();
               const b = x.getBoundingClientRect();
               document.title = ['load 2', f.offsetHeight, [b.width, b.top], [innerWidth, innerHeight, screen.width, document.documentElement.clientWidth].every(Number.isInteger)].join(' | ');
             }</script>",
            vec![],
            want,
        );
        assert_eq!(t, want);
    }

    #[test]
    fn a_form_is_filled_in_and_sent() {
        let mouse = |w, x, y| Msg::Mouse(w, x, y, 0, 0);
        let (t, other) = live(
            "<body style=margin:0><form action=/go method=post>
             <input name=q style='display:block;width:200px;height:30px;margin:0;border:0'>
             <label style='display:block;height:30px'><input type=checkbox name=c value=1>yes</label>
             <button style='display:block;height:30px;width:100px;margin:0'>Send</button></form>
             <script>document.forms[0].addEventListener('submit', () => document.title = 'sent')</script>",
            vec![
                mouse("down", 20.0, 15.0),
                mouse("up", 20.0, 15.0),
                Msg::Text("hai dunia".into()),
                Msg::Key(true, "Backspace".into(), 0),
                mouse("down", 30.0, 45.0),
                mouse("up", 30.0, 45.0),
                mouse("down", 20.0, 75.0),
                mouse("up", 20.0, 75.0),
            ],
            "sent",
        );
        assert_eq!(t, "sent");
        assert_eq!(other, ["POST go q=hai+duni&c=1"]);
    }

    #[test]
    fn a_script_that_never_ends_is_stopped() {
        let (t, _) = live(
            "<title>x</title><script>for(;;){}</script><script>document.title='next'</script>",
            vec![],
            "next",
        );
        assert_eq!(t, "next");
    }
}
