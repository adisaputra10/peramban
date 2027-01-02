//! Videos and sounds of a page, for `HTMLMediaElement` in `dom.js`.

use super::*;
use crate::media::{on, File, Hear, Piece, Player, Show};
use crate::paint::Bar;
use crate::scene::{grips, BAR};

/// Players of one page.
const MAX_PLAYERS: usize = 12;
/// The buttons go away this long after the mouse moved.
const IDLE: Duration = Duration::from_millis(2_500);
/// For a server that only sends whole files.
const FILE_LIMIT: usize = 256 << 20;

/// News of a player.
pub enum Heard {
    Event(u32),
    Ready(Option<Player>),
}

struct Movie {
    /// Tells it from others that the element had before.
    serial: u64,
    player: Option<Player>,
    /// What came before the player did.
    early: Vec<u32>,
    /// The user wants it.
    asked: bool,
    playing: bool,
    /// It has been started: no poster any more.
    begun: bool,
    muted: bool,
    volume: f64,
    rate: f64,
    repeat: bool,
    seek: Option<f64>,
    size: (u32, u32),
    sound: bool,
    stop: Arc<AtomicBool>,
}

impl Drop for Movie {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Films {
    tx: Option<Sender<Msg>>,
    serial: u64,
    movies: HashMap<Id, Movie>,
    /// What the screen knows of the buttons.
    bars: HashMap<Id, Option<Bar>>,
    over: Option<(Id, Instant)>,
    loud: bool,
    /// Films that the scripts have heard of.
    known: HashSet<Id>,
}

impl Films {
    pub fn new(tx: Sender<Msg>) -> Films {
        Films {
            tx: Some(tx),
            ..Films::default()
        }
    }
}

impl Core {
    /// The size of a film as a picture without contents, for the layout.
    pub(super) fn film_sizes(&self, pictures: &mut Pictures) {
        for (n, m) in &self.films.movies {
            if m.size.0 > 0 {
                let p = Picture {
                    w: m.size.0,
                    h: m.size.1,
                    size: (0, 0),
                    pixels: Vec::new(),
                    id: 0,
                };
                pictures.insert(format!("film:{n}"), Arc::new(p));
            }
        }
    }

    /// Whether the element shows a film now and not its poster.
    pub(super) fn is_film(&self, n: Id, poster: bool) -> bool {
        let m = self.films.movies.get(&n);
        m.is_some_and(|m| m.size.0 > 0 && (m.begun || !poster))
    }

    /// Play `url`, or what a script will send if there is none.
    pub(super) fn open_film(&mut self, n: Id, url: &str, bytes: Option<(Vec<u8>, String)>) -> bool {
        let before = self.films.movies.remove(&n).is_some_and(|m| m.asked);
        let Some(tx) = self.films.tx.clone() else {
            return false;
        };
        if self.films.movies.len() >= MAX_PLAYERS {
            return false;
        }
        self.films.serial += 1;
        let serial = self.films.serial;
        let to = tx.clone();
        let hear: Hear = Arc::new(move |e| {
            let _ = to.send(Msg::Done(Box::new(Done::Film(n, serial, Heard::Event(e)))));
        });
        let tell = self.tell.clone();
        let show: Show = Box::new(move |p| tell(Event::Frame(n as u64, Arc::new(p))));
        let stop = Arc::<AtomicBool>::default();
        let mut m = Movie {
            serial,
            player: None,
            early: Vec::new(),
            asked: before || self.by_user(),
            playing: false,
            begun: false,
            muted: false,
            volume: 1.0,
            rate: 1.0,
            repeat: false,
            seek: None,
            size: (0, 0),
            sound: false,
            stop: stop.clone(),
        };
        if url.is_empty() && bytes.is_none() {
            m.player = Player::stream(n as u64, hear, show);
            let ok = m.player.is_some();
            self.films.movies.insert(n, m);
            return ok;
        }
        self.films.movies.insert(n, m);
        let (work, page, url) = (self.work.clone(), self.url.clone(), url.to_string());
        let run = move || {
            let make = || {
                if let Some((b, mime)) = bytes {
                    return Player::file(&File::from_bytes(b), &mime, n as u64, hear, show);
                }
                if (work.o.block)(&url, page.as_str()) {
                    return None;
                }
                let at = Url::parse(&url).ok()?;
                let mime = Arc::new(Mutex::new(String::new()));
                let (kind, quit) = (mime.clone(), stop.clone());
                let fetch = move |from, to| fetch(&work, &at, &page, (from, to), &kind, &quit);
                let f = File::open(Box::new(fetch), stop)?;
                let mime = mime.lock().unwrap_or_else(|e| e.into_inner()).clone();
                Player::file(&f, &kind_of(&mime, &url), n as u64, hear, show)
            };
            let p = make();
            let _ = tx.send(Msg::Done(Box::new(Done::Film(n, serial, Heard::Ready(p)))));
        };
        let thread = std::thread::Builder::new().name("media-open".into());
        thread.stack_size(4 << 20).spawn(run).is_ok()
    }

