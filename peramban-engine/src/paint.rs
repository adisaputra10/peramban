//! Draws a [`Scene`] into memory, pixel by pixel.

use crate::font::{self, Face, TextFont};
use crate::layout::Picture;
use crate::scene::{self, Draw, Rect, Scene, Shape};
use crate::style::{Color, Family, Fit};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// A part of a page, drawn as 0x00RRGGBB from the top left.
pub struct Target<'a> {
    pub pixels: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

type GlyphKey = (usize, char, u32, u8);

/// The buttons of a player and what they show. Times are in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub time: f32,
    /// 0 while unknown.
    pub duration: f32,
    pub volume: f32,
    pub paused: bool,
    pub muted: bool,
}

/// What a video shows right now.
#[derive(Default)]
pub struct Film {
    pub frame: Option<Arc<Picture>>,
    pub bar: Option<Bar>,
}

/// Draws pages and remembers letters and resized images between frames.
#[derive(Default)]
pub struct Painter {
    glyphs: HashMap<GlyphKey, Option<Rc<font::Shape>>>,
    /// Resized, by number or address and size.
    images: HashMap<(u64, u32, u32), Rc<Vec<u8>>>,
    image_bytes: usize,
    /// By the number of their element.
    pub films: HashMap<u64, Film>,
    /// Large pictures that are there for now, by number.
    pictures: HashMap<u64, Arc<Picture>>,
}

/// Edges in whole pixels.
#[derive(Clone, Copy)]
struct Px {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Px {
    fn and(self, o: Px) -> Px {
        Px {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }
}

fn blend(to: &mut u32, c: Color, cover: u32) {
    let a = u32::from(c[3]) * cover / 255;
    if a == 0 {
        return;
    }
    if a == 255 {
        *to = u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2]);
        return;
    }
    let mix = |shift: u32, v: u8| {
        let old = (*to >> shift) & 255;
        ((u32::from(v) * a + old * (255 - a) + 127) / 255) << shift
    };
    *to = mix(16, c[0]) | mix(8, c[1]) | mix(0, c[2]);
}

/// How much of the pixel is inside a rectangle with round corners, 0 to 255.
fn inside(r: Px, radius: &[f32; 4], x: i32, y: i32) -> u32 {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
    let corner = |rad: f32, cx: f32, cy: f32| {
        let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
        ((rad - d + 0.5).clamp(0.0, 1.0) * 255.0) as u32
    };
    let [a, b, c, d] = *radius;
    if px < x0 + a && py < y0 + a {
        corner(a, x0 + a, y0 + a)
    } else if px > x1 - b && py < y0 + b {
        corner(b, x1 - b, y0 + b)
    } else if px > x1 - c && py > y1 - c {
        corner(c, x1 - c, y1 - c)
    } else if px < x0 + d && py > y1 - d {
        corner(d, x0 + d, y1 - d)
    } else {
        255
    }
}

impl Painter {
    /// Draw the part of the page that starts at `scroll`, enlarged by `scale`.
    pub fn paint(&mut self, scene: &Scene, t: &mut Target, scroll: (f32, f32), scale: f32) {
        let all = [0, 0, t.w as i32, t.h as i32];
        self.paint_part(scene, t, scroll, scale, all);
    }

