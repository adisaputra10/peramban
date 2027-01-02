//! Runs a page in a process of its own, because its scripts are not to be
//! trusted: [`serve`] is that process, [`Remote`] the browser's end.
//!
//! Both talk over stdin and stdout in frames: length, kind, contents. Cookies
//! and the list of what to block stay with the browser, which is asked each time.

use crate::jar::{Cookies, How};
use crate::layout::Picture;
use crate::page::{self, Event, Msg, Options, Start, View};
use crate::paint::Bar;
use crate::scene::{Draw, Link, Rect, Scene, Shape};
use crate::style::{Family, Fit};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use url::Url;

const MAX_FRAME: usize = 256 << 20;
const STACK: usize = 128 << 20;

// ------------------------------------------------------------------- frames

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn new(kind: u8) -> Out {
        Out(vec![kind])
    }
    fn u8(mut self, v: u8) -> Out {
        self.0.push(v);
        self
    }
    fn bool(self, v: bool) -> Out {
        self.u8(u8::from(v))
    }
    fn int(mut self, v: u64) -> Out {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn num(mut self, v: f32) -> Out {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn nums(self, l: &[f32]) -> Out {
        l.iter().fold(self, |o, v| o.num(*v))
    }
    fn bytes(mut self, v: &[u8]) -> Out {
        self = self.int(v.len() as u64);
        self.0.extend(v);
        self
    }
    fn str(self, v: &str) -> Out {
        self.bytes(v.as_bytes())
    }
    fn raw(mut self, v: &[u8]) -> Out {
        self.0.extend(v);
        self
    }
    fn rect(self, r: &Rect) -> Out {
        self.nums(&[r.x, r.y, r.w, r.h])
    }
}

/// Reads a frame. Nothing in it is taken for granted: what comes from a page's
/// process may have been made by a hostile site.
struct In<'a>(&'a [u8]);

impl In<'_> {
    fn raw<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.raw::<1>().map(|a| a[0])
    }
    fn bool(&mut self) -> Option<bool> {
        Some(self.u8()? != 0)
    }
    fn int(&mut self) -> Option<u64> {
        self.raw().map(u64::from_le_bytes)
    }
    fn num(&mut self) -> Option<f32> {
        let v = f32::from_le_bytes(self.raw()?);
        Some(if v.is_finite() {
            v.clamp(-1e7, 1e7)
        } else {
            0.0
        })
    }
    fn nums<const N: usize>(&mut self) -> Option<[f32; N]> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = self.num()?;
        }
        Some(out)
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = usize::try_from(self.int()?).ok()?;
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a.to_vec())
    }
    fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn rect(&mut self) -> Option<Rect> {
        let [x, y, w, h] = self.nums()?;
        Some(Rect { x, y, w, h })
    }
    /// A list, each item of which takes at least a byte.
    fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = usize::try_from(self.int()?).ok()?;
        let mut out = Vec::new();
        for _ in 0..n.min(self.0.len()) {
            out.push(f(self)?);
        }
        Some(out)
    }
}

fn read_frame(r: &mut impl Read) -> Option<Vec<u8>> {
    let mut n = [0; 4];
    r.read_exact(&mut n).ok()?;
    let n = u32::from_le_bytes(n) as usize;
    if n == 0 || n > MAX_FRAME {
        return None;
    }
    let mut b = Vec::new();
    let got = r.take(n as u64).read_to_end(&mut b).ok()?;
    (got == n).then_some(b)
}

/// Writes frames from a channel, so that nobody waits for the other process.
fn writer(mut w: impl Write + Send + 'static) -> Sender<Vec<u8>> {
    let (tx, rx) = channel::<Vec<u8>>();
    let _ = std::thread::Builder::new()
        .name("page-write".into())
        .spawn(move || {
            for f in rx {
                let n = (f.len() as u32).to_le_bytes();
                if w.write_all(&n).and_then(|()| w.write_all(&f)).is_err() || w.flush().is_err() {
                    return;
                }
            }
        });
    tx
}

