//! Turns placed boxes into a list of things to draw, in painting order.

use crate::dom::{Dom, Id};
use crate::font::Key;
use crate::layout::{text_font, Frag, FragKind, Picture, Pictures, Tree, What};
use crate::style::*;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn and(self, o: Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        Rect {
            x,
            y,
            w: ((self.x + self.w).min(o.x + o.w) - x).max(0.0),
            h: ((self.y + self.h).min(o.y + o.h) - y).max(0.0),
        }
    }

    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// Height of the buttons below a video.
pub const BAR: f32 = 40.0;

/// Where the buttons of a player are, from its left edge.
pub struct Grips {
    pub play: (f32, f32),
    pub clock: Option<f32>,
    pub track: (f32, f32),
    pub mute: (f32, f32),
    pub volume: Option<(f32, f32)>,
}

pub fn grips(w: f32) -> Grips {
    let volume = (w >= 260.0).then_some((w - 72.0, w - 14.0));
    let mute = volume.map_or((w - 40.0, w - 8.0), |v| (v.0 - 34.0, v.0 - 4.0));
    let clock = (w >= 340.0).then_some(44.0);
    let left = if clock.is_some() { 142.0 } else { 48.0 };
    Grips {
        play: (0.0, 42.0),
        clock,
        track: (left, (mute.0 - 10.0).max(left + 1.0)),
        mute,
        volume,
    }
}

pub enum Shape {
    /// A video or sound, by the number of its element. What it shows changes
    /// without the page being drawn anew, see `Painter::films`.
    Film(u64, Fit),
    Fill(Color),
    /// Angle in degrees and colour stops.
    Gradient(f32, Vec<(f32, Color)>),
    Border([f32; 4], [Color; 4]),
    /// The picture, where one copy of it goes, and whether it is repeated.
    Image(Arc<Picture>, Rect, bool, f32),
    Text {
        text: String,
        font: Key,
        size: f32,
        spacing: f32,
        color: Color,
        /// From the top of the rectangle.
        baseline: f32,
        underline: bool,
        strike: bool,
    },
}

pub struct Draw {
    pub at: Rect,
    pub radius: [f32; 4],
    pub clip: Option<Rect>,
    /// Stays in its place in the window while the page scrolls.
    pub fixed: bool,
    pub shape: Shape,
}

pub struct Link {
    pub at: Rect,
    pub to: String,
    pub fixed: bool,
}

/// A finished page, ready to be drawn at any scroll position.
#[derive(Default)]
pub struct Scene {
    pub url: String,
    pub title: String,
    pub width: f32,
    pub height: f32,
    pub background: [u8; 3],
    pub draws: Vec<Draw>,
    pub links: Vec<Link>,
    /// Every element in painting order: where it can be clicked.
    pub hits: Vec<(Rect, Id, bool)>,
    /// Where every element is, by node.
    pub places: HashMap<Id, (Rect, bool)>,
    /// Heights of the places `#name` refers to.
    pub anchors: HashMap<String, f32>,
}

impl Scene {
    /// The link at a place in the window, for a page scrolled to `scroll`.
    pub fn link_at(&self, x: f32, y: f32, scroll: (f32, f32)) -> Option<&str> {
        let on = |l: &&Link| match l.fixed {
            true => l.at.has(x, y),
            false => l.at.has(x + scroll.0, y + scroll.1),
        };
        self.links.iter().rev().find(on).map(|l| l.to.as_str())
    }

    /// The element at a place in the window.
    pub fn element_at(&self, x: f32, y: f32, scroll: (f32, f32)) -> Option<Id> {
        let on = |(r, _, fixed): &&(Rect, Id, bool)| match fixed {
            true => r.has(x, y),
            false => r.has(x + scroll.0, y + scroll.1),
        };
        self.hits.iter().rev().find(on).map(|h| h.1)
    }

