//! Plays video and sound with the player that is part of Windows (Media
//! Foundation). On other systems nothing can be played.
//!
//! A file is read in parts through the connection of the page, so that it goes
//! the same way as everything else, a VPN included.
//!
//! # Unsafe contract
//!
//! All calls go to Media Foundation. Its media engine and source buffers may be
//! used from any thread of the multithreaded apartment, which every thread here
//! joins first. They are never used after `Shutdown`, except for calls that
//! then fail.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub use real::{can_stream, Player};
#[cfg(not(windows))]
pub use stub::{can_stream, Player};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What is asked for at a time.
const PART: u64 = 1 << 20;
/// Parts that are kept.
const KEPT: usize = 32;

/// Bytes from a place on, and the size of the whole file. A server that knows
/// no parts sends everything, from 0.
pub struct Piece {
    pub from: u64,
    pub total: u64,
    pub bytes: Vec<u8>,
}
pub type Fetch = Box<dyn Fn(u64, u64) -> Option<Piece> + Send + Sync>;

type Part = Option<Arc<Vec<u8>>>;

/// A file on a server that is read where the player needs it.
pub struct File {
    fetch: Fetch,
    stop: Arc<AtomicBool>,
    total: u64,
    whole: Option<Vec<u8>>,
    /// `None` while on its way. And which came first.
    parts: Mutex<(HashMap<u64, Part>, VecDeque<u64>)>,
    here: Condvar,
}

impl File {
    /// Takes as long as the first part takes.
    pub fn open(fetch: Fetch, stop: Arc<AtomicBool>) -> Option<Arc<File>> {
        let p = fetch(0, PART - 1)?;
        if p.from != 0 || p.total == 0 {
            return None;
        }
        let whole = p.bytes.len() as u64 >= p.total;
        let f = File {
            fetch,
            stop,
            total: p.total,
            whole: None,
            parts: Mutex::default(),
            here: Condvar::new(),
        };
        if whole {
            return Some(Arc::new(File {
                whole: Some(p.bytes),
                ..f
            }));
        }
        lock(&f.parts).0.insert(0, Some(Arc::new(p.bytes)));
        Some(Arc::new(f))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Arc<File> {
        Arc::new(File {
            fetch: Box::new(|_, _| None),
            stop: Arc::default(),
            total: bytes.len() as u64,
            whole: Some(bytes),
            parts: Mutex::default(),
            here: Condvar::new(),
        })
    }

    fn load(&self, i: u64) -> Part {
        let (from, to) = (i * PART, ((i + 1) * PART).min(self.total) - 1);
        let mut got = None;
        for again in [false, true] {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if again {
                std::thread::sleep(Duration::from_millis(500));
            }
            let fits = |p: &Piece| p.from == from && p.bytes.len() as u64 == to - from + 1;
            got = (self.fetch)(from, to).filter(fits);
            if got.is_some() {
                break;
            }
        }
        let got = got.map(|p| Arc::new(p.bytes));
        let mut p = lock(&self.parts);
        match &got {
            Some(b) => {
                p.0.insert(i, Some(b.clone()));
                p.1.push_back(i);
                if p.1.len() > KEPT {
                    if let Some(old) = p.1.pop_front() {
                        p.0.remove(&old);
                    }
                }
            }
            None => {
                p.0.remove(&i);
            }
        }
        self.here.notify_all();
        got
    }

    fn part(self: &Arc<Self>, i: u64) -> Part {
        let mut p = lock(&self.parts);
        // The next one will be wanted soon.
        if (i + 1) * PART < self.total && !p.0.contains_key(&(i + 1)) {
            p.0.insert(i + 1, None);
            let f = self.clone();
            let ahead = std::thread::Builder::new()
                .name("media-ahead".into())
                .spawn(move || drop(f.load(i + 1)));
            if ahead.is_err() {
                p.0.remove(&(i + 1));
            }
        }
        loop {
            match p.0.get(&i) {
                Some(Some(b)) => return Some(b.clone()),
                Some(None) => p = self.here.wait(p).unwrap_or_else(|e| e.into_inner()),
                None => {
                    p.0.insert(i, None);
                    drop(p);
                    return self.load(i);
                }
            }
        }
    }

    /// Fills `to` as far as the file goes. `None` if it cannot be had.
    pub fn read(self: &Arc<Self>, at: u64, to: &mut [u8]) -> Option<usize> {
        let mut done = 0;
        while done < to.len() {
            let at = at + done as u64;
            if at >= self.total {
                break;
            }
            let part;
            let from: &[u8] = match &self.whole {
                Some(w) => w.get(at as usize..)?,
                None => {
                    part = self.part(at / PART)?;
                    part.get((at % PART) as usize..)?
                }
            };
            let n = from.len().min(to.len() - done);
            if n == 0 {
                return None;
            }
            to[done..done + n].copy_from_slice(&from[..n]);
            done += n;
        }
        Some(done)
    }
}

/// How a player is doing.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub time: f64,
    /// NaN while unknown.
    pub duration: f64,
    pub size: (u32, u32),
    /// As `readyState` of a media element.
    pub ready: u16,
    pub paused: bool,
    pub ended: bool,
    pub seeking: bool,
    pub sound: bool,
}