    pub(super) fn close_film(&mut self, n: Id) {
        self.films.movies.remove(&n);
    }

    /// Change how it plays. What comes before the player is there is kept.
    pub(super) fn film_do(&mut self, n: Id, what: &str, v: f64) {
        let user = self.by_user();
        let Some(m) = self.films.movies.get_mut(&n) else {
            return;
        };
        match what {
            "play" => {
                m.playing = true;
                m.asked |= user;
                if !std::mem::replace(&mut m.begun, true) {
                    self.dom.version += 1;
                }
            }
            "pause" => m.playing = false,
            "seek" => m.seek = Some(v.max(0.0)),
            "muted" => m.muted = v != 0.0,
            "volume" => m.volume = v,
            "rate" => m.rate = v,
            "repeat" => m.repeat = v != 0.0,
            _ => {}
        }
        let Some(p) = &m.player else { return };
        match what {
            "play" => p.play(),
            "pause" => p.pause(),
            "seek" => {
                p.seek(v.max(0.0));
                m.seek = None;
            }
            "muted" | "volume" => p.sound(m.muted, m.volume),
            "rate" => p.rate(v),
            "repeat" => p.repeat(m.repeat),
            "length" => p.length(v),
            "end" => p.end(v != 0.0),
            _ => {}
        }
    }

    pub(super) fn player(&mut self, n: Id) -> Option<&mut Player> {
        self.films.movies.get_mut(&n)?.player.as_mut()
    }

    /// What the page has to hear about a player: numbers of events.
    pub(super) fn film_news(&mut self, n: Id, serial: u64, h: Heard) -> Vec<u32> {
        let Some(m) = self.films.movies.get_mut(&n).filter(|m| m.serial == serial) else {
            return Vec::new();
        };
        let events = match h {
            Heard::Event(e) if m.player.is_none() => {
                m.early.push(e);
                return Vec::new();
            }
            Heard::Event(e) => vec![e],
            Heard::Ready(None) => vec![on::ERROR],
            Heard::Ready(Some(p)) => {
                p.sound(m.muted, m.volume);
                p.repeat(m.repeat);
                if m.rate != 1.0 {
                    p.rate(m.rate);
                }
                if m.playing {
                    p.play();
                }
                m.player = Some(p);
                std::mem::take(&mut m.early)
            }
        };
        if let Some(p) = &m.player {
            let i = p.info();
            if events.contains(&on::METADATA) {
                if let Some(t) = m.seek.take() {
                    p.seek(t);
                }
            }
            m.sound = i.sound;
            if i.size.0 > 0 && i.size != m.size {
                m.size = i.size;
                self.dom.version += 1;
            }
        }
        events
    }

    /// Nothing of it can be played. The other engine knows more formats.
    pub(super) fn film_lost(&mut self, n: Id) {
        if self.films.movies.remove(&n).is_some_and(|m| m.asked) {
            (self.tell)(Event::Better);
        }
    }

    /// Once the page is laid out: how large the films are.
    pub(super) fn fit_films(&self) {
        let Some(l) = &self.laid else { return };
        for (n, m) in &self.films.movies {
            if let (Some(p), Some((r, _))) = (&m.player, l.scene.places.get(n)) {
                p.fit(r.w, r.h);
            }
        }
    }

    pub(super) fn see_films(&self, seen: bool) {
        for m in self.films.movies.values() {
            if let Some(p) = &m.player {
                p.see(seen);
            }
        }
    }

    /// Show the buttons as they have to be now. Gives films that are new.
    pub(super) fn update_bars(&mut self) -> Vec<Id> {
        let mut new = Vec::new();
        let loud = self.films.movies.values().any(|m| {
            let p = m.player.as_ref().map(Player::info);
            let on = p.is_some_and(|i| !i.paused && !i.ended && i.ready > 2);
            on && m.playing && m.sound && !m.muted && m.volume > 0.0
        });
        if loud != self.films.loud {
            self.films.loud = loud;
            (self.tell)(Event::Sound(loud));
        }
        let Some(l) = self.laid.as_ref().map(|l| l.scene.clone()) else {
            return new;
        };
        for d in &l.draws {
            let Shape::Film(n, _) = d.shape else { continue };
            let n = n as Id;
            if self.films.known.insert(n) {
                new.push(n);
            }
            let bar = self.bar(n, d.at.h);
            if self.films.bars.get(&n) != Some(&bar) {
                self.films.bars.insert(n, bar);
                (self.tell)(Event::Bar(n as u64, bar));
            }
        }
        new
    }