// Browser to page.
const START: u8 = 1;
const VIEW: u8 = 2;
const SCROLL: u8 = 3;
const MOUSE: u8 = 4;
const KEY: u8 = 5;
const TEXT: u8 = 6;
const CHOSEN: u8 = 7;
const SEEN: u8 = 8;
const STOP: u8 = 9;
const ANSWER: u8 = 10;
const SHOWN: u8 = 11;
// Page to browser.
const ADDRESS: u8 = 20;
const SCENE: u8 = 21;
const PICTURE: u8 = 22;
const OTHER: u8 = 23;
const FAILED: u8 = 24;
const GO: u8 = 25;
const SCROLLED: u8 = 26;
const CHOOSE: u8 = 27;
const TYPING: u8 = 28;
const HISTORY: u8 = 29;
const COPY: u8 = 30;
const BETTER: u8 = 31;
const COOKIES: u8 = 32;
const SET_COOKIE: u8 = 33;
const BLOCK: u8 = 34;
const FRAME: u8 = 35;
const BAR: u8 = 36;
const SOUND: u8 = 37;
const FORGET: u8 = 38;

fn put_view(o: Out, v: &View) -> Out {
    o.num(v.width).num(v.height).bool(v.dark)
}
fn get_view(i: &mut In) -> Option<View> {
    Some(View {
        width: i.num()?,
        height: i.num()?,
        dark: i.bool()?,
    })
}
fn put_start(o: Out, s: &Start) -> Out {
    o.str(&s.url)
        .str(&s.method)
        .str(&s.kind)
        .bytes(&s.body)
        .str(&s.referrer)
}
fn get_start(i: &mut In) -> Option<Start> {
    Some(Start {
        url: i.str()?,
        method: i.str()?,
        kind: i.str()?,
        body: i.bytes()?,
        referrer: i.str()?,
    })
}
fn put_how(o: Out, h: How) -> Out {
    o.u8(match h {
        How::Page(false) => 0,
        How::Page(true) => 1,
        How::Part => 2,
        How::Script => 3,
    })
}
fn get_how(i: &mut In) -> Option<How> {
    Some(match i.u8()? {
        0 => How::Page(false),
        1 => How::Page(true),
        2 => How::Part,
        _ => How::Script,
    })
}

// ------------------------------------------------------------------- scenes

const FAMILIES: [Family; 7] = [
    Family::Sans,
    Family::Ui,
    Family::Serif,
    Family::Georgia,
    Family::Verdana,
    Family::Tahoma,
    Family::Mono,
];

const FITS: [Fit; 4] = [Fit::Fill, Fit::Contain, Fit::Cover, Fit::None];