/// Numbers of events, as Media Foundation counts them.
pub mod on {
    pub const ERROR: u32 = 5;
    pub const METADATA: u32 = 10;
    /// A source for streaming is ready for its data.
    pub const OPEN: u32 = 9_000;
    /// Plus ten times the number of the buffer, and what happened.
    pub const BUFFER: u32 = 10_000;
    pub const DONE: u32 = 1;
    pub const BROKEN: u32 = 2;
}

pub type Hear = Arc<dyn Fn(u32) + Send + Sync>;
/// Takes a frame to the screen.
pub type Show = Box<dyn Fn(crate::layout::Picture) + Send>;

/// Films with a frame on its way to the screen: the next one waits for it.
static AWAY: Mutex<Vec<(u64, Instant)>> = Mutex::new(Vec::new());

/// The last frame of this film is on the screen.
pub fn shown(film: u64) {
    lock(&AWAY).retain(|a| a.0 != film);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_away(film: u64) -> bool {
    let late = Duration::from_secs(1);
    lock(&AWAY)
        .iter()
        .any(|a| a.0 == film && a.1.elapsed() < late)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn sent(film: u64) {
    shown(film);
    lock(&AWAY).push((film, Instant::now()));
}

#[cfg(not(windows))]
mod stub {
    use super::*;

    pub fn can_stream(_: &str) -> bool {
        false
    }

    /// There is none here.
    pub enum Player {}

    impl Player {
        pub fn file(_: &Arc<File>, _: &str, _: u64, _: Hear, _: Show) -> Option<Player> {
            None
        }
        pub fn stream(_: u64, _: Hear, _: Show) -> Option<Player> {
            None
        }
        pub fn info(&self) -> Info {
            match *self {}
        }
        pub fn play(&self) {}
        pub fn pause(&self) {}
        pub fn seek(&self, _: f64) {}
        pub fn sound(&self, _: bool, _: f64) {}
        pub fn rate(&self, _: f64) {}
        pub fn repeat(&self, _: bool) {}
        pub fn see(&self, _: bool) {}
        pub fn fit(&self, _: f32, _: f32) {}
        pub fn ranges(&self, _: Option<usize>) -> Vec<f64> {
            Vec::new()
        }
        pub fn add(&mut self, _: &str) -> Option<usize> {
            None
        }
        pub fn append(&self, _: usize, _: &[u8]) -> bool {
            false
        }
        pub fn buffer(&self, _: usize, _: &str, _: f64, _: f64) -> bool {
            false
        }
        pub fn length(&self, _: f64) {}
        pub fn end(&self, _: bool) {}
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod real;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_read_in_parts() {
        let all: Arc<Vec<u8>> = Arc::new((0..PART * 3 + 77).map(|i| (i % 251) as u8).collect());
        let (a, count) = (all.clone(), Arc::new(Mutex::new(0)));
        let c = count.clone();
        let fetch: Fetch = Box::new(move |from, to| {
            *lock(&c) += 1;
            Some(Piece {
                from,
                total: a.len() as u64,
                bytes: a[from as usize..=(to as usize).min(a.len() - 1)].to_vec(),
            })
        });
        let f = File::open(fetch, Arc::default()).expect("a file");
        for (at, n) in [
            (PART * 3, 200),
            (PART - 5, 10),
            (0, 3),
            (PART / 2, 2 * PART),
        ] {
            let mut b = vec![0; n as usize];
            let got = f.read(at, &mut b).expect("bytes");
            let end = (at + n).min(all.len() as u64);
            assert_eq!(got as u64, end - at);
            assert!(b[..got] == all[at as usize..end as usize]);
        }
        assert_eq!(f.read(all.len() as u64, &mut [0; 4]), Some(0));
        assert!(*lock(&count) <= 4, "every part once");
        // A server that fails in the middle does not hang the player.
        let once = Mutex::new(true);
        let fetch: Fetch = Box::new(move |_, _| {
            std::mem::take(&mut *lock(&once)).then(|| Piece {
                from: 0,
                total: PART * 2,
                bytes: vec![1; PART as usize],
            })
        });
        let f = File::open(fetch, Arc::default()).expect("a file");
        assert_eq!(f.read(PART, &mut [0; 4]), None);
    }
}