    /// Every place where `text` is shown.
    pub fn find(&self, text: &str) -> Vec<Rect> {
        let want: Vec<char> = text.trim().to_lowercase().chars().collect();
        if want.is_empty() {
            return Vec::new();
        }
        // All text in one row, and which piece each letter came from.
        let (mut all, mut from): (Vec<char>, Vec<usize>) = (Vec::new(), Vec::new());
        for (i, d) in self.draws.iter().enumerate() {
            if let Shape::Text { text, .. } = &d.shape {
                // Lines of a paragraph are only joined by a space.
                for c in text.chars().chain([' ']) {
                    let c = if c.is_whitespace() { ' ' } else { c };
                    if c == ' ' && all.last().is_none_or(|l| *l == ' ') {
                        continue;
                    }
                    all.extend(c.to_lowercase().take(1));
                    from.push(i);
                }
            }
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i + want.len() <= all.len() {
            if all[i..i + want.len()] != want[..] {
                i += 1;
                continue;
            }
            // From the first letter to the last one in the same piece.
            let d = &self.draws[from[i]];
            if let Shape::Text {
                text,
                font,
                size,
                spacing,
                ..
            } = &d.shape
            {
                let first = (0..=i).rev().take_while(|j| from[*j] == from[i]).count() - 1;
                let n = (i..i + want.len())
                    .take_while(|j| from[*j] == from[i])
                    .count();
                let f = crate::font::TextFont::get(*font);
                let skip: String = text.chars().take(first).collect();
                let hit: String = text.chars().skip(first).take(n).collect();
                out.push(Rect {
                    x: d.at.x + f.width(&skip, *size, *spacing),
                    w: f.width(&hit, *size, *spacing),
                    ..d.at
                });
            }
            i += want.len();
        }
        out
    }
}

struct Walk<'a> {
    tree: &'a Tree,
    dom: &'a Dom,
    pictures: &'a Pictures,
    link: &'a dyn Fn(Id) -> Option<String>,
    out: Scene,
}

#[derive(Clone, Copy)]
struct At {
    x: f32,
    y: f32,
    clip: Option<Rect>,
    alpha: f32,
    fixed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Blocks,
    Floats,
    Inline,
}

struct Later<'a> {
    z: i32,
    frag: &'a Frag,
    at: At,
}

/// `link` gives the full address of an `<a>`.
pub fn build(
    root: &Frag,
    tree: &Tree,
    dom: &Dom,
    pictures: &Pictures,
    link: &dyn Fn(Id) -> Option<String>,
    view: (f32, f32),
) -> Scene {
    let mut w = Walk {
        tree,
        dom,
        pictures,
        link,
        out: Scene {
            width: view.0,
            height: root.h.max(view.1),
            background: [255; 3],
            ..Scene::default()
        },
    };
    // The background of <html>, or else of <body>, covers the whole window.
    let body = tree
        .boxes
        .iter()
        .find(|b| b.node.is_some_and(|n| dom.tag(n) == "body"));
    for s in [Some(&tree.boxes[tree.root].style), body.map(|b| &b.style)]
        .into_iter()
        .flatten()
    {
        if let Some(c) = s.background.filter(|c| c[3] > 0) {
            w.out.background = std::array::from_fn(|i| {
                let a = u32::from(c[3]);
                ((u32::from(c[i]) * a + 255 * (255 - a)) / 255) as u8
            });
            break;
        }
    }
    w.atomic(
        root,
        At {
            x: 0.0,
            y: 0.0,
            clip: None,
            alpha: 1.0,
            fixed: false,
        },
        0,
    );
    w.out
}

fn fade(c: Color, alpha: f32) -> Color {
    [c[0], c[1], c[2], (f32::from(c[3]) * alpha) as u8]
}