    fn bar(&self, n: Id, height: f32) -> Option<Bar> {
        self.dom.attr(n, "controls")?;
        let Some(m) = self.films.movies.get(&n) else {
            return Some(Bar {
                time: 0.0,
                duration: 0.0,
                volume: 1.0,
                paused: true,
                muted: self.dom.attr(n, "muted").is_some(),
            });
        };
        let i = m.player.as_ref().map(Player::info);
        let over = self.films.over;
        let used = over.is_some_and(|o| o.0 == n && o.1.elapsed() < IDLE);
        let paused = !m.playing || i.is_some_and(|i| i.ended);
        if !paused && !used && height > BAR + 20.0 {
            return None;
        }
        // Tenths of a second are more than anyone sees.
        let time = m.seek.or(i.map(|i| i.time)).unwrap_or(0.0);
        Some(Bar {
            time: (time as f32 * 4.0).round() / 4.0,
            duration: i.map_or(0.0, |i| i.duration as f32).max(0.0),
            volume: m.volume as f32,
            paused,
            muted: m.muted,
        })
    }

    /// The mouse is over this element.
    pub(super) fn over_film(&mut self, n: Option<Id>) {
        if let Some(n) = n.filter(|n| matches!(self.dom.tag(*n), "video" | "audio")) {
            self.films.over = Some((n, Instant::now()));
        }
    }

    /// Which button is at this place of the window: its name, and how far along
    /// it. While `held` is dragged, only that one counts.
    pub(super) fn grip(
        &mut self,
        n: Id,
        x: f32,
        y: f32,
        held: &str,
    ) -> Option<(&'static str, f64)> {
        self.fresh();
        let (r, fixed) = *self.laid.as_ref()?.scene.places.get(&n)?;
        let (sx, sy) = if fixed { (0.0, 0.0) } else { self.scroll };
        let (x, y) = (x + sx - r.x, y + sy - r.y);
        let g = grips(r.w);
        let along = |(a, b): (f32, f32)| f64::from(((x - a) / (b - a)).clamp(0.0, 1.0));
        match held {
            "time" => return Some(("time", along(g.track))),
            "volume" => return Some(("volume", along(g.volume?))),
            _ => {}
        }
        if r.h > BAR + 20.0 && y < r.h - BAR {
            return None;
        }
        let has = |(a, b): (f32, f32), more: f32| x >= a - more && x <= b + more;
        Some(if has(g.play, 0.0) {
            ("play", 0.0)
        } else if has(g.mute, 0.0) {
            ("mute", 0.0)
        } else if g.volume.is_some_and(|v| has(v, 6.0)) {
            ("volume", along(g.volume?))
        } else if has(g.track, 6.0) {
            ("time", along(g.track))
        } else {
            ("", 0.0)
        })
    }
}

/// Part of a file from a server.
fn fetch(
    work: &Work,
    at: &Url,
    page: &Url,
    (from, to): (u64, u64),
    kind: &Mutex<String>,
    stop: &AtomicBool,
) -> Option<Piece> {
    let ask = Ask {
        headers: vec![("Range".into(), format!("bytes={from}-{to}"))],
        ..work.part(page)
    };
    let want = Want {
        accept: "*/*",
        limit: FILE_LIMIT,
        secure: page.scheme() == "https",
        go_on: &|r| matches!(r.status, 200 | 206),
    };
    let r = work.client.ask(at, &want, &ask, stop).ok()?;
    *kind.lock().unwrap_or_else(|e| e.into_inner()) = r.mime();
    match r.status {
        200 => Some(Piece {
            from: 0,
            total: r.body.len() as u64,
            bytes: r.body,
        }),
        206 => {
            let (place, total) = r
                .header("content-range")?
                .strip_prefix("bytes ")?
                .split_once('/')?;
            Some(Piece {
                from: place.split('-').next()?.trim().parse().ok()?,
                total: total.trim().parse().ok()?,
                bytes: r.body,
            })
        }
        _ => None,
    }
}

/// Some servers do not say what a file is, but its name does.
fn kind_of(mime: &str, url: &str) -> String {
    if mime.starts_with("video/") || mime.starts_with("audio/") {
        return mime.into();
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    let end = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match &*end {
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        _ => "video/mp4",
    }
    .into()
}