/// The number of a picture that the other side knows, and whether it is new.
fn number(p: &Picture, sent: &mut HashSet<u64>) -> (u64, bool) {
    use std::hash::{Hash, Hasher};
    if p.id != 0 {
        return (p.id, false);
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (p.w, p.h, p.size).hash(&mut h);
    p.pixels.hash(&mut h);
    let n = h.finish() | 1 << 63;
    (n, sent.insert(n))
}

fn put_picture(n: u64, p: &Picture, kind: u8) -> Vec<u8> {
    Out::new(kind)
        .int(n)
        .int(u64::from(p.w))
        .int(u64::from(p.h))
        .int(u64::from(p.size.0))
        .int(u64::from(p.size.1))
        .bytes(&p.pixels)
        .0
}

fn get_picture(i: &mut In) -> Option<(u64, Picture)> {
    let n = i.int()?;
    let mut size = || u32::try_from(i.int()?).ok().filter(|v| *v <= 1 << 16);
    let (w, h, size) = (size()?, size()?, (size()?, size()?));
    let pixels = i.bytes()?;
    let fits = size.0 > 0 && pixels.len() as u64 == u64::from(size.0) * u64::from(size.1) * 4;
    fits.then_some((
        n,
        Picture {
            w,
            h,
            size,
            pixels,
            id: n,
        },
    ))
}

fn put_scene(s: &Scene, done: bool, sent: &mut HashSet<u64>, tx: &Sender<Vec<u8>>) -> Vec<u8> {
    let mut o = Out::new(SCENE)
        .bool(done)
        .str(&s.url)
        .str(&s.title)
        .num(s.width)
        .num(s.height)
        .raw(&s.background)
        .int(s.draws.len() as u64);
    for d in &s.draws {
        o = o.rect(&d.at).nums(&d.radius).bool(d.clip.is_some());
        if let Some(c) = &d.clip {
            o = o.rect(c);
        }
        o = o.bool(d.fixed);
        o = match &d.shape {
            Shape::Fill(c) => o.u8(0).raw(c),
            Shape::Gradient(a, l) => {
                let o = o.u8(1).num(*a).int(l.len() as u64);
                l.iter().fold(o, |o, (at, c)| o.num(*at).raw(c))
            }
            Shape::Border(w, c) => c.iter().fold(o.u8(2).nums(w), |o, c| o.raw(c)),
            Shape::Image(p, r, repeat, opacity) => {
                let (n, new) = number(p, sent);
                if new {
                    let _ = tx.send(put_picture(n, p, PICTURE));
                }
                o.u8(3).int(n).rect(r).bool(*repeat).num(*opacity)
            }
            Shape::Text {
                text,
                font,
                size,
                spacing,
                color,
                baseline,
                underline,
                strike,
            } => {
                let f = FAMILIES.iter().position(|f| *f == font.0).unwrap_or(0);
                o.u8(4)
                    .str(text)
                    .u8(f as u8)
                    .bool(font.1)
                    .bool(font.2)
                    .nums(&[*size, *spacing, *baseline])
                    .raw(color)
                    .bool(*underline)
                    .bool(*strike)
            }
            Shape::Film(n, fit) => {
                let f = FITS.iter().position(|f| f == fit).unwrap_or(0);
                o.u8(5).int(*n).u8(f as u8)
            }
        };
    }
    o = o.int(s.links.len() as u64);
    for l in &s.links {
        o = o.rect(&l.at).str(&l.to).bool(l.fixed);
    }
    o = o.int(s.anchors.len() as u64);
    for (k, v) in &s.anchors {
        o = o.str(k).num(*v);
    }
    o.0
}

fn get_scene(i: &mut In, pictures: &HashMap<u64, Arc<Picture>>) -> Option<(Scene, bool)> {
    let done = i.bool()?;
    let (url, title) = (i.str()?, i.str()?);
    let (width, height, background) = (i.num()?, i.num()?, i.raw()?);
    let draws = i.list(|i| {
        let (at, radius) = (i.rect()?, i.nums()?);
        let clip = if i.bool()? { Some(i.rect()?) } else { None };
        let fixed = i.bool()?;
        let shape = match i.u8()? {
            0 => Shape::Fill(i.raw()?),
            1 => Shape::Gradient(i.num()?, i.list(|i| Some((i.num()?, i.raw()?)))?),
            2 => Shape::Border(i.nums()?, [i.raw()?, i.raw()?, i.raw()?, i.raw()?]),
            3 => {
                let n = i.int()?;
                let (r, repeat, opacity) = (i.rect()?, i.bool()?, i.num()?);
                match pictures.get(&n) {
                    Some(p) => Shape::Image(p.clone(), r, repeat, opacity),
                    // It may come later.
                    None => {
                        let p = Picture {
                            w: 0,
                            h: 0,
                            size: (0, 0),
                            pixels: Vec::new(),
                            id: n,
                        };
                        Shape::Image(Arc::new(p), r, repeat, opacity)
                    }
                }
            }
            4 => {
                let text = i.str()?;
                let family = *FAMILIES.get(usize::from(i.u8()?))?;
                let font = (family, i.bool()?, i.bool()?);
                let [size, spacing, baseline] = i.nums()?;
                Shape::Text {
                    text,
                    font,
                    size: size.clamp(0.0, 2_000.0),
                    spacing,
                    baseline,
                    color: i.raw()?,
                    underline: i.bool()?,
                    strike: i.bool()?,
                }
            }
            5 => Shape::Film(i.int()?, *FITS.get(usize::from(i.u8()?))?),
            _ => return None,
        };
        Some(Draw {
            at,
            radius,
            clip,
            fixed,
            shape,
        })
    })?;
    let links = i.list(|i| {
        Some(Link {
            at: i.rect()?,
            to: i.str()?,
            fixed: i.bool()?,
        })
    })?;
    let anchors = i.list(|i| Some((i.str()?, i.num()?)))?;
    let scene = Scene {
        url,
        title,
        width,
        height,
        background,
        draws,
        links,
        anchors: anchors.into_iter().collect(),
        ..Scene::default()
    };
    Some((scene, done))
}

// -------------------------------------------------------- the page's process

/// Questions for the browser.
struct Line {
    tx: Sender<Vec<u8>>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Sender<String>>>,
}

impl Line {
    fn ask(&self, o: impl FnOnce(u64) -> Out) -> String {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(n, tx);
        let _ = self.tx.send(o(n).0);
        rx.recv().unwrap_or_default()
    }
}

impl Cookies for Line {
    fn get(&self, url: &Url, site: Option<&Url>, how: How) -> String {
        self.ask(|n| {
            let o = Out::new(COOKIES).int(n).str(url.as_str());
            put_how(o.str(site.map_or("", Url::as_str)), how)
        })
    }
    fn set(&self, url: &Url, line: &str, how: How) {
        let o = Out::new(SET_COOKIE).str(url.as_str()).str(line);
        let _ = self.tx.send(put_how(o, how).0);
    }
}

/// Be the process of one page, until the browser closes the connection.
pub fn serve() {
    let tx = writer(std::io::stdout());
    let mut input = std::io::stdin();
    let first = read_frame(&mut input);
    let start = first.as_deref().and_then(|f| {
        let mut i = In(f);
        (i.u8()? == START).then_some(())?;
        let (from, view) = (get_start(&mut i)?, get_view(&mut i)?);
        let (proxy, agent) = (i.str()?, i.str()?);
        Some((from, view, proxy, agent))
    });
    let Some((from, view, proxy, agent)) = start else {
        return;
    };
    let line = Arc::new(Line {
        tx: tx.clone(),
        next: AtomicU64::new(1),
        waiting: Mutex::default(),
    });
    let l = line.clone();
    let o = Options {
        proxy: proxy.parse().ok(),
        agent,
        block: Box::new(move |uri, site| {
            uri.starts_with("http") && l.ask(|n| Out::new(BLOCK).int(n).str(uri).str(site)) == "1"
        }),
        cookies: line.clone(),
        lazy: true,
    };
    let cancel = Arc::<AtomicBool>::default();
    let (msgs, rx) = channel();
    let sent = Mutex::new(HashSet::new());
    let end = tx.clone();
    let tell = move |e: Event| {
        let f = match e {
            Event::Address(u) => Out::new(ADDRESS).str(&u).0,
            Event::Scene(s, done) => {
                let mut sent = sent.lock().unwrap_or_else(|e| e.into_inner());
                put_scene(&s, done, &mut sent, &tx)
            }
            Event::Other(u) => Out::new(OTHER).str(&u).0,
            Event::Failed(u, e) => Out::new(FAILED).str(&u).str(&e).0,
            Event::Go(s, new) => put_start(Out::new(GO), &s).bool(new).0,
            Event::Scroll(x, y) => Out::new(SCROLLED).num(x).num(y).0,
            Event::Choose(id, x, y, l, at) => {
                let o = Out::new(CHOOSE).int(id as u64).num(x).num(y);
                let o = l.iter().fold(o.int(l.len() as u64), |o, s| o.str(s));
                o.int(at as u64).0
            }
            Event::Typing(on) => Out::new(TYPING).bool(on).0,
            Event::History(n) => Out::new(HISTORY).bool(n < 0).0,
            Event::Copy(t) => Out::new(COPY).str(&t).0,
            Event::Better => Out::new(BETTER).0,
            Event::Picture(n, Some(p)) => put_picture(n, &p, PICTURE),
            Event::Picture(n, None) => Out::new(FORGET).int(n).0,
            Event::Frame(n, p) => put_picture(n, &p, FRAME),
            Event::Bar(n, b) => {
                let o = Out::new(BAR).int(n).bool(b.is_some());
                match b {
                    Some(b) => {
                        let o = o.nums(&[b.time, b.duration, b.volume]);
                        o.bool(b.paused).bool(b.muted).0
                    }
                    None => o.0,
                }
            }
            Event::Sound(on) => Out::new(SOUND).bool(on).0,
        };
        let _ = tx.send(f);
    };
    let (stop, keep) = (cancel.clone(), msgs.clone());
    let _ = std::thread::Builder::new()
        .name("page".into())
        .stack_size(STACK)
        .spawn(move || {
            let run = std::panic::AssertUnwindSafe(|| {
                page::run(&from, view, Arc::new(o), cancel, &keep, &rx, Arc::new(tell));
            });
            if std::panic::catch_unwind(run).is_err() {
                std::process::exit(3);
            }
            // What was said last has to get out first.
            drop(end);
        });
    while let Some(f) = read_frame(&mut input) {
        let mut i = In(&f);
        let m = (|| {
            Some(match i.u8()? {
                VIEW => Msg::View(get_view(&mut i)?),
                SCROLL => Msg::Scroll(i.num()?, i.num()?),
                MOUSE => {
                    let what = ["move", "down", "up"][usize::from(i.u8()?.min(2))];
                    Msg::Mouse(what, i.num()?, i.num()?, i.u8()?, i.u8()?)
                }
                KEY => Msg::Key(i.bool()?, i.str()?, i.u8()?),
                TEXT => Msg::Text(i.str()?),
                CHOSEN => Msg::Chosen(i.int()? as usize, i.int()? as usize),
                SEEN => Msg::Seen(i.bool()?),
                SHOWN => {
                    // Not through the page, which may be busy.
                    crate::media::shown(i.int()?);
                    return None;
                }
                STOP => {
                    stop.store(true, Ordering::Relaxed);
                    return None;
                }
                ANSWER => {
                    let n = i.int()?;
                    let mut w = line.waiting.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(tx) = w.remove(&n) {
                        let _ = tx.send(i.str()?);
                    }
                    return None;
                }
                _ => return None,
            })
        })();
        if let Some(m) = m {
            let _ = msgs.send(m);
        }
    }
    std::process::exit(0);
}

// ------------------------------------------------------- the browser's side

/// A page in another process. Dropping it ends that process.
pub struct Remote {
    tx: Sender<Vec<u8>>,
    child: Child,
    gone: Arc<AtomicBool>,
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Relaxed);
        // Windows needs no one to wait for it.
        let _ = self.child.kill();
    }
}

