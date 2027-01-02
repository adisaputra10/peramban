//! Large pictures stay packed, as they came from the server, until they are
//! near the screen, and are forgotten again when they are far from it. Only
//! for pages with a process of their own: the browser holds what is unpacked.

use super::*;

/// Pixels that are less than this are not worth the trouble.
const LARGE: u64 = 256 << 10;

type Size = (u32, u32);

#[derive(Default)]
pub(super) struct Near {
    /// What the browser has or will have, and for which size on the screen.
    out: HashMap<u64, Size>,
    /// For which scene and place that was worked out.
    last: Option<(usize, f32, f32)>,
}

#[derive(Default)]
pub(super) struct Packed {
    next: u64,
    all: HashMap<u64, Arc<Vec<u8>>>,
}

/// The picture without its pixels, if it is large.
pub(super) fn pack(bytes: Vec<u8>, to: &Mutex<Packed>) -> Result<Picture, Vec<u8>> {
    let size = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    let large = |s: &Size| u64::from(s.0) * u64::from(s.1) * 4 > LARGE && s.0.max(s.1) <= 16_000;
    let Some((w, h)) = size.filter(large) else {
        return Err(bytes);
    };
    let mut to = to.lock().unwrap_or_else(|e| e.into_inner());
    to.next += 1;
    let id = to.next;
    to.all.insert(id, Arc::new(bytes));
    Ok(Picture {
        w,
        h,
        size: (w, h),
        pixels: Vec::new(),
        id,
    })
}

/// Unpack pictures for as long as the page lives.
pub(super) fn unpack(work: &Work, rx: &Mutex<Receiver<(u64, Size)>>, tx: &Sender<Msg>) {
    loop {
        let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
        let Ok((id, want)) = next else { return };
        let packed = work.packed.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = packed.all.get(&id).cloned();
        drop(packed);
        let make = || small(picture(&bytes?)?, want);
        // A broken picture must not take the others with it.
        let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make));
        if let Some(mut p) = p.ok().flatten() {
            p.id = id;
            let done = Done::Unpacked(id, want, Arc::new(p));
            if tx.send(Msg::Done(Box::new(done))).is_err() {
                return;
            }
        }
    }
}

/// No more pixels than the screen can show.
fn small(p: Picture, want: Size) -> Option<Picture> {
    let k = (want.0 as f32 / p.size.0 as f32).max(want.1 as f32 / p.size.1 as f32);
    if k > 0.7 {
        return Some(p);
    }
    let to = |v: u32| ((v as f32 * k).ceil() as u32).max(1);
    let size = (to(p.size.0), to(p.size.1));
    let all = image::RgbaImage::from_raw(p.size.0, p.size.1, p.pixels)?;
    let pixels = image::imageops::thumbnail(&all, size.0, size.1).into_raw();
    Some(Picture { size, pixels, ..p })
}

impl Core {
    /// Once the page was drawn or moved: which pictures are wanted now.
    pub(super) fn update_near(&mut self) {
        if !self.work.o.lazy {
            return;
        }
        let Some(scene) = self.laid.as_ref().map(|l| l.scene.clone()) else {
            return;
        };
        let now = (
            Arc::as_ptr(&scene) as usize,
            self.scroll.1,
            self.view.height,
        );
        if self.near.last.replace(now) == Some(now) {
            return;
        }
        let (top, high) = (self.scroll.1, self.view.height);
        // How far they are from the screen, in heights of it.
        let mut all: HashMap<u64, (f32, Size)> = HashMap::new();
        for d in &scene.draws {
            let Shape::Image(p, one, ..) = &d.shape else {
                continue;
            };
            if p.id == 0 || !p.pixels.is_empty() {
                continue;
            }
            let (r, c) = (d.at, d.clip.unwrap_or(d.at));
            // In a row of pictures most are out of sight.
            let hidden = r.x > c.x + c.w + 300.0
                || r.x + r.w < c.x - 300.0
                || r.y > c.y + c.h + 300.0
                || r.y + r.h < c.y - 300.0;
            let far = match (hidden, d.fixed) {
                (true, _) => 2.0,
                (_, true) => 0.0,
                _ => (r.y - top - high).max(top - r.y - r.h).max(0.0) / high,
            };
            // Twice as sharp: for dense screens and some zoom.
            let size = [one.w, one.h].map(|v| (v * 2.0).clamp(1.0, 16_000.0) as u32);
            let e = all.entry(p.id).or_insert((far, (1, 1)));
            e.0 = e.0.min(far);
            e.1 = (e.1 .0.max(size[0]), e.1 .1.max(size[1]));
        }
        let tell = &self.tell;
        self.near.out.retain(|id, _| {
            let keep = all.get(id).is_some_and(|a| a.0 <= 3.0);
            if !keep {
                tell(Event::Picture(*id, None));
            }
            keep
        });
        let mut new: Vec<_> = all.into_iter().filter(|a| a.1 .0 <= 1.0).collect();
        new.sort_by(|a, b| a.1 .0.total_cmp(&b.1 .0));
        for (id, (_, want)) in new {
            let has = self.near.out.get(&id);
            let sharp = |h: &Size| h.0 * 4 >= want.0 * 3 || h.1 * 4 >= want.1 * 3;
            if !has.is_some_and(sharp) {
                self.near.out.insert(id, want);
                let _ = self.unpack.send((id, want));
            }
        }
    }

    /// A picture is ready, unless it is far away by now.
    pub(super) fn unpacked(&self, id: u64, size: Size, p: Arc<Picture>) {
        if self.near.out.get(&id) == Some(&size) {
            (self.tell)(Event::Picture(id, Some(p)));
        }
    }
}