impl<'a> Walk<'a> {
    fn style(&self, f: &Frag) -> &'a Style {
        &self.tree.boxes[f.of].style
    }

    /// Where a fragment really is, given where its parent is.
    fn at(&self, f: &Frag, parent: At) -> At {
        let s = self.style(f);
        let (mut x, mut y) = (parent.x + f.x, parent.y + f.y);
        if s.position == Position::Relative && f.kind == FragKind::Box {
            let [t, r, b, l] = s.inset.map(|i| i.resolve(0.0));
            x += l.or(r.map(|r| -r)).unwrap_or(0.0);
            y += t.or(b.map(|b| -b)).unwrap_or(0.0);
        }
        if f.kind == FragKind::Box {
            x += s.translate[0].or_zero(f.w);
            y += s.translate[1].or_zero(f.h);
        }
        At {
            x,
            y,
            clip: parent.clip.filter(|_| s.position != Position::Fixed),
            alpha: parent.alpha,
            fixed: parent.fixed || s.position == Position::Fixed,
        }
    }

    /// Draw a box with everything in it before anything that comes later.
    fn atomic(&mut self, f: &'a Frag, mut at: At, depth: usize) {
        let s = self.style(f);
        at.alpha *= s.opacity;
        if depth > 500 {
            return;
        }
        let mut later = Vec::new();
        self.own(f, at);
        let inner = self.inside(f, at);
        self.walk(f, inner, Phase::Blocks, &mut later, depth);
        later.sort_by_key(|l| l.z);
        let split = later.partition_point(|l| l.z < 0);
        for l in &later[..split] {
            self.atomic(l.frag, l.at, depth + 1);
        }
        self.walk(f, inner, Phase::Floats, &mut Vec::new(), depth);
        self.walk(f, inner, Phase::Inline, &mut Vec::new(), depth);
        for l in &later[split..] {
            self.atomic(l.frag, l.at, depth + 1);
        }
    }

    fn inside(&self, f: &Frag, mut at: At) -> At {
        let s = self.style(f);
        let root = self.tree.boxes[f.of]
            .node
            .is_some_and(|n| matches!(self.dom.tag(n), "html" | "body"));
        if s.overflow_hidden && !root {
            let e: [f32; 4] = std::array::from_fn(|i| s.border_width(i));
            let r = Rect {
                x: at.x + e[3],
                y: at.y + e[0],
                w: f.w - e[1] - e[3],
                h: f.h - e[0] - e[2],
            };
            at.clip = Some(at.clip.map_or(r, |c| c.and(r)));
        }
        at
    }

    fn walk(
        &mut self,
        f: &'a Frag,
        at: At,
        phase: Phase,
        later: &mut Vec<Later<'a>>,
        depth: usize,
    ) {
        for k in &f.kids {
            let s = self.style(k);
            let to = self.at(k, at);
            let node = &self.tree.boxes[k.of];
            match &k.kind {
                FragKind::Later => {}
                FragKind::Text(_) | FragKind::Inline { .. } => {
                    if phase == Phase::Inline {
                        self.own(k, to);
                    }
                }
                FragKind::Box
                    if s.position != Position::Static
                        || s.opacity < 1.0
                        || s.z.is_some()
                        || s.translate != [Len::ZERO; 2] =>
                {
                    if phase == Phase::Blocks {
                        later.push(Later {
                            z: s.z.unwrap_or(0),
                            frag: k,
                            at: to,
                        });
                    }
                }
                FragKind::Box if s.float != Float::None => {
                    if phase == Phase::Floats {
                        self.atomic(k, to, depth + 1);
                    }
                }
                FragKind::Box => {
                    let whole = matches!(node.what, What::Replaced(_))
                        || matches!(
                            s.display,
                            Display::InlineBlock
                                | Display::InlineFlex
                                | Display::InlineGrid
                                | Display::InlineTable
                        );
                    if whole {
                        if phase == Phase::Inline {
                            self.atomic(k, to, depth + 1);
                        }
                        continue;
                    }
                    if phase == Phase::Blocks {
                        self.own(k, to);
                    }
                    let inner = self.inside(k, to);
                    self.walk(k, inner, phase, later, depth + 1);
                }
            }
        }
    }

    fn push(&mut self, r: Rect, radius: [f32; 4], at: At, shape: Shape) {
        if at.alpha < 0.01 {
            return;
        }
        self.out.draws.push(Draw {
            at: r,
            radius,
            clip: at.clip,
            fixed: at.fixed,
            shape,
        });
    }

    /// The box itself: background, border, text or picture.
    fn own(&mut self, f: &Frag, at: At) {
        let s = self.style(f);
        let b = &self.tree.boxes[f.of];
        let r = Rect {
            x: at.x,
            y: at.y,
            w: f.w,
            h: f.h,
        };
        if let Some(n) = b.node {
            for name in ["id", "name"] {
                if let Some(v) = self.dom.attr(n, name) {
                    if name == "id" || self.dom.tag(n) == "a" {
                        self.out.anchors.entry(v.to_string()).or_insert(at.y);
                    }
                }
            }
        }
        let shown = at.clip.map_or(r, |c| c.and(r));
        if let Some(n) = b.node {
            let all = self.out.places.entry(n).or_insert((r, at.fixed));
            let (x, y) = (all.0.x.min(r.x), all.0.y.min(r.y));
            all.0 = Rect {
                x,
                y,
                w: (all.0.x + all.0.w).max(r.x + r.w) - x,
                h: (all.0.y + all.0.h).max(r.y + r.h) - y,
            };
            if s.visible && s.clickable && shown.w > 0.0 && shown.h > 0.0 {
                self.out.hits.push((shown, n, at.fixed));
            }
        }
        if !s.visible || (shown.w <= 0.0 && shown.h <= 0.0) {
            return;
        }
        if !at.fixed && r.x + r.w > 0.0 && r.y + r.h > 0.0 && shown.w > 0.0 && shown.h > 0.0 {
            self.out.width = self.out.width.max((shown.x + shown.w).min(20_000.0));
            self.out.height = self.out.height.max((shown.y + shown.h).min(5e6));
        }
        if let Some(l) = b.link.and_then(|l| (self.link)(l)) {
            self.out.links.push(Link {
                at: shown,
                to: l,
                fixed: at.fixed,
            });
        }
        if let FragKind::Text(t) = &f.kind {
            // Text that only shows a gradient through it gets its first colour.
            let color = match s.color {
                [.., 0] if s.clip_text => return,
                c => fade(c, at.alpha),
            };
            if color[3] == 0 || s.mask.is_some() {
                return;
            }
            self.push(
                r,
                [0.0; 4],
                at,
                Shape::Text {
                    text: t.clone(),
                    font: (s.family, s.bold, s.italic),
                    size: s.size,
                    spacing: s.spacing,
                    color,
                    baseline: f
                        .baseline
                        .unwrap_or_else(|| text_font(s).metrics().0 * s.size),
                    underline: b.deco.0,
                    strike: b.deco.1,
                },
            );
            return;
        }
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let small = r.w.min(r.h);
        let mut radius = s.radius.map(|v| v.or_zero(small).max(0.0));
        // Corners never overlap.
        let most = [(0, 1, r.w), (2, 3, r.w), (0, 3, r.h), (1, 2, r.h)]
            .iter()
            .map(|(a, b, len)| len / (radius[*a] + radius[*b]).max(0.001))
            .fold(1.0, f32::min);
        radius = radius.map(|v| v * most);
        if let Some(u) = &s.mask {
            let c = match s.background {
                Some(c) if c[3] > 0 => fade(c, at.alpha),
                _ => return,
            };
            let Some(p) = self.pictures.get(u) else {
                return;
            };
            let mut p = Picture {
                id: 0,
                w: p.w,
                h: p.h,
                size: p.size,
                pixels: p.pixels.clone(),
            };
            for q in p.pixels.as_chunks_mut::<4>().0 {
                let a = (u32::from(q[3]) * u32::from(c[3]) / 255) as u8;
                *q = [c[0], c[1], c[2], a];
            }
            let (w, h) = fitted(Fit::Contain, (p.w as f32, p.h as f32), (r.w, r.h));
            let one = Rect {
                x: r.x + (r.w - w) / 2.0,
                y: r.y + (r.h - h) / 2.0,
                w,
                h,
            };
            self.push(r, radius, at, Shape::Image(Arc::new(p), one, false, 1.0));
            return;
        }
        if !s.clip_text {
            if let Some(c) = s.background.map(|c| fade(c, at.alpha)).filter(|c| c[3] > 0) {
                self.push(r, radius, at, Shape::Fill(c));
            }
            for i in s.images.iter().rev() {
                self.background(s, i, r, radius, at);
            }
        }
        if let What::Replaced(src) = &b.what {
            self.picture(f, s, src.as_deref(), r, radius, at);
        }
        let mut e: [f32; 4] = std::array::from_fn(|i| s.border_width(i));
        if let FragKind::Inline { first, last } = f.kind {
            if !first {
                e[3] = 0.0;
            }
            if !last {
                e[1] = 0.0;
            }
        }
        if e.iter().any(|e| *e > 0.0) {
            let c = s.border_color.map(|c| fade(c.unwrap_or(s.color), at.alpha));
            self.push(r, radius, at, Shape::Border(e, c));
        }
    }

    fn background(&mut self, s: &Style, i: &Paint, r: Rect, radius: [f32; 4], at: At) {
        let p = match i {
            Paint::Linear(angle, stops) => {
                let stops = stops
                    .iter()
                    .map(|(p, c)| (*p, fade(*c, at.alpha)))
                    .collect();
                self.push(r, radius, at, Shape::Gradient(*angle, stops));
                return;
            }
            Paint::Url(u) => match self.pictures.get(u) {
                Some(p) => p.clone(),
                None => return,
            },
        };
        let (pw, ph) = (p.w as f32, p.h as f32);
        if pw <= 0.0 || ph <= 0.0 {
            return;
        }
        let (w, h) = match s.bg_size {
            Err(fit) => fitted(fit, (pw, ph), (r.w, r.h)),
            Ok([w, h]) => match (w.resolve(r.w), h.resolve(r.h)) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w * ph / pw),
                (None, Some(h)) => (h * pw / ph, h),
                _ => (pw, ph),
            },
        };
        if w < 0.5 || h < 0.5 {
            return;
        }
        let one = Rect {
            x: r.x + s.bg_pos[0].or_zero(r.w - w),
            y: r.y + s.bg_pos[1].or_zero(r.h - h),
            w,
            h,
        };
        self.push(r, radius, at, Shape::Image(p, one, s.bg_repeat, at.alpha));
    }

    fn picture(
        &mut self,
        f: &Frag,
        s: &Style,
        src: Option<&str>,
        r: Rect,
        radius: [f32; 4],
        at: At,
    ) {
        let node = self.tree.boxes[f.of].node;
        let tag = node.map_or("", |n| self.dom.tag(n));
        let film = matches!(tag, "video" | "audio");
        // The size of a film is known by a picture without contents.
        let p = src
            .filter(|s| !s.starts_with("film:"))
            .and_then(|s| self.pictures.get(s))
            .cloned();
        let e: [f32; 4] =
            std::array::from_fn(|i| s.border_width(i) + s.padding[i].or_zero(r.w).max(0.0));
        let inner = Rect {
            x: r.x + e[3],
            y: r.y + e[0],
            w: (r.w - e[1] - e[3]).max(0.0),
            h: (r.h - e[0] - e[2]).max(0.0),
        };
        if let Some(n) = node.filter(|_| film) {
            if let Some(p) = p {
                self.fitted(p, s, inner, radius, at);
            }
            self.push(inner, radius, at, Shape::Film(n as u64, s.object_fit));
            return;
        }
        let Some(p) = p else {
            if matches!(tag, "iframe" | "embed") {
                // Not supported; show that something belongs here.
                let c = fade([128, 128, 128, 40], at.alpha);
                self.push(r, radius, at, Shape::Fill(c));
            }
            return;
        };
        self.fitted(p, s, inner, radius, at);
    }

    fn fitted(&mut self, p: Arc<Picture>, s: &Style, inner: Rect, radius: [f32; 4], at: At) {
        if inner.w < 0.5 || inner.h < 0.5 {
            return;
        }
        let (w, h) = fitted(s.object_fit, (p.w as f32, p.h as f32), (inner.w, inner.h));
        let one = Rect {
            x: inner.x + (inner.w - w) / 2.0,
            y: inner.y + (inner.h - h) / 2.0,
            w,
            h,
        };
        self.push(inner, radius, at, Shape::Image(p, one, false, at.alpha));
    }
}

pub(crate) fn fitted(fit: Fit, (pw, ph): (f32, f32), (w, h): (f32, f32)) -> (f32, f32) {
    let k = match fit {
        Fit::Fill => return (w, h),
        Fit::None => 1.0,
        Fit::Contain => (w / pw).min(h / ph),
        Fit::Cover => (w / pw).max(h / ph),
    };
    (pw * k, ph * k)
}