    /// The same, but only inside of `part`: left, top, right and bottom.
    pub fn paint_part(
        &mut self,
        scene: &Scene,
        t: &mut Target,
        scroll: (f32, f32),
        scale: f32,
        part: [i32; 4],
    ) {
        let all = Px {
            x0: part[0].max(0),
            y0: part[1].max(0),
            x1: part[2].min(t.w as i32),
            y1: part[3].min(t.h as i32),
        };
        if all.x0 >= all.x1 {
            return;
        }
        let [r, g, b] = scene.background.map(u32::from);
        for y in all.y0..all.y1 {
            let at = y as usize * t.w;
            t.pixels[at + all.x0 as usize..at + all.x1 as usize].fill(r << 16 | g << 8 | b);
        }
        let moved = scroll;
        let px = |r: &Rect, scroll: (f32, f32)| Px {
            x0: ((r.x - scroll.0) * scale).round().clamp(-1e6, 1e6) as i32,
            y0: ((r.y - scroll.1) * scale).round().clamp(-1e6, 1e6) as i32,
            x1: ((r.x + r.w - scroll.0) * scale).round().clamp(-1e6, 1e6) as i32,
            y1: ((r.y + r.h - scroll.1) * scale).round().clamp(-1e6, 1e6) as i32,
        };
        for d in &scene.draws {
            let scroll = if d.fixed { (0.0, 0.0) } else { moved };
            // Tall letters reach out of their line.
            let slack = if matches!(d.shape, Shape::Text { .. }) {
                d.at.h
            } else {
                1.0
            };
            if (d.at.y - slack - scroll.1) * scale > all.y1 as f32
                || (d.at.y + d.at.h + slack - scroll.1) * scale < all.y0 as f32
            {
                continue;
            }
            let clip = d.clip.as_ref().map_or(all, |c| px(c, scroll).and(all));
            if clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
                continue;
            }
            self.draw(d, t, px(&d.at, scroll), clip, scroll, scale);
        }
    }

    fn draw(
        &mut self,
        d: &Draw,
        t: &mut Target,
        mut r: Px,
        clip: Px,
        scroll: (f32, f32),
        scale: f32,
    ) {
        let radius = d.radius.map(|v| v * scale);
        match &d.shape {
            Shape::Fill(c) => {
                // Thin lines stay visible.
                r.x1 = r.x1.max(r.x0 + 1);
                r.y1 = r.y1.max(r.y0 + 1);
                fill(t, r, &radius, clip, |_, _| *c);
            }
            Shape::Gradient(angle, stops) => gradient(t, r, &radius, clip, *angle, stops),
            Shape::Border(w, c) => {
                let w = w.map(|w| {
                    if w > 0.0 {
                        ((w * scale).round() as i32).max(1)
                    } else {
                        0
                    }
                });
                border(t, r, &radius, clip, w, c);
            }
            Shape::Image(p, one, repeat, alpha) => {
                // Large ones may still be on their way.
                let p = match self.pictures.get(&p.id) {
                    Some(p) => &p.clone(),
                    None if p.pixels.is_empty() => return,
                    None => p,
                };
                let (w, h) = (
                    ((one.w * scale).round() as u32).max(1),
                    ((one.h * scale).round() as u32).max(1),
                );
                let x = ((one.x - scroll.0) * scale).round() as i32;
                let y = ((one.y - scroll.1) * scale).round() as i32;
                self.image(t, r, &radius, clip, p, (x, y, w, h), *repeat, *alpha);
            }
            Shape::Film(n, fit) => {
                let Some(film) = self.films.get(n) else {
                    return;
                };
                let (frame, bar) = (film.frame.clone(), film.bar);
                if let Some(p) = &frame {
                    film_frame(t, r, &radius, clip, p, *fit);
                }
                if let Some(b) = &bar {
                    for (x, scroll) in buttons(b, &d.at, frame.is_some(), scroll, scale) {
                        self.draw(&x, t, scroll, clip, (0.0, 0.0), 1.0);
                    }
                }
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
                let f = TextFont::get(*font);
                let size = size * scale;
                let base = ((d.at.y + baseline - scroll.1) * scale).round();
                let from = (d.at.x - scroll.0) * scale;
                let mut x = from;
                for c in text.chars() {
                    let (face, w) = f.find(c);
                    if let Some(face) = face {
                        if x < clip.x1 as f32 && x + 2.0 * size > clip.x0 as f32 {
                            self.glyph(t, clip, &face, c, size, x, base as i32, *color);
                        }
                    }
                    if w > 0.0 {
                        x += w * size + spacing * scale;
                    }
                }
                let thick = ((size / 15.0).round() as i32).max(1);
                let mut line = |y: f32| {
                    let y = y.round() as i32;
                    let r = Px {
                        x0: from.round() as i32,
                        y0: y,
                        x1: x.round() as i32,
                        y1: y + thick,
                    };
                    fill(t, r, &[0.0; 4], clip, |_, _| *color);
                };
                if *underline {
                    line(base + size * 0.12);
                }
                if *strike {
                    line(base - size * 0.28);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn glyph(
        &mut self,
        t: &mut Target,
        clip: Px,
        face: &Arc<Face>,
        c: char,
        size: f32,
        x: f32,
        base: i32,
        color: Color,
    ) {
        let sub = ((x - x.floor()) * 4.0) as u8 & 3;
        if self.glyphs.len() > 20_000 {
            self.glyphs.clear();
        }
        let key = (Arc::as_ptr(face) as usize, c, size.to_bits(), sub);
        let Some(s) = self
            .glyphs
            .entry(key)
            .or_insert_with(|| face.draw(c, size, sub).map(Rc::new))
            .clone()
        else {
            return;
        };
        let (gx, gy) = (x.floor() as i32 + s.x, base + s.y);
        for (row, line) in s.cover.chunks(s.w.max(1)).enumerate() {
            let y = gy + row as i32;
            if y < clip.y0 || y >= clip.y1 {
                continue;
            }
            for (col, v) in line.iter().enumerate() {
                let x = gx + col as i32;
                if *v > 0 && x >= clip.x0 && x < clip.x1 {
                    blend(
                        &mut t.pixels[y as usize * t.w + x as usize],
                        color,
                        u32::from(*v),
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn image(
        &mut self,
        t: &mut Target,
        r: Px,
        radius: &[f32; 4],
        clip: Px,
        p: &Arc<Picture>,
        (x, y, w, h): (i32, i32, u32, u32),
        repeat: bool,
        alpha: f32,
    ) {
        let (pw, ph) = p.size;
        // Huge copies are sampled directly instead of being kept in memory.
        let (data, dw, dh) = if (w, h) == (pw, ph) || u64::from(w) * u64::from(h) > 6_000_000 {
            (None, pw, ph)
        } else {
            (Some(self.resized(p, w, h)), w, h)
        };
        let data: &[u8] = data.as_deref().map_or(&p.pixels, |d| d);
        let a = (alpha * 255.0) as u32;
        let one = Px {
            x0: x,
            y0: y,
            x1: x.saturating_add(w as i32),
            y1: y.saturating_add(h as i32),
        };
        let area = if repeat { r } else { r.and(one) };
        fill_covered(t, area, clip, |px, py| {
            let sx = (px - x).rem_euclid(w as i32) as u64 * u64::from(dw) / u64::from(w);
            let sy = (py - y).rem_euclid(h as i32) as u64 * u64::from(dh) / u64::from(h);
            let i = ((sy * u64::from(dw) + sx) * 4) as usize;
            let c = data
                .get(i..i + 4)
                .map_or([0; 4], |c| [c[0], c[1], c[2], c[3]]);
            (c, inside(r, radius, px, py) * a / 255)
        });
    }

    fn resized(&mut self, p: &Arc<Picture>, w: u32, h: u32) -> Rc<Vec<u8>> {
        let key = (name(p), w, h);
        if let Some(d) = self.images.get(&key) {
            return d.clone();
        }
        if self.image_bytes > 96 << 20 {
            self.forget_images();
        }
        let src = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(
            p.size.0,
            p.size.1,
            &p.pixels[..],
        );
        let out = match src {
            Some(src) if w * 2 <= p.size.0 && h * 2 <= p.size.1 => {
                image::imageops::thumbnail(&src, w, h).into_raw()
            }
            Some(src) => image::imageops::resize(&src, w, h, image::imageops::FilterType::Triangle)
                .into_raw(),
            None => vec![0; (w * h * 4) as usize],
        };
        let out = Rc::new(out);
        self.image_bytes += out.len();
        self.images.insert(key, out.clone());
        out
    }

    /// A large picture has come, or is not needed for now.
    pub fn set_picture(&mut self, n: u64, p: Option<Arc<Picture>>) {
        let bytes = &mut self.image_bytes;
        self.images.retain(|k, d| {
            if k.0 == n {
                *bytes -= d.len();
            }
            k.0 != n
        });
        match p {
            Some(p) => self.pictures.insert(n, p),
            None => self.pictures.remove(&n),
        };
    }

    /// Call when another page is loaded.
    pub fn forget_page(&mut self) {
        self.forget_images();
        self.films.clear();
        self.pictures.clear();
    }

    /// After something went wrong: start again, but with the same pictures.
    pub fn restart(&mut self) {
        *self = Painter {
            films: std::mem::take(&mut self.films),
            pictures: std::mem::take(&mut self.pictures),
            ..Painter::default()
        };
    }

    /// Call when another page is shown: images are told apart by address.
    pub fn forget_images(&mut self) {
        self.images.clear();
        self.image_bytes = 0;
    }
}

/// Tells pictures apart. Addresses are larger than any number the page gives.
fn name(p: &Arc<Picture>) -> u64 {
    match p.id {
        0 => Arc::as_ptr(p) as u64,
        n => n,
    }
}

/// A frame of a video, smoothly enlarged or reduced.
fn film_frame(t: &mut Target, r: Px, radius: &[f32; 4], clip: Px, p: &Picture, fit: Fit) {
    let (rw, rh) = ((r.x1 - r.x0) as f32, (r.y1 - r.y0) as f32);
    let (sw, sh) = (p.size.0 as usize, p.size.1 as usize);
    if p.pixels.len() != sw * sh * 4 || rw < 1.0 || rh < 1.0 || p.w == 0 || p.h == 0 {
        return;
    }
    let (w, h) = scene::fitted(fit, (p.w as f32, p.h as f32), (rw, rh));
    let (w, h) = (w.round().max(1.0) as i64, h.round().max(1.0) as i64);
    let x0 = i64::from(r.x0) + (rw as i64 - w) / 2;
    let y0 = i64::from(r.y0) + (rh as i64 - h) / 2;
    // Places in the frame, in 256ths of its pixels.
    let place = |at: i64, of: i64, size: usize| {
        let v = ((at * 2 + 1) * size as i64 * 128 / of - 128).clamp(0, (size as i64 - 1) * 256);
        let i = (v >> 8) as usize;
        (i, (i + 1).min(size - 1), (v & 255) as u32)
    };
    let exact = (w, h) == (sw as i64, sh as i64);
    let area = r.and(clip);
    let columns: Vec<_> = (area.x0..area.x1)
        .map(|x| {
            let at = i64::from(x) - x0;
            (0..w).contains(&at).then(|| place(at, w, sw))
        })
        .collect();
    for y in area.y0..area.y1 {
        let at = i64::from(y) - y0;
        let row = (0..h).contains(&at).then(|| place(at, h, sh));
        for (x, column) in (area.x0..area.x1).zip(&columns) {
            let to = &mut t.pixels[y as usize * t.w + x as usize];
            let cover = inside(r, radius, x, y);
            let (Some((a, b, v)), Some((l, m, u))) = (row, *column) else {
                if fit == Fit::Contain {
                    blend(to, [0, 0, 0, 255], cover);
                }
                continue;
            };
            let px = |x: usize, y: usize| {
                let i = (y * sw + x) * 4;
                [p.pixels[i], p.pixels[i + 1], p.pixels[i + 2]].map(u32::from)
            };
            let c = if exact {
                px(l, a)
            } else {
                let (c00, c10, c01, c11) = (px(l, a), px(m, a), px(l, b), px(m, b));
                std::array::from_fn(|i| {
                    let top = c00[i] * (256 - u) + c10[i] * u;
                    let low = c01[i] * (256 - u) + c11[i] * u;
                    (top * (256 - v) + low * v) >> 16
                })
            };
            if cover == 255 {
                *to = c[0] << 16 | c[1] << 8 | c[2];
            } else {
                blend(to, [c[0] as u8, c[1] as u8, c[2] as u8, 255], cover);
            }
        }
    }
}

/// Minutes and seconds.
fn clock(t: f32) -> String {
    let t = t.max(0.0) as u32;
    match t / 3600 {
        0 => format!("{}:{:02}", t / 60, t % 60),
        h => format!("{h}:{:02}:{:02}", t / 60 % 60, t % 60),
    }
}

/// What the buttons look like, in pixels of the window, each with its place.
fn buttons(b: &Bar, r: &Rect, film: bool, scroll: (f32, f32), k: f32) -> Vec<(Draw, Px)> {
    let sound = r.h <= scene::BAR + 20.0;
    let g = scene::grips(r.w);
    let top = if sound {
        (r.h - scene::BAR) / 2.0
    } else {
        r.h - scene::BAR
    };
    let middle = top + scene::BAR / 2.0;
    let mut out = Vec::new();
    let mut add = |x: f32, y: f32, w: f32, h: f32, round: f32, shape: Shape| {
        let at = Rect {
            x: (r.x + x - scroll.0) * k,
            y: (r.y + y - scroll.1) * k,
            w: w * k,
            h: h * k,
        };
        let px = Px {
            x0: at.x.round() as i32,
            y0: at.y.round() as i32,
            x1: (at.x + at.w).round() as i32,
            y1: (at.y + at.h).round() as i32,
        };
        let d = Draw {
            at,
            radius: [round * k; 4],
            clip: None,
            fixed: false,
            shape,
        };
        out.push((d, px));
    };
    let white = [255, 255, 255, 255];
    if sound {
        add(
            0.0,
            0.0,
            r.w,
            r.h,
            r.h / 2.0,
            Shape::Fill([40, 42, 46, 255]),
        );
    } else {
        let dark = Shape::Gradient(180.0, vec![(0.0, [0, 0, 0, 0]), (1.0, [0, 0, 0, 190])]);
        add(0.0, top - 16.0, r.w, scene::BAR + 16.0, 0.0, dark);
    }
    let line = 1.0 / k;
    // A triangle of thin lines.
    let triangle = |add: &mut dyn FnMut(f32, f32, f32, f32, f32, Shape), x: f32, y: f32, s: f32| {
        let n = (s * k).round().max(4.0) as i32;
        for i in 0..n {
            let at = (i as f32 + 0.5) / n as f32;
            let w = (1.0 - (at * 2.0 - 1.0).abs()) * s * 0.87;
            add(
                x,
                y - s / 2.0 + i as f32 * line,
                w,
                line,
                0.0,
                Shape::Fill(white),
            );
        }
    };
    if b.paused {
        triangle(&mut add, 16.0, middle, 15.0);
        if !sound && r.h > 130.0 && (!film || b.time < 0.1) {
            let (x, y) = (r.w / 2.0, (r.h - scene::BAR) / 2.0);
            add(
                x - 30.0,
                y - 30.0,
                60.0,
                60.0,
                30.0,
                Shape::Fill([0, 0, 0, 150]),
            );
            triangle(&mut add, x - 9.0, y, 25.0);
        }
    } else {
        add(16.0, middle - 7.0, 4.5, 14.0, 0.0, Shape::Fill(white));
        add(24.0, middle - 7.0, 4.5, 14.0, 0.0, Shape::Fill(white));
    }
    if let Some(x) = g.clock {
        let text = match b.duration {
            d if d > 0.0 => format!("{} / {}", clock(b.time), clock(d)),
            _ => clock(b.time),
        };
        let text = Shape::Text {
            text,
            font: (Family::Ui, false, false),
            size: 12.5 * k,
            spacing: 0.0,
            color: white,
            baseline: 12.5 * k,
            underline: false,
            strike: false,
        };
        add(x, middle - 8.0, 96.0, 16.0, 0.0, text);
    }
    let mut slider = |(x0, x1): (f32, f32), at: f32| {
        let w = (x1 - x0) * at.clamp(0.0, 1.0);
        add(
            x0,
            middle - 2.0,
            x1 - x0,
            4.0,
            2.0,
            Shape::Fill([255, 255, 255, 90]),
        );
        add(x0, middle - 2.0, w, 4.0, 2.0, Shape::Fill(white));
        add(
            x0 + w - 6.0,
            middle - 6.0,
            12.0,
            12.0,
            6.0,
            Shape::Fill(white),
        );
    };
    slider(
        g.track,
        if b.duration > 0.0 {
            b.time / b.duration
        } else {
            0.0
        },
    );
    if let Some(v) = g.volume {
        slider(v, if b.muted { 0.0 } else { b.volume });
    }
    // A loudspeaker, with waves or crossed out.
    let x = g.mute.0 + 6.0;
    add(x, middle - 3.0, 4.0, 6.0, 0.0, Shape::Fill(white));
    let n = (7.0 * k).round().max(3.0) as i32;
    for i in 0..n {
        let h = 6.0 + 9.0 * i as f32 / n as f32;
        add(
            x + 4.0 + i as f32 * line,
            middle - h / 2.0,
            line,
            h,
            0.0,
            Shape::Fill(white),
        );
    }
    if b.muted || b.volume <= 0.0 {
        let n = (9.0 * k).round().max(4.0) as i32;
        for i in 0..n {
            let at = i as f32 * line;
            for y in [middle - 4.5 + at, middle + 4.5 - at] {
                add(x + 13.0 + at, y - 0.75, 1.5, 1.5, 0.0, Shape::Fill(white));
            }
        }
    } else {
        add(x + 13.5, middle - 3.5, 1.6, 7.0, 0.8, Shape::Fill(white));
        add(x + 17.0, middle - 6.0, 1.6, 12.0, 0.8, Shape::Fill(white));
    }
    out
}

fn fill_covered(t: &mut Target, r: Px, clip: Px, mut color: impl FnMut(i32, i32) -> (Color, u32)) {
    let r = r.and(clip);
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            let (c, cover) = color(x, y);
            blend(&mut t.pixels[y as usize * t.w + x as usize], c, cover);
        }
    }
}

fn fill(t: &mut Target, r: Px, radius: &[f32; 4], clip: Px, color: impl Fn(i32, i32) -> Color) {
    if radius.iter().all(|r| *r < 0.5) {
        fill_covered(t, r, clip, |x, y| (color(x, y), 255));
    } else {
        fill_covered(t, r, clip, |x, y| (color(x, y), inside(r, radius, x, y)));
    }
}

fn gradient(
    t: &mut Target,
    r: Px,
    radius: &[f32; 4],
    clip: Px,
    angle: f32,
    stops: &[(f32, Color)],
) {
    let (w, h) = ((r.x1 - r.x0) as f32, (r.y1 - r.y0) as f32);
    let (sin, cos) = angle.to_radians().sin_cos();
    let len = (w * sin.abs() + h * cos.abs()).max(0.001);
    fill(t, r, radius, clip, |x, y| {
        let (dx, dy) = (
            (x - r.x0) as f32 + 0.5 - w / 2.0,
            (y - r.y0) as f32 + 0.5 - h / 2.0,
        );
        let p = (dx * sin - dy * cos) / len + 0.5;
        let after = stops.partition_point(|s| s.0 <= p);
        match (after.checked_sub(1).map(|i| stops[i]), stops.get(after)) {
            (Some(a), Some(b)) => {
                let k = (p - a.0) / (b.0 - a.0).max(1e-6);
                std::array::from_fn(|i| {
                    (f32::from(a.1[i]) + (f32::from(b.1[i]) - f32::from(a.1[i])) * k) as u8
                })
            }
            (Some(a), None) => a.1,
            (None, Some(b)) => b.1,
            _ => [0; 4],
        }
    });
}

fn border(t: &mut Target, r: Px, radius: &[f32; 4], clip: Px, w: [i32; 4], c: &[Color; 4]) {
    let hole = Px {
        x0: r.x0 + w[3],
        y0: r.y0 + w[0],
        x1: r.x1 - w[1],
        y1: r.y1 - w[2],
    };
    if radius.iter().any(|r| *r >= 0.5) {
        let most = *w.iter().max().unwrap_or(&0) as f32;
        let inner = radius.map(|r| (r - most).max(0.0));
        let side = (0..4).find(|i| w[*i] > 0).unwrap_or(0);
        let edge = |x: i32, y: i32| {
            let out = inside(r, radius, x, y);
            if x >= hole.x0 && x < hole.x1 && y >= hole.y0 && y < hole.y1 {
                out * (255 - inside(hole, &inner, x, y)) / 255
            } else {
                out
            }
        };
        fill_covered(t, r, clip, |x, y| (c[side], edge(x, y)));
        return;
    }
    for (i, side) in [
        Px {
            y1: r.y0 + w[0],
            ..r
        },
        Px { x0: hole.x1, ..r },
        Px { y0: hole.y1, ..r },
        Px { x1: hole.x0, ..r },
    ]
    .into_iter()
    .enumerate()
    {
        if w[i] > 0 {
            // Corners belong to the top and bottom edges.
            let side = if i % 2 == 1 {
                Px {
                    y0: hole.y0,
                    y1: hole.y1,
                    ..side
                }
            } else {
                side
            };
            fill_covered(t, side, clip, |_, _| (c[i], 255));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_only_inside_the_target_and_clip() {
        let at = |x, y, w, h| Rect { x, y, w, h };
        let scene = Scene {
            background: [0, 0, 0],
            draws: vec![
                Draw {
                    at: at(-50.0, -50.0, 1000.0, 1000.0),
                    radius: [0.0; 4],
                    clip: Some(at(2.0, 2.0, 4.0, 4.0)),
                    fixed: false,
                    shape: Shape::Fill([255, 0, 0, 255]),
                },
                Draw {
                    at: at(8.0, 8.0, 400.0, 400.0),
                    radius: [0.0; 4],
                    clip: None,
                    fixed: false,
                    shape: Shape::Border([1.0; 4], [[0, 0, 255, 255]; 4]),
                },
            ],
            ..Scene::default()
        };
        let mut px = vec![1; 100];
        let mut t = Target {
            pixels: &mut px,
            w: 10,
            h: 10,
        };
        Painter::default().paint(&scene, &mut t, (0.0, 0.0), 1.0);
        assert_eq!(px.iter().filter(|p| **p == 0xff0000).count(), 16);
        assert_eq!(px[88], 0xff);
        assert_eq!(px[99], 0);
    }
}