impl Remote {
    /// Run `command`, which has to end up in [`serve`]. `started` sees the
    /// process before it gets to work.
    pub fn open(
        command: &mut Command,
        started: impl FnOnce(&Child),
        from: &Start,
        view: View,
        o: Options,
        tell: impl Fn(Event) + Send + 'static,
    ) -> std::io::Result<Remote> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        started(&child);
        let (Some(to), Some(mut out)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        };
        let tx = writer(to);
        let proxy = o.proxy.map(|p| p.to_string()).unwrap_or_default();
        let hello = put_view(put_start(Out::new(START), from), &view);
        let _ = tx.send(hello.str(&proxy).str(&o.agent).0);
        let gone = Arc::<AtomicBool>::default();
        let (answer, over, url) = (tx.clone(), gone.clone(), from.url.clone());
        std::thread::Builder::new()
            .name("page-read".into())
            .spawn(move || {
                let mut pictures = Kept::default();
                let mut finished = false;
                while let Some(f) = read_frame(&mut out) {
                    let e = hear(&f, &o, &answer, &mut pictures);
                    if over.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(e) = e {
                        finished |=
                            matches!(e, Event::Other(_) | Event::Failed(..) | Event::Better);
                        tell(e);
                    }
                }
                if !finished && !over.load(Ordering::Relaxed) {
                    eprintln!("the process of {url} ended");
                    tell(Event::Better);
                }
            })?;
        Ok(Remote { tx, child, gone })
    }

    pub fn send(&self, m: Msg) {
        let o = match m {
            Msg::View(v) => put_view(Out::new(VIEW), &v),
            Msg::Scroll(x, y) => Out::new(SCROLL).num(x).num(y),
            Msg::Mouse(what, x, y, button, mods) => {
                let w = match what {
                    "down" => 1,
                    "up" => 2,
                    _ => 0,
                };
                Out::new(MOUSE).u8(w).num(x).num(y).u8(button).u8(mods)
            }
            Msg::Key(down, k, mods) => Out::new(KEY).bool(down).str(&k).u8(mods),
            Msg::Text(t) => Out::new(TEXT).str(&t),
            Msg::Chosen(id, i) => Out::new(CHOSEN).int(id as u64).int(i as u64),
            Msg::Seen(on) => Out::new(SEEN).bool(on),
            Msg::Shown(n) => Out::new(SHOWN).int(n),
            Msg::Done(_) | Msg::Eval(_) => return,
        };
        let _ = self.tx.send(o.0);
    }

    /// Load nothing more, but keep the page.
    pub fn stop(&self) {
        let _ = self.tx.send(Out::new(STOP).0);
    }
}

/// What a page has sent.
#[derive(Default)]
struct Kept {
    /// Pictures that stay for as long as the page does.
    small: HashMap<u64, Arc<Picture>>,
    sizes: HashMap<u64, usize>,
    bytes: usize,
}

impl Kept {
    /// `None` if that is too much.
    fn count(&mut self, n: u64, bytes: usize) -> Option<()> {
        self.bytes -= self.sizes.remove(&n).unwrap_or(0);
        if self.bytes + bytes > 768 << 20 {
            return None;
        }
        self.bytes += bytes;
        if bytes > 0 {
            self.sizes.insert(n, bytes);
        }
        Some(())
    }
}

/// A frame from the page: an event, or a question to answer.
fn hear(f: &[u8], o: &Options, answer: &Sender<Vec<u8>>, pictures: &mut Kept) -> Option<Event> {
    let mut i = In(f);
    Some(match i.u8()? {
        ADDRESS => Event::Address(web(i.str()?)?),
        SCENE => {
            let (s, done) = get_scene(&mut i, &pictures.small)?;
            Event::Scene(Arc::new(s), done)
        }
        PICTURE => {
            let (n, p) = get_picture(&mut i)?;
            pictures.count(n, p.pixels.len())?;
            let p = Arc::new(p);
            if n >> 63 == 0 {
                Event::Picture(n, Some(p))
            } else {
                pictures.small.insert(n, p);
                return None;
            }
        }
        FORGET => {
            let n = i.int()?;
            pictures.count(n, 0)?;
            Event::Picture(n, None)
        }
        OTHER => Event::Other(web(i.str()?)?),
        FAILED => Event::Failed(i.str()?, i.str()?),
        GO => {
            let mut s = get_start(&mut i)?;
            s.url = web(s.url)?;
            Event::Go(s, i.bool()?)
        }
        SCROLLED => Event::Scroll(i.num()?, i.num()?),
        CHOOSE => {
            let (id, x, y) = (i.int()? as usize, i.num()?, i.num()?);
            let mut l = i.list(In::str)?;
            l.truncate(2_000);
            Event::Choose(id, x, y, l, i.int()? as usize)
        }
        TYPING => Event::Typing(i.bool()?),
        HISTORY => Event::History(if i.bool()? { -1 } else { 1 }),
        COPY => Event::Copy(i.str()?),
        BETTER => Event::Better,
        FRAME => {
            let (n, p) = get_picture(&mut i)?;
            Event::Frame(n, Arc::new(p))
        }
        BAR => {
            let (n, on) = (i.int()?, i.bool()?);
            let bar = if on {
                let [time, duration, volume] = i.nums()?;
                Some(Bar {
                    time,
                    duration,
                    volume,
                    paused: i.bool()?,
                    muted: i.bool()?,
                })
            } else {
                None
            };
            Event::Bar(n, bar)
        }
        SOUND => Event::Sound(i.bool()?),
        COOKIES => {
            let (n, url, site) = (i.int()?, i.str()?, i.str()?);
            let how = get_how(&mut i)?;
            let text = Url::parse(&url).ok().map(|u| {
                let site = Url::parse(&site).ok();
                o.cookies.get(&u, site.as_ref(), how)
            });
            let _ = answer.send(Out::new(ANSWER).int(n).str(&text.unwrap_or_default()).0);
            return None;
        }
        SET_COOKIE => {
            let (url, line) = (Url::parse(&i.str()?).ok()?, i.str()?);
            o.cookies.set(&url, &line, get_how(&mut i)?);
            return None;
        }
        BLOCK => {
            let (n, uri, site) = (i.int()?, i.str()?, i.str()?);
            let no = if (o.block)(&uri, &site) { "1" } else { "" };
            let _ = answer.send(Out::new(ANSWER).int(n).str(no).0);
            return None;
        }
        _ => return None,
    })
}

/// Only addresses of websites; never files on this computer.
fn web(u: String) -> Option<String> {
    let ok = Url::parse(&u).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    ok.then_some(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_arrives_as_it_was_sent() {
        let html = "<title>T\u{e9}</title><body style='background:#123'><a name=x href=/to>link</a>
            <div style='border:2px solid red;border-radius:4px;background:linear-gradient(red,blue)'>box</div>
            <svg width=20 height=20><path d='M0 0h20v20z'/></svg>";
        let view = View {
            width: 400.0,
            height: 300.0,
            dark: false,
        };
        let s = page::render(html, "http://a.test/", view);
        let (tx, rx) = channel();
        let f = put_scene(&s, true, &mut HashSet::new(), &tx);
        let mut pictures = HashMap::new();
        for p in rx.try_iter() {
            let (n, p) = get_picture(&mut In(&p[1..])).expect("a picture");
            pictures.insert(n, Arc::new(p));
        }
        assert_eq!(pictures.len(), 1);
        let (t, done) = get_scene(&mut In(&f[1..]), &pictures).expect("a scene");
        assert!(done);
        assert_eq!((&t.title, t.width, t.height), (&s.title, s.width, s.height));
        assert_eq!(t.links[0].to, "http://a.test/to");
        let draw = |s: &Scene| {
            let mut px = vec![0; 400 * 300];
            let mut target = crate::paint::Target {
                pixels: &mut px,
                w: 400,
                h: 300,
            };
            crate::paint::Painter::default().paint(s, &mut target, (0.0, 0.0), 1.0);
            px
        };
        assert!(draw(&s) == draw(&t));
        // Broken frames are refused, whatever is missing.
        for n in 1..f.len() {
            let _ = get_scene(&mut In(&f[1..n]), &pictures);
        }
        assert!(web("file:///c:/x".into()).is_none());
    }
}
