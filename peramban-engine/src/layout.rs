//! Places every box: normal flow, floats, inline text, tables, flexbox, grid
//! and absolute positions. All sizes are in CSS pixels.

use crate::dom::{Dom, Id, Kind};
use crate::font::TextFont;
use crate::scene;
use crate::style::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// A decoded image.
pub struct Picture {
    /// The size it wants to be shown at.
    pub w: u32,
    pub h: u32,
    /// The size of `pixels`: very large images are kept smaller.
    pub size: (u32, u32),
    /// Red, green, blue, opacity. Empty if the browser's process has them.
    pub pixels: Vec<u8>,
    /// Its number in the browser's process, or 0.
    pub id: u64,
}

pub type Pictures = HashMap<String, Arc<Picture>>;

#[derive(Debug)]
pub enum What {
    Block,
    Inline,
    Text(String),
    Break,
    /// Something with its own size: an image, or the space for a video.
    Replaced(Option<String>),
}

pub struct BoxNode {
    pub style: Rc<Style>,
    pub node: Option<Id>,
    /// The `<a href>` around it.
    pub link: Option<Id>,
    /// Underlined, struck through.
    pub deco: (bool, bool),
    pub what: What,
    pub kids: Vec<usize>,
    pub marker: Option<String>,
    /// The content goes in the middle of the height, as in buttons.
    centred: bool,
    natural: (Option<f32>, Option<f32>),
    /// Its height does not go with its width: the buttons of a sound.
    flat: bool,
    minmax: Cell<Option<(f32, f32)>>,
}

/// A placed box. Its position is relative to the box around it.
#[derive(Debug)]
pub struct Frag {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub of: usize,
    pub kind: FragKind,
    pub kids: Vec<Frag>,
    /// Where text sits on the line, from the top.
    pub baseline: Option<f32>,
    /// The bottom margin that is left to apply, after collapsing.
    bottom: f32,
}

#[derive(Debug, PartialEq)]
pub enum FragKind {
    Box,
    /// Part of an inline box on one line: no left or right edge.
    Inline {
        first: bool,
        last: bool,
    },
    Text(String),
    /// Stands where an absolutely positioned box would have been.
    Later,
}

pub struct Tree {
    pub boxes: Vec<BoxNode>,
    pub root: usize,
}

// ----------------------------------------------------------------- box tree

struct Build<'a> {
    dom: &'a Dom,
    styles: &'a Styles,
    pictures: &'a Pictures,
    /// The picture of an element, if it has one.
    source: &'a dyn Fn(Id) -> Option<String>,
    boxes: Vec<BoxNode>,
}

pub fn build(
    dom: &Dom,
    styles: &Styles,
    pictures: &Pictures,
    source: &dyn Fn(Id) -> Option<String>,
) -> Option<Tree> {
    let mut b = Build {
        dom,
        styles,
        pictures,
        source,
        boxes: Vec::new(),
    };
    let html = dom.find("html")?;
    let mut roots = Vec::new();
    b.node(html, None, (false, false), &mut roots);
    let root = *roots.first()?;
    Some(Tree {
        boxes: b.boxes,
        root,
    })
}

fn is_inline(d: Display) -> bool {
    matches!(
        d,
        Display::Inline
            | Display::InlineBlock
            | Display::InlineFlex
            | Display::InlineGrid
            | Display::InlineTable
    )
}

impl Build<'_> {
    fn push(&mut self, style: Rc<Style>, node: Option<Id>, link: Option<Id>, what: What) -> usize {
        self.boxes.push(BoxNode {
            style,
            node,
            link,
            deco: (false, false),
            what,
            kids: Vec::new(),
            marker: None,
            centred: false,
            natural: (None, None),
            flat: false,
            minmax: Cell::new(None),
        });
        self.boxes.len() - 1
    }

    /// Takes part in a line of text.
    fn inline_level(&self, b: usize) -> bool {
        let b = &self.boxes[b];
        match b.what {
            What::Text(_) | What::Break => true,
            _ => is_inline(b.style.display),
        }
    }

    /// Neither a block nor text: it does not decide what its siblings are.
    fn aside(&self, b: usize) -> bool {
        let b = &self.boxes[b];
        !matches!(b.what, What::Text(_))
            && (b.style.is_out_of_flow() || b.style.float != Float::None)
    }

    fn blank(&self, b: usize) -> bool {
        matches!(&self.boxes[b].what, What::Text(t)
            if matches!(self.boxes[b].style.space, Space::Normal | Space::NoWrap)
                && t.bytes().all(|c| c.is_ascii_whitespace()))
    }

    fn spaces(&self, b: usize) -> bool {
        matches!(&self.boxes[b].what, What::Text(t) if t.bytes().all(|c| c.is_ascii_whitespace()))
    }

    fn node(&mut self, id: Id, link: Option<Id>, deco: (bool, bool), out: &mut Vec<usize>) {
        if let Kind::Text(t) = &self.dom.nodes[id].kind {
            let Some(style) = self.dom.nodes[id]
                .parent
                .and_then(|p| self.styles.of[p].as_ref())
            else {
                return;
            };
            if !t.is_empty() {
                let b = self.push(Rc::new(style.inherit()), None, link, What::Text(t.clone()));
                self.boxes[b].deco = deco;
                out.push(b);
            }
            return;
        }
        let Some(style) = self.styles.of[id].clone() else {
            return;
        };
        let tag = self.dom.tag(id);
        let link = if tag == "a" && self.dom.attr(id, "href").is_some() {
            Some(id)
        } else {
            link
        };
        let out_of_line = style.is_out_of_flow()
            || style.float != Float::None
            || matches!(style.display, Display::InlineBlock | Display::InlineFlex);
        let deco = if out_of_line {
            (style.underline, style.strike)
        } else {
            (deco.0 || style.underline, deco.1 || style.strike)
        };
        if tag == "br" {
            let b = self.push(style, Some(id), link, What::Break);
            out.push(b);
            return;
        }
        if matches!(
            tag,
            "img" | "svg" | "video" | "audio" | "canvas" | "iframe" | "object" | "embed" | "input"
        ) {
            if let Some(b) = self.replaced(id, tag, &style, link) {
                self.boxes[b].deco = deco;
                out.push(b);
                return;
            }
        }
        if style.display == Display::Contents {
            self.kids(id, &style, link, deco, out);
            return;
        }
        let mut kids = Vec::new();
        self.kids(id, &style, link, deco, &mut kids);
        let b = self.push(style.clone(), Some(id), link, What::Block);
        self.boxes[b].deco = deco;
        self.boxes[b].centred = tag == "button";
        let mut style = style;
        if style.display == Display::Inline {
            // Blocks inside an inline element turn it into a block.
            if kids
                .iter()
                .any(|k| !self.inline_level(*k) && !self.aside(*k))
            {
                let s = Rc::make_mut(&mut style);
                s.display = Display::Block;
                self.boxes[b].style = style.clone();
            } else {
                self.boxes[b].what = What::Inline;
                self.boxes[b].kids = kids;
                out.push(b);
                return;
            }
        }
        if style.display == Display::ListItem && style.marker != Marker::None {
            self.boxes[b].marker = Some(self.marker(id, style.marker));
        }
        let kids = self.wrap(kids, &style);
        self.boxes[b].kids = kids;
        out.push(b);
    }

    fn kids(
        &mut self,
        id: Id,
        style: &Rc<Style>,
        link: Option<Id>,
        deco: (bool, bool),
        out: &mut Vec<usize>,
    ) {
        let tag = self.dom.tag(id);
        let own = match tag {
            "select" => {
                let t = self.dom.picked(id).map(|o| self.dom.label(o));
                Some(format!("{} \u{25be}", t.unwrap_or_default()))
            }
            "textarea" => Some(match self.dom.value(id) {
                t if t.is_empty() => self.dom.attr(id, "placeholder").unwrap_or("").to_string(),
                t => t,
            }),
            _ => None,
        };
        if let Some(t) = own {
            let b = self.push(Rc::new(style.inherit()), None, link, What::Text(t));
            out.push(b);
            return;
        }
        for before in [true, false] {
            let map = if before {
                &self.styles.before
            } else {
                &self.styles.after
            };
            if let Some(s) = map.get(&id).cloned() {
                let text = s.content.clone().unwrap_or_default();
                let inner = self.push(Rc::new(s.inherit()), None, link, What::Text(text));
                let what = if s.display == Display::Inline {
                    What::Inline
                } else {
                    What::Block
                };
                let b = self.push(s, None, link, what);
                self.boxes[inner].deco = deco;
                self.boxes[b].kids = vec![inner];
                out.push(b);
            }
            if before {
                for k in 0..self.dom.nodes[id].children.len() {
                    self.node(self.dom.nodes[id].children[k], link, deco, out);
                }
            }
        }
    }

    /// Give text that stands beside blocks a block of its own.
    fn wrap(&mut self, kids: Vec<usize>, style: &Rc<Style>) -> Vec<usize> {
        let items = matches!(
            style.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        );
        let table = matches!(
            style.display,
            Display::Table | Display::InlineTable | Display::Row | Display::RowGroup
        );
        if !items && !table && kids.iter().all(|k| self.inline_level(*k) || self.aside(*k)) {
            return kids;
        }
        let mut out: Vec<usize> = Vec::new();
        let mut run: Vec<usize> = Vec::new();
        for k in kids.into_iter().map(Some).chain([None]) {
            let text = k.is_some_and(|k| {
                if items || table {
                    matches!(self.boxes[k].what, What::Text(_) | What::Break)
                } else {
                    self.inline_level(k) || (self.aside(k) && !run.is_empty())
                }
            });
            if let Some(k) = k.filter(|_| text) {
                run.push(k);
                continue;
            }
            // Between the items of a flexbox or grid, white space never counts.
            if run
                .iter()
                .any(|r| !self.blank(*r) && !(items && self.spaces(*r)))
            {
                let mut s = style.inherit();
                s.display = Display::Block;
                let b = self.push(Rc::new(s), None, None, What::Block);
                self.boxes[b].kids = std::mem::take(&mut run);
                out.push(b);
            } else {
                // Only white space, perhaps with something floating in it.
                out.extend(
                    run.drain(..)
                        .filter(|r| !matches!(self.boxes[*r].what, What::Text(_))),
                );
            }
            let Some(k) = k else { continue };
            if items && is_inline(self.boxes[k].style.display) {
                let inline = matches!(self.boxes[k].what, What::Inline);
                let s = Rc::make_mut(&mut self.boxes[k].style);
                s.display = match s.display {
                    Display::InlineFlex => Display::Flex,
                    Display::InlineGrid => Display::Grid,
                    Display::InlineTable => Display::Table,
                    _ => Display::Block,
                };
                if inline {
                    self.boxes[k].what = What::Block;
                }
            }
            out.push(k);
        }
        out
    }

    fn replaced(
        &mut self,
        id: Id,
        tag: &str,
        style: &Rc<Style>,
        link: Option<Id>,
    ) -> Option<usize> {
        let attr = |k: &str| self.dom.attr(id, k);
        let kind = attr("type").unwrap_or("text").to_ascii_lowercase();
        if tag == "input" && kind != "image" {
            let value = self.dom.value(id);
            let dots = "\u{2022}".repeat(value.chars().count().min(200));
            let text = match &*kind {
                "checkbox" => {
                    if self.dom.is_checked(id) {
                        "\u{2713}"
                    } else {
                        ""
                    }
                }
                "radio" => {
                    if self.dom.is_checked(id) {
                        "\u{25cf}"
                    } else {
                        ""
                    }
                }
                "range" | "color" => "",
                "submit" => attr("value").unwrap_or("Submit"),
                "reset" => attr("value").unwrap_or("Reset"),
                "file" => "Choose file",
                _ if value.is_empty() => attr("placeholder").unwrap_or(""),
                "password" => &dots,
                _ => &value,
            }
            .to_string();
            let mut inner = style.inherit();
            if matches!(&*kind, "checkbox" | "radio") {
                inner.size = 10.0;
                inner.align = Align::Center;
            } else if value.is_empty() && attr("placeholder").is_some() {
                inner.color = [117, 117, 117, 255];
            }
            let t = self.push(Rc::new(inner), None, link, What::Text(text));
            let mut s = (**style).clone();
            if s.display == Display::Inline {
                s.display = Display::InlineBlock;
            }
            let b = self.push(Rc::new(s), Some(id), link, What::Block);
            self.boxes[b].kids = vec![t];
            self.boxes[b].centred = true;
            return Some(b);
        }
        let src = (self.source)(id);
        let picture = src.as_ref().and_then(|s| self.pictures.get(s));
        if matches!(tag, "img" | "object") && picture.is_none() {
            // Like a picture that failed to load: its description, if the page
            // did not say how large it is.
            let sized = style.width.fixed().is_some() && style.height.fixed().is_some();
            if tag == "object" {
                return None;
            }
            if !sized {
                let alt = attr("alt").unwrap_or("").to_string();
                let t = self.push(Rc::new(style.inherit()), None, link, What::Text(alt));
                let b = self.push(style.clone(), Some(id), link, What::Block);
                self.boxes[b].kids = vec![t];
                return Some(b);
            }
        }
        let natural = match (picture, tag) {
            (Some(p), _) => (Some(p.w as f32), Some(p.h as f32)),
            (None, "svg") => {
                let v: Vec<f32> = attr("viewbox")
                    .unwrap_or("")
                    .split([' ', ','])
                    .filter_map(|v| v.parse().ok())
                    .collect();
                match v[..] {
                    [_, _, w, h] if w > 0.0 && h > 0.0 => {
                        (Some(w.min(300.0)), Some(h * w.min(300.0) / w))
                    }
                    _ => (Some(24.0), Some(24.0)),
                }
            }
            (None, "img") => (None, None),
            (None, "audio") => (Some(300.0), Some(scene::BAR + 14.0)),
            _ => (Some(300.0), Some(150.0)),
        };
        let b = self.push(style.clone(), Some(id), link, What::Replaced(src));
        self.boxes[b].natural = natural;
        self.boxes[b].flat = tag == "audio";
        Some(b)
    }

    fn marker(&self, id: Id, kind: Marker) -> String {
        let n = || {
            let int = |v: Option<&str>| v.and_then(|v| v.trim().parse::<i32>().ok());
            if let Some(v) = int(self.dom.attr(id, "value")) {
                return v;
            }
            let Some(list) = self.dom.nodes[id].parent else {
                return 1;
            };
            let mut n = int(self.dom.attr(list, "start"))
                .unwrap_or(1)
                .saturating_sub(1);
            for s in &self.dom.nodes[list].children {
                if self.dom.tag(*s) == "li" {
                    n = int(self.dom.attr(*s, "value")).unwrap_or(n.saturating_add(1));
                }
                if *s == id {
                    break;
                }
            }
            n
        };
        let letters = |mut n: i32, first: u8| {
            let mut s = Vec::new();
            while n > 0 {
                s.insert(0, first + ((n - 1) % 26) as u8);
                n = (n - 1) / 26;
            }
            String::from_utf8(s).unwrap_or_default()
        };
        let roman = |mut n: i32| {
            let mut s = String::new();
            for (v, t) in [
                (1000, "m"),
                (900, "cm"),
                (500, "d"),
                (400, "cd"),
                (100, "c"),
                (90, "xc"),
                (50, "l"),
                (40, "xl"),
                (10, "x"),
                (9, "ix"),
                (5, "v"),
                (4, "iv"),
                (1, "i"),
            ] {
                while n >= v && s.len() < 40 {
                    s.push_str(t);
                    n -= v;
                }
            }
            s
        };
        match kind {
            Marker::None => String::new(),
            Marker::Disc => "\u{2022}".into(),
            Marker::Circle => "\u{25e6}".into(),
            Marker::Square => "\u{25aa}".into(),
            Marker::Decimal => format!("{}.", n()),
            Marker::Alpha => format!("{}.", letters(n(), b'a')),
            Marker::UpperAlpha => format!("{}.", letters(n(), b'A')),
            Marker::Roman => format!("{}.", roman(n())),
            Marker::UpperRoman => format!("{}.", roman(n()).to_uppercase()),
        }
    }
}

// ------------------------------------------------------------------- layout

#[derive(Default)]
struct Floats(Vec<FloatBox>);

struct FloatBox {
    x: f32,
    y: f32,
    right: f32,
    bottom: f32,
    left: bool,
}

impl Floats {
    /// The free space between `x0` and `x1` at this height.
    fn free(&self, y: f32, h: f32, x0: f32, x1: f32) -> (f32, f32) {
        let (mut a, mut b) = (x0, x1);
        for f in &self.0 {
            if f.y < y + h.max(1.0) && f.bottom > y {
                if f.left {
                    a = a.max(f.right);
                } else {
                    b = b.min(f.x);
                }
            }
        }
        (a, b)
    }

    /// The next height below `y` where there is more room.
    fn next(&self, y: f32) -> Option<f32> {
        self.0
            .iter()
            .map(|f| f.bottom)
            .filter(|b| *b > y)
            .min_by(f32::total_cmp)
    }

    fn below(&self, which: Clear) -> f32 {
        self.0
            .iter()
            .filter(|f| match which {
                Clear::None => false,
                Clear::Both => true,
                Clear::Left => f.left,
                Clear::Right => !f.left,
            })
            .map(|f| f.bottom)
            .fold(f32::NEG_INFINITY, f32::max)
    }
}

/// Where a block may find floats that were placed before it.
struct Flow<'a> {
    floats: &'a mut Floats,
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Default)]
struct Force {
    w: Option<f32>,
    h: Option<f32>,
    /// Only as wide as the content needs.
    shrink: bool,
}

/// A piece of a line.
#[derive(Debug, Clone)]
enum Piece {
    Word(String),
    Space,
    Open,
    Close,
    Atom,
    Break,
    Float,
    Later,
}

#[derive(Debug, Clone)]
struct Item {
    piece: Piece,
    of: usize,
    w: f32,
    /// How far above the baseline of the line this one's baseline is.
    raise: f32,
    /// A line may end after this.
    brk: bool,
}

pub struct Layout<'a> {
    pub boxes: &'a [BoxNode],
    root: usize,
    /// Work left; laying out the same box many times is what gets expensive.
    budget: Cell<usize>,
    view: (f32, f32),
}

fn collapse(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a < 0.0 && b < 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

fn frag(of: usize, kind: FragKind) -> Frag {
    Frag {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
        of,
        kind,
        kids: Vec::new(),
        baseline: None,
        bottom: 0.0,
    }
}

pub fn text_font(s: &Style) -> TextFont {
    TextFont::get((s.family, s.bold, s.italic))
}

/// Height above and below the baseline that a line needs for this style.
fn line_box(s: &Style) -> (f32, f32) {
    let (a, d) = text_font(s).metrics();
    let (a, d) = (a * s.size, d * s.size);
    let h = match s.line_height {
        LineHeight::Normal => return (a, d),
        LineHeight::Times(n) => n * s.size,
        LineHeight::Px(p) => p,
    };
    let extra = (h - a - d) / 2.0;
    (a + extra, d + extra)
}

fn is_wide(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}' | '\u{20000}'..='\u{3ffff}')
}

pub fn layout(tree: &Tree, width: f32, height: f32) -> Frag {
    let l = Layout {
        boxes: &tree.boxes,
        root: tree.root,
        budget: Cell::new(tree.boxes.len() * 12 + 1000),
        view: (width, height),
    };
    let mut floats = Floats::default();
    let mut root = l.block(
        tree.root,
        width,
        Some(height),
        Force {
            w: Some(width),
            ..Force::default()
        },
        &mut Flow {
            floats: &mut floats,
            x: 0.0,
            y: 0.0,
        },
    );
    l.place_later(tree.root, &mut root, true);
    root
}

impl Layout<'_> {
    fn style(&self, b: usize) -> &Style {
        &self.boxes[b].style
    }

    fn margin(&self, b: usize, base: f32) -> [f32; 4] {
        self.style(b).margin.map(|m| m.or_zero(base))
    }

    fn padding(&self, b: usize, base: f32) -> [f32; 4] {
        self.style(b).padding.map(|m| m.or_zero(base).max(0.0))
    }

    fn borders(&self, b: usize) -> [f32; 4] {
        std::array::from_fn(|i| self.style(b).border_width(i))
    }

    /// Floats outside do not reach into it, and its own stay inside.
    fn own_flow(&self, b: usize) -> bool {
        let s = self.style(b);
        b == self.root
            || s.overflow_hidden
            || s.float != Float::None
            || s.is_out_of_flow()
            || !matches!(
                s.display,
                Display::Block | Display::ListItem | Display::Inline
            )
            || !matches!(self.boxes[b].what, What::Block)
    }

    fn inline_kids(&self, b: usize) -> bool {
        self.boxes[b].kids.iter().any(|k| {
            let b = &self.boxes[*k];
            matches!(b.what, What::Text(_) | What::Break | What::Inline)
                || (is_inline(b.style.display)
                    && !b.style.is_out_of_flow()
                    && b.style.float == Float::None)
        })
    }

    /// The top margin, joined with that of the first block inside.
    fn top_margin(&self, b: usize, base: f32, depth: usize) -> f32 {
        let own = self.style(b).margin[0].or_zero(base);
        let s = self.style(b);
        if depth > 50
            || self.own_flow(b)
            || s.border_width(0) > 0.0
            || s.padding[0].or_zero(base) > 0.0
            || self.inline_kids(b)
        {
            return own;
        }
        let first = self.boxes[b].kids.iter().find(|k| {
            let s = self.style(**k);
            !s.is_out_of_flow() && s.float == Float::None
        });
        match first {
            Some(k) if self.style(*k).clear == Clear::None => {
                collapse(own, self.top_margin(*k, base, depth + 1))
            }
            _ => own,
        }
    }

    /// Apply width or height limits to a size that includes padding and border.
    fn limit(&self, b: usize, v: f32, base: Option<f32>, edge: f32, wide: bool) -> f32 {
        let s = self.style(b);
        let (lo, hi) = if wide {
            (s.min_width, s.max_width)
        } else {
            (s.min_height, s.max_height)
        };
        let get = |l: Len| {
            if l.is_pct() && base.is_none() {
                return None;
            }
            l.resolve(base.unwrap_or(0.0))
                .map(|v| if s.border_box { v.max(edge) } else { v + edge })
        };
        let v = get(hi).map_or(v, |h| v.min(h));
        get(lo).map_or(v, |l| v.max(l)).max(edge)
    }

    /// The width with padding and border, when the style gives one.
    fn set_width(&self, b: usize, base: f32, edge: f32) -> Option<f32> {
        let s = self.style(b);
        s.width.resolve(base).map(|w| {
            if s.border_box {
                w.max(edge)
            } else {
                w.max(0.0) + edge
            }
        })
    }

    /// Lay out one box. The result has the size of its border box; margins are
    /// up to the caller.
    fn block(&self, b: usize, cw: f32, ch: Option<f32>, force: Force, flow: &mut Flow) -> Frag {
        self.budget.set(self.budget.get().saturating_sub(1));
        let node = &self.boxes[b];
        let s = &*node.style;
        if let What::Replaced(_) = node.what {
            return self.replaced(b, cw, ch, force);
        }
        let (pad, bor) = (self.padding(b, cw), self.borders(b));
        let edge_w = pad[1] + pad[3] + bor[1] + bor[3];
        let edge_h = pad[0] + pad[2] + bor[0] + bor[2];
        let m = self.margin(b, cw);
        let table = matches!(s.display, Display::Table | Display::InlineTable);
        let w = match force.w {
            Some(w) => w.max(edge_w),
            None => {
                let avail = cw - m[1] - m[3];
                let w = self.set_width(b, cw, edge_w).unwrap_or_else(|| {
                    if force.shrink || table || s.width == Len::Fit {
                        let (min, max) = self.minmax(b);
                        max.min(avail.max(min))
                    } else {
                        avail
                    }
                });
                let w = self.limit(b, w, Some(cw), edge_w, true);
                if table {
                    w.max(self.minmax(b).0)
                } else {
                    w
                }
            }
        };
        let inner_w = (w - edge_w).max(0.0);
        let set_h = force.h.or_else(|| {
            if s.height.is_pct() && ch.is_none() {
                return None;
            }
            s.height.resolve(ch.unwrap_or(0.0)).map(|h| {
                let h = if s.border_box {
                    h.max(edge_h)
                } else {
                    h + edge_h
                };
                self.limit(b, h, ch, edge_h, false)
            })
        });
        let set_h = set_h.or_else(|| s.aspect.filter(|_| !table).map(|a| w / a));
        let inner_h = set_h.map(|h| (h - edge_h).max(0.0));
        let (x, y) = (pad[3] + bor[3], pad[0] + bor[0]);
        let mut out = frag(b, FragKind::Box);
        out.w = w;
        out.bottom = m[2];
        let content = match s.display {
            Display::Flex | Display::InlineFlex => self.flex(b, inner_w, inner_h, &mut out),
            Display::Grid | Display::InlineGrid => self.grid(b, inner_w, inner_h, &mut out),
            Display::Table | Display::InlineTable => self.table(b, inner_w, inner_h, &mut out),
            _ => {
                if self.own_flow(b) {
                    let mut floats = Floats::default();
                    let mut flow = Flow {
                        floats: &mut floats,
                        x: 0.0,
                        y: 0.0,
                    };
                    let h = self.flow(b, inner_w, inner_h, &mut flow, &mut out, edge_h > 0.0);
                    h.max(floats.below(Clear::Both))
                } else {
                    let mut flow = Flow {
                        floats: flow.floats,
                        x: flow.x + x,
                        y: flow.y + y,
                    };
                    self.flow(b, inner_w, inner_h, &mut flow, &mut out, false)
                }
            }
        };
        let down = match inner_h {
            Some(h) if node.centred => y + ((h - content) / 2.0).max(0.0),
            _ => y,
        };
        for k in &mut out.kids {
            k.x += x;
            k.y += down;
        }
        out.baseline = out.baseline.map(|l| l + down);
        out.h = match set_h {
            Some(h) => {
                out.bottom = m[2];
                h
            }
            None => self.limit(b, content + edge_h, ch, edge_h, false),
        };
        if let Some(t) = &node.marker {
            let font = text_font(s);
            let tw = font.width(t, s.size, 0.0);
            let (a, d) = font.metrics();
            let mut mark = frag(b, FragKind::Text(t.clone()));
            mark.x = x - tw - s.size * 0.45;
            mark.w = tw;
            mark.h = (a + d) * s.size;
            mark.baseline = Some(a * s.size);
            let line = out.baseline.unwrap_or(y + a * s.size);
            mark.y = line - a * s.size;
            out.kids.push(mark);
        }
        if s.position != Position::Static {
            self.place_later(b, &mut out, false);
        }
        out
    }

    fn replaced(&self, b: usize, cw: f32, ch: Option<f32>, force: Force) -> Frag {
        let s = self.style(b);
        let (pad, bor) = (self.padding(b, cw), self.borders(b));
        let ew = pad[1] + pad[3] + bor[1] + bor[3];
        let eh = pad[0] + pad[2] + bor[0] + bor[2];
        let (nw, nh) = self.boxes[b].natural;
        let ratio = s
            .aspect
            .or(nw.zip(nh).filter(|(_, h)| *h > 0.0).map(|(w, h)| w / h))
            .filter(|_| !self.boxes[b].flat);
        let set_w = force.w.or_else(|| self.set_width(b, cw, ew));
        let set_h = force.h.or_else(|| {
            if s.height.is_pct() && ch.is_none() {
                return None;
            }
            s.height
                .resolve(ch.unwrap_or(0.0))
                .map(|h| if s.border_box { h.max(eh) } else { h + eh })
        });
        let (mut w, mut h) = match (set_w, set_h, ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, (w - ew) / r + eh),
            (None, Some(h), Some(r)) => ((h - eh) * r + ew, h),
            _ => (
                set_w.unwrap_or(nw.unwrap_or(0.0) + ew),
                set_h.unwrap_or(nh.unwrap_or(0.0) + eh),
            ),
        };
        if force.w.is_none() {
            let to = self.limit(b, w, Some(cw), ew, true);
            if let (true, None, Some(r)) = (to != w, set_h, ratio) {
                h = (to - ew).max(0.0) / r + eh;
            }
            w = to;
        }
        if force.h.is_none() {
            let to = self.limit(b, h, ch, eh, false);
            if let (true, None, None, Some(r)) = (to != h, force.w, set_w, ratio) {
                w = (to - eh).max(0.0) * r + ew;
            }
            h = to;
        }
        let mut f = frag(b, FragKind::Box);
        f.w = w;
        f.h = h;
        f.bottom = self.margin(b, cw)[2];
        f
    }

    /// Blocks below each other, or lines of text. Returns the content height.
    fn flow(
        &self,
        b: usize,
        cw: f32,
        ch: Option<f32>,
        flow: &mut Flow,
        out: &mut Frag,
        closed: bool,
    ) -> f32 {
        if self.inline_kids(b) {
            return self.lines(b, cw, ch, flow, out);
        }
        let s = self.style(b);
        let own = self.own_flow(b);
        let joins_top = !own && s.border_width(0) == 0.0 && s.padding[0].or_zero(cw) == 0.0;
        let joins_bottom =
            !own && !closed && s.border_width(2) == 0.0 && s.padding[2].or_zero(cw) == 0.0;
        let (mut y, mut gap, mut first) = (0.0f32, 0.0f32, true);
        for &k in &self.boxes[b].kids {
            let ks = self.style(k);
            if ks.is_out_of_flow() {
                let mut f = frag(k, FragKind::Later);
                f.y = y + gap;
                out.kids.push(f);
                continue;
            }
            if ks.float != Float::None {
                let f = self.float(k, cw, ch, flow, y + gap);
                out.kids.push(f);
                continue;
            }
            let top = self.top_margin(k, cw, 0);
            let m = self.margin(k, cw);
            gap = if first && joins_top {
                0.0
            } else {
                collapse(gap, top)
            };
            let clear = flow.floats.below(ks.clear) - flow.y;
            if clear > y + gap {
                y = clear;
                gap = 0.0;
            }
            first = false;
            let mut at = y + gap;
            let (mut left, mut room) = (0.0, cw);
            if self.own_flow(k) && !flow.floats.0.is_empty() {
                // It stays beside the floats, or goes below them.
                let need = self
                    .set_width(k, cw, 0.0)
                    .unwrap_or_else(|| self.minmax(k).0)
                    + m[1]
                    + m[3];
                loop {
                    let (a, e) = flow.floats.free(flow.y + at, 1.0, flow.x, flow.x + cw);
                    (left, room) = (a - flow.x, e - a);
                    if room + 0.01 >= need.min(cw) {
                        break;
                    }
                    match flow.floats.next(flow.y + at) {
                        Some(n) => at = n - flow.y,
                        None => break,
                    }
                }
            }
            let narrow = room < cw && ks.width == Len::Auto;
            let mut inner = Flow {
                floats: flow.floats,
                x: flow.x + left + m[3],
                y: flow.y + at,
            };
            // Centred blocks are only known to be so once they have a width.
            let w = if narrow { room } else { cw };
            let auto = [ks.margin[1] == Len::Auto, ks.margin[3] == Len::Auto];
            let centered = s.align_blocks && s.align != Align::Start && ks.margin[3] == Len::ZERO;
            if auto[0] || auto[1] || centered {
                if let Some(x) = self
                    .set_width(k, cw, 0.0)
                    .or(ks.max_width.resolve(cw))
                    .map(|kw| (w - kw - m[1] - m[3]).max(0.0))
                {
                    inner.x += if auto[1] && !auto[0] {
                        x
                    } else if auto[1] {
                        x / 2.0
                    } else {
                        0.0
                    };
                }
            }
            let mut f = self.block(k, w, ch, Force::default(), &mut inner);
            let spare = (w - f.w - m[1] - m[3]).max(0.0);
            f.x = left
                + m[3]
                + match auto {
                    [true, true] => spare / 2.0,
                    [false, true] => spare,
                    _ if centered && !auto[0] => match s.align {
                        Align::Center => spare / 2.0,
                        _ => spare,
                    },
                    _ => 0.0,
                };
            f.y = at;
            if out.baseline.is_none() {
                out.baseline = f.baseline.map(|l| l + at);
            }
            if f.h == 0.0 && !self.own_flow(k) && self.borders(k)[0] == 0.0 {
                // Empty: its margins meet.
                gap = collapse(gap, f.bottom);
                f.y = y + gap;
            } else {
                y = at + f.h;
                gap = f.bottom;
            }
            out.kids.push(f);
        }
        if joins_bottom && ch.is_none() {
            out.bottom = collapse(out.bottom, gap);
            y.max(0.0)
        } else {
            (y + gap).max(0.0)
        }
    }

    fn float(&self, k: usize, cw: f32, ch: Option<f32>, flow: &mut Flow, y: f32) -> Frag {
        let s = self.style(k);
        let m = self.margin(k, cw);
        let mut f = self.block(
            k,
            cw,
            ch,
            Force {
                shrink: true,
                ..Force::default()
            },
            &mut Flow {
                floats: &mut Floats::default(),
                x: 0.0,
                y: 0.0,
            },
        );
        let (w, h) = (f.w + m[1] + m[3], f.h + m[0] + m[2]);
        let left = s.float == Float::Left;
        let mut at = (flow.y + y).max(flow.floats.below(s.clear));
        // Never above a float that came earlier.
        at = flow.floats.0.iter().map(|f| f.y).fold(at, f32::max);
        let (x0, x1) = (flow.x, flow.x + cw);
        let (a, e) = loop {
            let (a, e) = flow.floats.free(at, h, x0, x1);
            if e - a + 0.01 >= w || (a <= x0 && e >= x1) {
                break (a, e);
            }
            match flow.floats.next(at) {
                Some(n) => at = n,
                None => break (a, e),
            }
        };
        let x = if left { a } else { e - w };
        flow.floats.0.push(FloatBox {
            x,
            y: at,
            right: x + w,
            bottom: at + h,
            left,
        });
        f.x = x - flow.x + m[3];
        f.y = at - flow.y + m[0];
        f
    }

    // --------------------------------------------------------------- inline

    fn items(&self, b: usize) -> Vec<Item> {
        let mut out = Vec::new();
        let mut space = true;
        for k in &self.boxes[b].kids {
            self.collect(*k, 0.0, &mut space, &mut out, 0);
        }
        out
    }

    fn collect(&self, b: usize, raise: f32, space: &mut bool, out: &mut Vec<Item>, depth: usize) {
        let node = &self.boxes[b];
        let s = &*node.style;
        let mut push = |piece, w, brk| {
            out.push(Item {
                piece,
                of: b,
                w,
                raise,
                brk,
            })
        };
        match &node.what {
            What::Break => {
                *space = true;
                push(Piece::Break, 0.0, true);
            }
            What::Text(t) => {
                let font = text_font(s);
                let cased;
                let t = match s.case {
                    Case::None => t,
                    Case::Upper => {
                        cased = t.to_uppercase();
                        &cased
                    }
                    Case::Lower => {
                        cased = t.to_lowercase();
                        &cased
                    }
                    Case::Title => {
                        let mut prev = ' ';
                        cased = t
                            .chars()
                            .map(|c| {
                                let up =
                                    !prev.is_alphanumeric() && prev != '\'' && prev != '\u{2019}';
                                prev = c;
                                if up {
                                    c.to_uppercase().next().unwrap_or(c)
                                } else {
                                    c
                                }
                            })
                            .collect();
                        &cased
                    }
                };
                let keep = matches!(s.space, Space::Pre | Space::PreWrap);
                let keep_lines = keep || s.space == Space::PreLine;
                let wraps = !matches!(s.space, Space::Pre | Space::NoWrap);
                let gap = font.width(" ", s.size, s.spacing);
                let mut word = String::new();
                let flush = |word: &mut String, brk: bool, out: &mut Vec<Item>| {
                    if !word.is_empty() {
                        let w = font.width(word, s.size, s.spacing);
                        out.push(Item {
                            piece: Piece::Word(std::mem::take(word)),
                            of: b,
                            w,
                            raise,
                            brk,
                        });
                    }
                };
                for c in t.chars() {
                    if c == '\n' && keep_lines {
                        flush(&mut word, false, out);
                        out.push(Item {
                            piece: Piece::Break,
                            of: b,
                            w: 0.0,
                            raise,
                            brk: true,
                        });
                        *space = true;
                    } else if c.is_ascii_whitespace() {
                        if c == '\r' && keep {
                            continue;
                        }
                        if keep {
                            let n = if c == '\t' {
                                8 - word.chars().count() % 8
                            } else {
                                1
                            };
                            if wraps {
                                flush(&mut word, false, out);
                                out.push(Item {
                                    piece: Piece::Word(" ".repeat(n)),
                                    of: b,
                                    w: gap * n as f32,
                                    raise,
                                    brk: true,
                                });
                            } else {
                                word.extend(std::iter::repeat_n(' ', n));
                            }
                        } else if !*space {
                            flush(&mut word, false, out);
                            out.push(Item {
                                piece: Piece::Space,
                                of: b,
                                w: gap,
                                raise,
                                brk: wraps,
                            });
                            *space = true;
                        } else {
                            flush(&mut word, false, out);
                        }
                    } else {
                        *space = false;
                        if is_wide(c) && wraps {
                            flush(&mut word, true, out);
                            word.push(c);
                            flush(&mut word, true, out);
                            continue;
                        }
                        word.push(c);
                        if wraps
                            && (matches!(c, '-' | '\u{2013}' | '\u{2014}' | '\u{200b}')
                                && word.len() > 2)
                        {
                            flush(&mut word, true, out);
                        }
                    }
                }
                flush(&mut word, false, out);
            }
            _ if s.is_out_of_flow() => push(Piece::Later, 0.0, false),
            _ if s.float != Float::None => push(Piece::Float, 0.0, false),
            What::Inline => {
                let (m, p, e) = (self.margin(b, 0.0), self.padding(b, 0.0), self.borders(b));
                push(Piece::Open, m[3] + p[3] + e[3], false);
                let up = raise
                    + match s.valign {
                        VAlign::Sub => -0.2 * s.size,
                        VAlign::Super => 0.4 * s.size,
                        VAlign::Shift(v) => v,
                        _ => 0.0,
                    };
                if depth < 400 {
                    for k in &node.kids {
                        self.collect(*k, up, space, out, depth + 1);
                    }
                }
                out.push(Item {
                    piece: Piece::Close,
                    of: b,
                    w: m[1] + p[1] + e[1],
                    raise,
                    brk: false,
                });
            }
            _ => {
                *space = false;
                // A line may also end in front of it.
                if let Some(i) = out.iter().rposition(|i| !matches!(i.piece, Piece::Open)) {
                    if matches!(out[i].piece, Piece::Word(_) | Piece::Atom)
                        && s.space != Space::NoWrap
                    {
                        out[i].brk = true;
                    }
                }
                out.push(Item {
                    piece: Piece::Atom,
                    of: b,
                    w: 0.0,
                    raise,
                    brk: s.space != Space::NoWrap,
                });
            }
        }
    }

    fn lines(&self, b: usize, cw: f32, ch: Option<f32>, flow: &mut Flow, out: &mut Frag) -> f32 {
        let s = self.style(b);
        let mut items = self.items(b);
        let mut atoms: HashMap<usize, Frag> = HashMap::new();
        for it in items.iter_mut().filter(|i| matches!(i.piece, Piece::Atom)) {
            let m = self.margin(it.of, cw);
            let f = self.block(
                it.of,
                cw,
                ch,
                Force {
                    shrink: true,
                    ..Force::default()
                },
                &mut Flow {
                    floats: &mut Floats::default(),
                    x: 0.0,
                    y: 0.0,
                },
            );
            it.w = f.w + m[1] + m[3];
            atoms.insert(it.of, f);
        }
        let strut = line_box(s);
        let strut_h = strut.0 + strut.1;
        let mut y = 0.0;
        let mut at = 0;
        let mut open: Vec<usize> = Vec::new();
        let mut first_line = true;
        let mut floated = vec![false; items.len()];
        while at < items.len() {
            let indent = if first_line {
                s.indent.or_zero(cw)
            } else {
                0.0
            };
            let (mut l, mut r) = flow.floats.free(flow.y + y, strut_h, flow.x, flow.x + cw);
            let (mut x, mut end, mut i) = (0.0f32, None, at);
            let mut started = false;
            // Find where the line ends.
            while i < items.len() {
                let it = &items[i];
                match &it.piece {
                    Piece::Break => {
                        end = Some(i + 1);
                        break;
                    }
                    Piece::Float => {
                        if !floated[i] {
                            floated[i] = true;
                            // Beside this line if there is room, else below it.
                            let fits = {
                                let (lo, hi) = self.minmax(it.of);
                                let fw =
                                    self.set_width(it.of, cw, 0.0).unwrap_or(hi.min(cw).max(lo));
                                x + fw <= r - l
                            };
                            let fy = if fits || !started { y } else { y + strut_h };
                            let f = self.float(it.of, cw, ch, flow, fy);
                            out.kids.push(f);
                            (l, r) = flow.floats.free(flow.y + y, strut_h, flow.x, flow.x + cw);
                        }
                        i += 1;
                        continue;
                    }
                    Piece::Space if !started => {
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
                let solid = matches!(it.piece, Piece::Word(_) | Piece::Atom);
                if solid && x + it.w > r - l - indent + 0.02 {
                    // No room even for the first piece: try below the floats.
                    if !started && (l > flow.x || r < flow.x + cw) {
                        if let Some(n) = flow.floats.next(flow.y + y) {
                            y = n - flow.y;
                            (l, r) = flow.floats.free(flow.y + y, strut_h, flow.x, flow.x + cw);
                            continue;
                        }
                    }
                    if end.is_some() {
                        break;
                    }
                    if let Piece::Word(w) = &it.piece {
                        if self.style(it.of).break_words
                            && !matches!(self.style(it.of).space, Space::NoWrap | Space::Pre)
                            && w.chars().count() > 1
                        {
                            let ws = self.style(it.of);
                            let font = text_font(ws);
                            let room = r - l - indent - x;
                            let (mut used, mut cut) = (0.0, 0);
                            for (p, c) in w.char_indices() {
                                used += font.width(c.encode_utf8(&mut [0; 4]), ws.size, ws.spacing);
                                if used > room && (p > 0 || started) {
                                    cut = p;
                                    break;
                                }
                                cut = p + c.len_utf8();
                            }
                            if cut > 0 && cut < w.len() {
                                let (a, z) = (w[..cut].to_string(), w[cut..].to_string());
                                let mut rest = it.clone();
                                rest.w = font.width(&z, ws.size, ws.spacing);
                                rest.piece = Piece::Word(z);
                                items[i].w = font.width(&a, ws.size, ws.spacing);
                                items[i].piece = Piece::Word(a);
                                items.insert(i + 1, rest);
                                floated.insert(i + 1, false);
                                end = Some(i + 1);
                                break;
                            }
                        }
                    }
                }
                x += it.w;
                started |= solid;
                i += 1;
                if items[i - 1].brk {
                    // Closing tags belong to the word before them.
                    let mut e = i;
                    while e < items.len() && matches!(items[e].piece, Piece::Close) {
                        e += 1;
                    }
                    end = Some(e);
                }
            }
            let end = if i >= items.len() {
                items.len()
            } else {
                end.unwrap_or(i.max(at + 1))
            };
            let h = self.line(
                b,
                &items[at..end],
                &mut atoms,
                &mut open,
                (l - flow.x + indent, r - flow.x),
                y,
                strut,
                out,
            );
            if h > 0.0 {
                first_line = false;
            }
            y += h;
            at = end;
        }
        y
    }

    /// Put the pieces of one line in place. Returns its height.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &self,
        b: usize,
        items: &[Item],
        atoms: &mut HashMap<usize, Frag>,
        open: &mut Vec<usize>,
        (left, right): (f32, f32),
        y: f32,
        strut: (f32, f32),
        out: &mut Frag,
    ) -> f32 {
        let s = self.style(b);
        let solid = |i: &Item| matches!(i.piece, Piece::Word(_) | Piece::Atom);
        let from = items.iter().position(solid);
        let to = items.iter().rposition(solid);
        let visible = |i: usize, it: &Item| {
            !matches!(it.piece, Piece::Space)
                || (from.is_some_and(|f| i > f) && to.is_some_and(|t| i < t))
        };
        let total: f32 = items
            .iter()
            .enumerate()
            .filter(|(i, it)| visible(*i, it))
            .map(|(_, it)| it.w)
            .sum();
        let has_break = items.iter().any(|i| matches!(i.piece, Piece::Break));
        let boxed = total > 0.0;
        // How tall is it?
        let (mut up, mut down) = if from.is_some() || has_break || boxed {
            strut
        } else {
            (0.0, 0.0)
        };
        let mut tall: f32 = 0.0;
        for it in items {
            let st = self.style(it.of);
            match it.piece {
                Piece::Word(_) => {
                    let (a, d) = line_box(st);
                    up = up.max(a + it.raise);
                    down = down.max(d - it.raise);
                }
                Piece::Atom => {
                    let Some(f) = atoms.get(&it.of) else { continue };
                    let (a, d) = self.atom_box(it, f, s);
                    if matches!(st.valign, VAlign::Top | VAlign::Bottom) {
                        tall = tall.max(a + d);
                    } else {
                        up = up.max(a);
                        down = down.max(d);
                    }
                }
                _ => {}
            }
        }
        if up + down < tall {
            down = tall - up;
        }
        let spare = (right - left - total).max(0.0);
        let mut x = left
            + match s.align {
                Align::Start => 0.0,
                Align::Center => spare / 2.0,
                Align::End => spare,
            };
        let base = y + up;
        // Inline boxes that continue from the line above.
        let mut edges: Vec<(usize, usize, bool)> = Vec::new();
        let start = |this: &Self, of: usize, x: f32, first: bool, out: &mut Frag| {
            let st = this.style(of);
            let (p, e) = (this.padding(of, 0.0), this.borders(of));
            let (a, d) = text_font(st).metrics();
            let mut f = frag(of, FragKind::Inline { first, last: false });
            f.x = x;
            f.y = base - a * st.size - p[0] - e[0];
            f.h = (a + d) * st.size + p[0] + p[2] + e[0] + e[2];
            out.kids.push(f);
            out.kids.len() - 1
        };
        for of in open.iter() {
            edges.push((*of, start(self, *of, x, false, out), false));
        }
        // Words of the same element become one piece of text.
        let mut run: Option<(usize, String, f32, f32)> = None;
        let flush = |run: &mut Option<(usize, String, f32, f32)>, x: f32, out: &mut Frag| {
            if let Some((of, text, rx, raise)) = run.take() {
                let st = self.style(of);
                let (a, d) = text_font(st).metrics();
                let mut f = frag(of, FragKind::Text(text));
                f.x = rx;
                f.y = base - raise - a * st.size;
                f.w = x - rx;
                f.h = (a + d) * st.size;
                f.baseline = Some(a * st.size);
                out.kids.push(f);
            }
        };
        for (i, it) in items.iter().enumerate() {
            match &it.piece {
                Piece::Word(_) | Piece::Space => {
                    if !visible(i, it) {
                        continue;
                    }
                    let w = match &it.piece {
                        Piece::Word(w) => w,
                        _ => " ",
                    };
                    match &mut run {
                        Some((of, text, ..)) if *of == it.of => text.push_str(w),
                        _ => {
                            flush(&mut run, x, out);
                            run = Some((it.of, w.to_string(), x, it.raise));
                        }
                    }
                }
                Piece::Open => {
                    flush(&mut run, x, out);
                    let m = self.margin(it.of, 0.0);
                    edges.push((it.of, start(self, it.of, x + m[3], true, out), false));
                    open.push(it.of);
                }
                Piece::Close => {
                    flush(&mut run, x, out);
                    open.retain(|o| *o != it.of);
                    if let Some((_, f, done)) = edges.iter_mut().find(|e| e.0 == it.of) {
                        *done = true;
                        let f = &mut out.kids[*f];
                        f.w = x + it.w - self.margin(it.of, 0.0)[1] - f.x;
                        if let FragKind::Inline { last, .. } = &mut f.kind {
                            *last = true;
                        }
                    }
                }
                Piece::Atom => {
                    flush(&mut run, x, out);
                    if let Some(mut f) = atoms.remove(&it.of) {
                        let m = self.margin(it.of, 0.0);
                        let (a, d) = self.atom_box(it, &f, s);
                        f.x = x + m[3];
                        f.y = match self.style(it.of).valign {
                            VAlign::Top => y,
                            VAlign::Bottom => y + up + down - a - d,
                            _ => base - a,
                        } + m[0];
                        out.kids.push(f);
                    }
                }
                Piece::Later => {
                    flush(&mut run, x, out);
                    let mut f = frag(it.of, FragKind::Later);
                    f.x = x;
                    f.y = y;
                    out.kids.push(f);
                }
                Piece::Break | Piece::Float => flush(&mut run, x, out),
            }
            x += it.w;
        }
        flush(&mut run, x, out);
        for (_, f, done) in edges {
            if !done {
                out.kids[f].w = x - out.kids[f].x;
            }
        }
        if from.is_some() && out.baseline.is_none() {
            out.baseline = Some(base);
        }
        up + down
    }

    /// Height above and below the baseline of an image or inline block,
    /// including margins.
    fn atom_box(&self, it: &Item, f: &Frag, line: &Style) -> (f32, f32) {
        let m = self.margin(it.of, 0.0);
        let st = self.style(it.of);
        let full = f.h + m[0] + m[2];
        match st.valign {
            VAlign::Top | VAlign::Bottom => (full, 0.0),
            VAlign::Middle => {
                let mid = line.size * 0.25;
                (full / 2.0 + mid, full / 2.0 - mid)
            }
            v => {
                let raise = it.raise
                    + match v {
                        VAlign::Sub => -0.2 * line.size,
                        VAlign::Super => 0.4 * line.size,
                        VAlign::Shift(v) => v,
                        _ => 0.0,
                    };
                let a = match f
                    .baseline
                    .filter(|_| !st.overflow_hidden || is_control(self.boxes[it.of].node, st))
                {
                    Some(l) => l + m[0],
                    None => full,
                };
                (a + raise, full - a - raise)
            }
        }
    }

    // ------------------------------------------------------------ intrinsic

    /// The narrowest and widest a box gets on its own, with padding and border
    /// but without margins.
    fn minmax(&self, b: usize) -> (f32, f32) {
        if let Some(v) = self.boxes[b].minmax.get() {
            return v;
        }
        let v = self.minmax_now(b);
        self.boxes[b].minmax.set(Some(v));
        v
    }

    fn minmax_now(&self, b: usize) -> (f32, f32) {
        let s = self.style(b);
        let (p, e) = (self.padding(b, 0.0), self.borders(b));
        let edge = p[1] + p[3] + e[1] + e[3];
        let table = matches!(s.display, Display::Table | Display::InlineTable);
        let fixed = s.width.fixed().filter(|_| !table).map(|w| {
            if s.border_box {
                w.max(edge)
            } else {
                w + edge
            }
        });
        let (min, max) = if let What::Replaced(_) = self.boxes[b].what {
            let f = self.replaced(b, 1e6, None, Force::default());
            let w = if s.width.is_pct() {
                self.boxes[b].natural.0.unwrap_or(0.0) + edge
            } else {
                f.w
            };
            if s.max_width.is_pct() || s.width.is_pct() {
                (edge, w)
            } else {
                (w, w)
            }
        } else if let Some(w) = fixed {
            (w, w)
        } else {
            let (a, z) = self.content_minmax(b);
            (a + edge, z + edge)
        };
        let lim = |v: f32| {
            let hi = s
                .max_width
                .fixed()
                .map(|h| if s.border_box { h } else { h + edge });
            let lo = s
                .min_width
                .fixed()
                .map(|l| if s.border_box { l } else { l + edge });
            let v = hi.map_or(v, |h| v.min(h));
            lo.map_or(v, |l| v.max(l))
        };
        (lim(min), lim(max.max(min)))
    }

    /// With margins, as the box around sees it.
    fn outer_minmax(&self, b: usize) -> (f32, f32) {
        let m = self.margin(b, 0.0);
        let (a, z) = self.minmax(b);
        ((a + m[1] + m[3]).max(0.0), (z + m[1] + m[3]).max(0.0))
    }

    fn content_minmax(&self, b: usize) -> (f32, f32) {
        let s = self.style(b);
        let kids = &self.boxes[b].kids;
        let flowing = || {
            kids.iter()
                .copied()
                .filter(|k| !self.style(*k).is_out_of_flow())
        };
        match s.display {
            Display::Flex | Display::InlineFlex if !s.column => {
                let gap = s.gap[1].or_zero(0.0);
                let (mut min, mut max, mut n) = (0.0f32, 0.0, 0);
                for k in flowing() {
                    let (a, z) = self.outer_minmax(k);
                    if s.wrap {
                        min = min.max(a);
                    } else {
                        min += a;
                    }
                    max += z;
                    n += 1;
                }
                let gaps = gap * (n as f32 - 1.0).max(0.0);
                (if s.wrap { min } else { min + gaps }, max + gaps)
            }
            Display::Table | Display::InlineTable => {
                let t = self.table_grid(b);
                let extra = t.extra(self, b);
                (
                    t.cols.iter().map(|c| c.min).sum::<f32>() + extra,
                    t.cols.iter().map(|c| c.max).sum::<f32>() + extra,
                )
            }
            Display::Grid | Display::InlineGrid => {
                let (mut min, mut max) = (0.0f32, 0.0f32);
                for k in flowing() {
                    let (a, z) = self.outer_minmax(k);
                    min = min.max(a);
                    max = max.max(z);
                }
                let n = match &s.cols {
                    Tracks::List(t) => t.len().max(1),
                    _ => 1,
                } as f32;
                let fixed: Option<f32> = match &s.cols {
                    Tracks::List(t) => t
                        .iter()
                        .map(|t| match t {
                            Track::Size(l) => l.fixed(),
                            _ => None,
                        })
                        .sum(),
                    _ => None,
                };
                let gaps = s.gap[1].or_zero(0.0) * (n - 1.0);
                match fixed {
                    Some(f) => (f + gaps, f + gaps),
                    None => (min, max * n + gaps),
                }
            }
            _ if self.inline_kids(b) => {
                let (mut min, mut max) = (0.0f32, 0.0f32);
                let (mut line, mut unit, mut trail, mut floats) = (0.0, 0.0f32, 0.0, 0.0);
                for it in self.items(b) {
                    let (a, z) = match it.piece {
                        Piece::Atom => self.outer_minmax(it.of),
                        Piece::Float => {
                            let (a, z) = self.outer_minmax(it.of);
                            min = min.max(a);
                            floats += z;
                            continue;
                        }
                        Piece::Space => {
                            trail = it.w;
                            line += it.w;
                            if it.brk {
                                min = min.max(unit);
                                unit = 0.0;
                            } else {
                                unit += it.w;
                            }
                            continue;
                        }
                        Piece::Break => {
                            max = max.max(line - trail);
                            min = min.max(unit);
                            (line, unit, trail) = (0.0, 0.0, 0.0);
                            continue;
                        }
                        _ => (it.w, it.w),
                    };
                    if z > 0.0 {
                        trail = 0.0;
                    }
                    line += z;
                    unit += a;
                    if it.brk {
                        min = min.max(unit);
                        unit = 0.0;
                    }
                }
                (min.max(unit), max.max(line - trail) + floats)
            }
            _ => {
                let (mut min, mut max, mut floats) = (0.0f32, 0.0f32, 0.0);
                for k in flowing() {
                    let (a, z) = self.outer_minmax(k);
                    min = min.max(a);
                    if self.style(k).float != Float::None {
                        floats += z;
                    } else {
                        max = max.max(z);
                    }
                }
                (min, max.max(floats))
            }
        }
    }

    // ------------------------------------------------------------- flexbox

    fn item(&self, k: usize, cw: f32, ch: Option<f32>, force: Force) -> Frag {
        self.block(
            k,
            cw,
            ch,
            force,
            &mut Flow {
                floats: &mut Floats::default(),
                x: 0.0,
                y: 0.0,
            },
        )
    }

    /// Make a laid out box taller. What is inside only needs to know when it
    /// is arranged by height.
    fn stretch(&self, f: &mut Frag, w: f32, h: f32, ch: Option<f32>) {
        if (f.h - h).abs() < 0.01 {
            return;
        }
        if self.budget.get() > 0 && self.cares_about_height(f.of, 0) {
            let (x, y) = (f.x, f.y);
            *f = self.item(
                f.of,
                w,
                ch,
                Force {
                    w: Some(f.w),
                    h: Some(h),
                    shrink: false,
                },
            );
            (f.x, f.y) = (x, y);
        }
        f.h = h;
    }

    fn cares_about_height(&self, b: usize, depth: usize) -> bool {
        matches!(
            self.style(b).display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        ) || depth < 2
            && self.boxes[b].kids.iter().any(|k| {
                self.style(*k).height.is_pct()
                    || self.style(*k).is_out_of_flow()
                    || self.cares_about_height(*k, depth + 1)
            })
    }

    fn split_later(&self, b: usize, out: &mut Frag) -> Vec<usize> {
        let (later, mut kids): (Vec<usize>, Vec<usize>) = self.boxes[b]
            .kids
            .iter()
            .partition(|k| self.style(**k).is_out_of_flow());
        out.kids
            .extend(later.into_iter().map(|k| frag(k, FragKind::Later)));
        kids.sort_by_key(|k| self.style(*k).order);
        kids
    }

    fn flex(&self, b: usize, cw: f32, ch: Option<f32>, out: &mut Frag) -> f32 {
        let s = self.style(b);
        let mut kids = self.split_later(b, out);
        if s.reverse {
            kids.reverse();
        }
        let pos = if s.reverse {
            match s.justify {
                Justify::Start => Justify::End,
                Justify::End => Justify::Start,
                j => j,
            }
        } else {
            s.justify
        };
        if s.column {
            return self.flex_column(b, &kids, pos, cw, ch, out);
        }
        let (gap, row_gap) = (s.gap[1].or_zero(cw), s.gap[0].or_zero(0.0));
        struct It {
            k: usize,
            base: f32,
            size: f32,
            min: f32,
            m: [f32; 4],
        }
        let mut lines: Vec<Vec<It>> = vec![Vec::new()];
        let mut used = 0.0;
        for k in kids {
            let ks = self.style(k);
            let m = self.margin(k, cw);
            let (p, e) = (self.padding(k, cw), self.borders(k));
            let edge = p[1] + p[3] + e[1] + e[3];
            let (lo, hi) = self.minmax(k);
            let base = match ks.basis.resolve(cw) {
                Some(w) => {
                    if ks.border_box {
                        w.max(edge)
                    } else {
                        w + edge
                    }
                }
                None => self.set_width(k, cw, edge).unwrap_or(hi),
            };
            let size = self.limit(k, base, Some(cw), edge, true);
            let min = if ks.overflow_hidden && ks.min_width == Len::Auto {
                edge
            } else if ks.min_width == Len::Auto {
                let own = self.set_width(k, cw, edge).unwrap_or(f32::INFINITY);
                self.limit(k, lo.min(own), Some(cw), edge, true)
            } else {
                self.limit(k, edge, Some(cw), edge, true)
            };
            let full = size + m[1] + m[3];
            if s.wrap && used > 0.0 && used + gap + full > cw + 0.02 {
                lines.push(Vec::new());
                used = 0.0;
            }
            used += full + if used > 0.0 { gap } else { 0.0 };
            if let Some(l) = lines.last_mut() {
                l.push(It {
                    k,
                    base: base.max(min),
                    size,
                    min,
                    m,
                });
            }
        }
        let single = lines.len() == 1;
        let mut y = 0.0;
        let count = lines.len();
        for (n, line) in lines.iter_mut().enumerate() {
            if line.is_empty() {
                continue;
            }
            let gaps = gap * (line.len() as f32 - 1.0);
            let fixed: f32 = line.iter().map(|i| i.m[1] + i.m[3]).sum::<f32>() + gaps;
            // Share what is left, or take away what is too much, until every
            // item is within its limits.
            let mut frozen = vec![false; line.len()];
            let free = cw - fixed - line.iter().map(|i| i.size).sum::<f32>();
            let grow = free > 0.0;
            for _ in 0..=line.len() {
                let sum: f32 = line
                    .iter()
                    .zip(&frozen)
                    .filter(|(_, f)| !**f)
                    .map(|(i, _)| {
                        if grow {
                            self.style(i.k).grow
                        } else {
                            self.style(i.k).shrink * i.base
                        }
                    })
                    .sum();
                if sum <= 0.0 {
                    break;
                }
                let taken: f32 = line
                    .iter()
                    .zip(&frozen)
                    .map(|(i, f)| if *f { i.size } else { i.base })
                    .sum();
                let free = cw - fixed - taken;
                let free = if grow {
                    free.max(0.0) * sum.min(1.0)
                } else {
                    free.min(0.0)
                };
                let mut again = false;
                for (i, f) in line.iter_mut().zip(frozen.iter_mut()).filter(|(_, f)| !**f) {
                    let st = self.style(i.k);
                    let share = if grow { st.grow } else { st.shrink * i.base };
                    let want = i.base + free * share / sum;
                    let got = self.limit(i.k, want, Some(cw), 0.0, true).max(i.min);
                    i.size = got;
                    if (got - want).abs() > 0.01 {
                        *f = true;
                        again = true;
                    }
                }
                if !again {
                    break;
                }
            }
            let mut frags: Vec<Frag> = line
                .iter()
                .map(|i| {
                    self.item(
                        i.k,
                        cw,
                        ch,
                        Force {
                            w: Some(i.size),
                            ..Force::default()
                        },
                    )
                })
                .collect();
            let lines_up = |k: usize| self.style(k).align_self.unwrap_or(s.align_items);
            let base_of = |f: &Frag, m: &[f32; 4]| f.baseline.unwrap_or(f.h) + m[0];
            let top = line
                .iter()
                .zip(&frags)
                .filter(|(i, _)| lines_up(i.k) == Cross::Baseline)
                .map(|(i, f)| base_of(f, &i.m))
                .fold(0.0, f32::max);
            let mut cross = line
                .iter()
                .zip(&frags)
                .map(|(i, f)| {
                    let h = f.h + i.m[0] + i.m[2];
                    if lines_up(i.k) == Cross::Baseline {
                        h + top - base_of(f, &i.m)
                    } else {
                        h
                    }
                })
                .fold(0.0, f32::max);
            if let Some(h) = ch.filter(|_| single) {
                cross = h;
            }
            let used: f32 = line.iter().map(|i| i.size).sum::<f32>() + fixed;
            let spare = (cw - used).max(0.0);
            let autos = line
                .iter()
                .flat_map(|i| [self.style(i.k).margin[1], self.style(i.k).margin[3]])
                .filter(|m| *m == Len::Auto)
                .count() as f32;
            let over = cw - used;
            let (mut x, step) = if autos > 0.0 {
                (0.0, 0.0)
            } else {
                justify(
                    pos,
                    if over < 0.0 && !matches!(pos, Justify::Center | Justify::End) {
                        0.0
                    } else {
                        over
                    },
                    line.len(),
                )
            };
            for (i, f) in line.iter().zip(frags.iter_mut()) {
                let st = self.style(i.k);
                if st.margin[3] == Len::Auto {
                    x += spare / autos;
                }
                f.x = x + i.m[3];
                let room = cross - i.m[0] - i.m[2];
                if lines_up(i.k) == Cross::Stretch
                    && st.height == Len::Auto
                    && st.margin[0] != Len::Auto
                {
                    let h = self.limit(i.k, room, ch, 0.0, false);
                    self.stretch(f, cw, h, ch);
                }
                let left = room - f.h;
                f.y = y
                    + i.m[0]
                    + match (st.margin[0], st.margin[2]) {
                        (Len::Auto, Len::Auto) => left / 2.0,
                        (Len::Auto, _) => left,
                        _ => match lines_up(i.k) {
                            Cross::Center => left / 2.0,
                            Cross::End => left,
                            Cross::Baseline => top - base_of(f, &i.m),
                            _ => 0.0,
                        },
                    };
                x += i.size + i.m[1] + i.m[3] + gap + step;
                if st.margin[1] == Len::Auto {
                    x += spare / autos;
                }
            }
            if out.baseline.is_none() {
                out.baseline = frags.iter().find_map(|f| f.baseline.map(|l| l + f.y));
            }
            out.kids.extend(frags);
            y += cross + if n + 1 < count { row_gap } else { 0.0 };
        }
        y
    }

    fn flex_column(
        &self,
        b: usize,
        kids: &[usize],
        pos: Justify,
        cw: f32,
        ch: Option<f32>,
        out: &mut Frag,
    ) -> f32 {
        let s = self.style(b);
        let gap = s.gap[0].or_zero(ch.unwrap_or(0.0));
        let mut frags = Vec::new();
        let (mut used, mut grow) = (gap * (kids.len() as f32 - 1.0).max(0.0), 0.0);
        for &k in kids {
            let ks = self.style(k);
            let m = self.margin(k, cw);
            let how = ks.align_self.unwrap_or(s.align_items);
            let wide =
                how == Cross::Stretch && ks.margin[1] != Len::Auto && ks.margin[3] != Len::Auto;
            let mut f = self.item(
                k,
                cw,
                ch,
                Force {
                    shrink: !wide,
                    ..Force::default()
                },
            );
            // `flex: 1` starts from nothing, but only matters with a set height.
            if let Some(h) = ks.basis.fixed().filter(|h| *h > 0.0) {
                f.h = f.h.max(h);
            }
            let left = cw - f.w - m[1] - m[3];
            f.x = m[3]
                + match (ks.margin[3], ks.margin[1], how) {
                    (Len::Auto, Len::Auto, _) => left.max(0.0) / 2.0,
                    (Len::Auto, ..) => left.max(0.0),
                    (_, Len::Auto, _) => 0.0,
                    (_, _, Cross::Center) => left / 2.0,
                    (_, _, Cross::End) => left,
                    _ => 0.0,
                };
            used += f.h + m[0] + m[2];
            grow += ks.grow;
            frags.push(f);
        }
        // A minimum height also leaves room to share.
        let room = ch.or_else(|| {
            s.min_height.fixed().map(|h| {
                let (p, e) = (self.padding(b, cw), self.borders(b));
                if s.border_box {
                    h - p[0] - p[2] - e[0] - e[2]
                } else {
                    h
                }
            })
        });
        let free = room.map_or(0.0, |h| (h - used).max(0.0));
        let autos = kids
            .iter()
            .flat_map(|k| [self.style(*k).margin[0], self.style(*k).margin[2]])
            .filter(|m| *m == Len::Auto)
            .count() as f32;
        if grow > 0.0 && free > 0.0 {
            for f in &mut frags {
                let g = self.style(f.of).grow;
                if g > 0.0 {
                    let h = self.limit(f.of, f.h + free * g / grow.max(1.0), ch, 0.0, false);
                    self.stretch(f, cw, h, ch);
                }
            }
        }
        let (mut y, step) = if grow > 0.0 || autos > 0.0 {
            (0.0, 0.0)
        } else {
            justify(pos, free, frags.len())
        };
        let last = frags.len().saturating_sub(1);
        for (i, mut f) in frags.into_iter().enumerate() {
            let st = self.style(f.of);
            let m = self.margin(f.of, cw);
            if st.margin[0] == Len::Auto && grow == 0.0 {
                y += free / autos;
            }
            f.y = y + m[0];
            if out.baseline.is_none() {
                out.baseline = f.baseline.map(|l| l + f.y);
            }
            y += f.h + m[0] + m[2] + if i < last { gap + step } else { 0.0 };
            if st.margin[2] == Len::Auto && grow == 0.0 {
                y += free / autos;
            }
            out.kids.push(f);
        }
        y
    }

    // ---------------------------------------------------------------- grid

    fn grid(&self, b: usize, cw: f32, ch: Option<f32>, out: &mut Frag) -> f32 {
        let s = self.style(b);
        let kids = self.split_later(b, out);
        let gap = [s.gap[0].or_zero(ch.unwrap_or(0.0)), s.gap[1].or_zero(cw)];
        let auto = Track::Size(Len::Auto);
        let mut cols: Vec<Track> = match &s.cols {
            Tracks::None => vec![auto; s.areas.first().map_or(1, |r| r.len().max(1))],
            Tracks::List(t) => t.clone(),
            Tracks::Fill(t, fit) => {
                let w = match t {
                    Track::Size(l) | Track::Between(l, _) => l.or_zero(cw),
                    Track::Fr(_) => 0.0,
                }
                .max(1.0);
                let n = (((cw + gap[1]) / (w + gap[1])) as usize).clamp(1, 200);
                vec![*t; if *fit { n.min(kids.len().max(1)) } else { n }]
            }
        };
        if cols.is_empty() {
            cols.push(auto);
        }
        let area = |name: &str, row: bool| -> Option<(usize, usize)> {
            let hits = s.areas.iter().enumerate().flat_map(|(r, line)| {
                line.iter()
                    .enumerate()
                    .filter(|(_, n)| *n == name)
                    .map(move |(c, _)| if row { r } else { c })
            });
            let (mut lo, mut hi) = (usize::MAX, 0);
            for h in hits {
                lo = lo.min(h);
                hi = hi.max(h);
            }
            (lo != usize::MAX).then(|| (lo, hi + 1 - lo))
        };
        // Line numbers to a start and a span; negative ones count from the end.
        let spot = |p: &Place, n: usize, row: bool| -> (Option<usize>, usize) {
            if let Some((at, span)) = p.area.as_deref().and_then(|a| area(a, row)) {
                return (Some(at), span);
            }
            let line = |v: i32| if v < 0 { (n as i32 + 1 + v).max(0) } else { (v - 1).max(0) } as usize;
            match (p.start, p.end) {
                (Some(a), Some(e)) => {
                    let (a, e) = (line(a), line(e));
                    (Some(a.min(e)), a.abs_diff(e).max(1))
                }
                (Some(a), None) => (Some(line(a)), p.span.max(1)),
                (None, Some(e)) => (Some(line(e).saturating_sub(p.span.max(1))), p.span.max(1)),
                (None, None) => (None, p.span.max(1)),
            }
        };
        let set_rows: Vec<Track> = match &s.rows {
            Tracks::List(t) => t.clone(),
            _ => Vec::new(),
        };
        let places: Vec<_> = kids
            .iter()
            .map(|k| {
                let p = &self.style(*k).place;
                (
                    spot(&p[0], set_rows.len().max(s.areas.len()), true),
                    spot(&p[1], cols.len(), false),
                )
            })
            .collect();
        for (_, (at, span)) in &places {
            let need = at.map_or(0, |a| a + span).min(200);
            while cols.len() < need {
                cols.push(auto);
            }
        }
        let n = cols.len();
        let mut taken: Vec<Vec<bool>> = Vec::new();
        let mut spots = Vec::new();
        let (mut row, mut col) = (0usize, 0usize);
        for ((r, rs), (c, cs)) in places {
            let cs = cs.min(n);
            let free = |taken: &Vec<Vec<bool>>, r: usize, c: usize| {
                (r..r + rs).all(|r| taken.get(r).is_none_or(|t| t[c..c + cs].iter().all(|x| !x)))
            };
            let (r, c) = match (r, c) {
                (Some(r), Some(c)) => (r, c.min(n - cs)),
                (None, Some(c)) => {
                    let c = c.min(n - cs);
                    let mut r = if c < col { row + 1 } else { row };
                    while !free(&taken, r, c) {
                        r += 1;
                    }
                    (row, col) = (r, c);
                    (r, c)
                }
                (Some(r), None) => (r, (0..=n - cs).find(|c| free(&taken, r, *c)).unwrap_or(0)),
                (None, None) => {
                    while col + cs > n || !free(&taken, row, col) {
                        col += 1;
                        if col + cs > n {
                            col = 0;
                            row += 1;
                        }
                    }
                    (row, col)
                }
            };
            while taken.len() < (r + rs).min(20_000) {
                taken.push(vec![false; n]);
            }
            for line in taken.iter_mut().skip(r).take(rs) {
                line[c..c + cs].fill(true);
            }
            spots.push((r, rs, c, cs));
        }
        // Columns: fixed ones first, then what the content needs, then the rest.
        let gaps = gap[1] * (n as f32 - 1.0);
        let mut w = vec![0.0f32; n];
        let mut hi = vec![0.0f32; n];
        let mut fr = vec![0.0f32; n];
        for (i, t) in cols.iter().enumerate() {
            let (mut lo, mut most) = (0.0f32, 0.0f32);
            for (k, p) in kids.iter().zip(&spots) {
                if p.2 == i && p.3 == 1 {
                    let (a, z) = self.outer_minmax(*k);
                    lo = lo.max(a);
                    most = most.max(z);
                }
            }
            match t {
                Track::Size(l) => match l.resolve(cw) {
                    Some(v) => (w[i], hi[i]) = (v, v),
                    None => (w[i], hi[i]) = (lo, most),
                },
                Track::Fr(f) => (w[i], fr[i]) = (lo, *f),
                Track::Between(a, z) => {
                    w[i] = a.resolve(cw).unwrap_or(lo);
                    match z {
                        Ok(z) => hi[i] = z.resolve(cw).unwrap_or(most).max(w[i]),
                        Err(f) => fr[i] = *f,
                    }
                }
            }
        }
        let total = |w: &[f32]| w.iter().sum::<f32>() + gaps;
        let want: f32 = w.iter().zip(&hi).map(|(w, h)| (h - w).max(0.0)).sum();
        let free = (cw - total(&w)).max(0.0);
        if want > 0.0 {
            let k = (free / want).min(1.0);
            for i in 0..n {
                w[i] += (hi[i] - w[i]).max(0.0) * k;
            }
        }
        if fr.iter().any(|f| *f > 0.0) {
            let mut flexible: Vec<usize> = (0..n).filter(|i| fr[*i] > 0.0).collect();
            loop {
                let fixed: f32 = (0..n).filter(|i| !flexible.contains(i)).map(|i| w[i]).sum();
                let sum: f32 = flexible.iter().map(|i| fr[*i]).sum();
                let unit = ((cw - gaps - fixed) / sum.max(1.0)).max(0.0);
                // A column that needs more than its share keeps what it needs.
                let before = flexible.len();
                flexible.retain(|i| w[*i] <= unit * fr[*i] + 0.01);
                if flexible.len() == before {
                    for i in &flexible {
                        w[*i] = unit * fr[*i];
                    }
                    break;
                }
                if flexible.is_empty() {
                    break;
                }
            }
        } else if s.justify == Justify::Start {
            let autos: Vec<usize> = (0..n)
                .filter(|i| matches!(cols[*i], Track::Size(Len::Auto)))
                .collect();
            let free = (cw - total(&w)).max(0.0);
            for i in &autos {
                w[*i] += free / autos.len() as f32;
            }
        }
        let (x0, step) = justify(s.justify, (cw - total(&w)).max(0.0), n);
        let mut xs = Vec::new();
        let mut x = x0;
        for v in &w {
            xs.push(x);
            x += v + gap[1] + step;
        }
        let mut frags = Vec::new();
        for (k, p) in kids.iter().zip(&spots) {
            let ks = self.style(*k);
            let room = xs[p.2 + p.3 - 1] + w[p.2 + p.3 - 1] - xs[p.2];
            let how = ks.justify_self.unwrap_or(s.justify_items);
            let m = self.margin(*k, room);
            let wide =
                how == Cross::Stretch && ks.margin[3] != Len::Auto && ks.margin[1] != Len::Auto;
            let mut f = self.item(
                *k,
                room,
                None,
                Force {
                    shrink: !wide,
                    ..Force::default()
                },
            );
            let left = (room - f.w - m[1] - m[3]).max(0.0);
            f.x = xs[p.2]
                + m[3]
                + match (ks.margin[3], ks.margin[1], how) {
                    (Len::Auto, Len::Auto, _) | (_, _, Cross::Center) => left / 2.0,
                    (Len::Auto, ..) | (_, _, Cross::End) => left,
                    _ => 0.0,
                };
            frags.push((f, *p, m));
        }
        // Rows are as tall as their tallest item.
        let rows = taken.len();
        let mut h = vec![0.0f32; rows];
        for span in [true, false] {
            for (f, p, m) in &frags {
                let need = f.h + m[0] + m[2];
                if span == (p.1 == 1) {
                    let end = (p.0 + p.1).min(rows);
                    let have: f32 = h[p.0..end].iter().sum::<f32>() + gap[0] * (p.1 as f32 - 1.0);
                    if need > have {
                        h[end - 1] += need - have;
                    }
                }
            }
        }
        let mut fr = vec![0.0; rows];
        for (i, t) in set_rows.iter().enumerate().take(rows) {
            match t {
                Track::Size(l) => {
                    if let Some(v) = l
                        .resolve(ch.unwrap_or(0.0))
                        .filter(|_| !l.is_pct() || ch.is_some())
                    {
                        h[i] = v
                    }
                }
                Track::Between(l, max) => {
                    h[i] = h[i].max(l.fixed().unwrap_or(0.0));
                    if let Err(f) = max {
                        fr[i] = *f;
                    }
                }
                Track::Fr(f) => fr[i] = *f,
            }
        }
        let row_gaps = gap[0] * (rows as f32 - 1.0).max(0.0);
        if let Some(ch) = ch {
            let free = (ch - row_gaps - h.iter().sum::<f32>()).max(0.0);
            let sum: f32 = fr.iter().sum();
            for i in 0..rows {
                h[i] += if sum > 0.0 {
                    free * fr[i] / sum
                } else if set_rows.is_empty() && s.align_items == Cross::Stretch {
                    free / rows as f32
                } else {
                    0.0
                };
            }
        }
        let mut ys = Vec::new();
        let mut y = 0.0;
        for v in &h {
            ys.push(y);
            y += v + gap[0];
        }
        for (mut f, p, m) in frags {
            let ks = self.style(f.of);
            let end = (p.0 + p.1).min(rows) - 1;
            let room = ys[end] + h[end] - ys[p.0] - m[0] - m[2];
            let how = ks.align_self.unwrap_or(s.align_items);
            if how == Cross::Stretch && ks.height == Len::Auto && ks.aspect.is_none() {
                self.stretch(&mut f, cw, room, None);
            }
            f.y = ys[p.0]
                + m[0]
                + match how {
                    Cross::Center => (room - f.h) / 2.0,
                    Cross::End => room - f.h,
                    _ => 0.0,
                };
            if out.baseline.is_none() {
                out.baseline = f.baseline.map(|l| l + f.y);
            }
            out.kids.push(f);
        }
        h.iter().sum::<f32>() + row_gaps
    }

    // -------------------------------------------------------------- tables

    fn table_grid(&self, b: usize) -> Table {
        let mut t = Table::default();
        let mut groups: Vec<(Option<usize>, Vec<usize>)> = Vec::new();
        for &k in &self.boxes[b].kids {
            match self.style(k).display {
                Display::Caption => t.captions.push(k),
                Display::Column => {}
                Display::Row => groups.push((Some(k), self.boxes[k].kids.clone())),
                Display::RowGroup => {
                    for &r in &self.boxes[k].kids {
                        if self.style(r).display == Display::Row {
                            groups.push((Some(r), self.boxes[r].kids.clone()));
                        } else {
                            groups.push((None, vec![r]));
                        }
                    }
                }
                _ if self.style(k).is_out_of_flow() => {}
                Display::Cell => match groups.last_mut() {
                    Some((None, cells)) => cells.push(k),
                    _ => groups.push((None, vec![k])),
                },
                _ => groups.push((None, vec![k])),
            }
        }
        // How many more rows each column is taken by a cell from above.
        let mut busy: Vec<usize> = Vec::new();
        for (r, (row, cells)) in groups.iter().enumerate() {
            t.rows.push(*row);
            let mut c = 0;
            for &k in cells {
                while busy.get(c).is_some_and(|n| *n > 0) {
                    c += 1;
                }
                let span = self.spans(k);
                let span = (span.0.min(groups.len() - r), span.1);
                if busy.len() < c + span.1 {
                    busy.resize(c + span.1, 0);
                }
                busy[c..c + span.1].fill(span.0);
                t.cells.push(TableCell {
                    of: k,
                    row: r,
                    col: c,
                    rows: span.0,
                    cols: span.1,
                });
                c += span.1;
            }
            busy.iter_mut().for_each(|n| *n = n.saturating_sub(1));
        }
        t.cols.resize(busy.len(), Column::default());
        for single in [true, false] {
            for cell in &t.cells {
                if (cell.cols == 1) != single {
                    continue;
                }
                let cs = self.style(cell.of);
                let (min, max) = self.minmax(cell.of);
                let cols = &mut t.cols[cell.col..cell.col + cell.cols];
                if single {
                    let c = &mut cols[0];
                    c.min = c.min.max(min);
                    c.max = c.max.max(max);
                    if let Len::Val { pct, .. } = cs.width {
                        if pct > 0.0 {
                            c.pct = c.pct.max(pct);
                        } else {
                            c.fixed = true;
                        }
                    }
                } else {
                    let n = cols.len() as f32;
                    let sum = |f: fn(&Column) -> f32, c: &[Column]| c.iter().map(f).sum::<f32>();
                    let weight = sum(|c| c.max, cols).max(1.0);
                    let more = (max - sum(|c| c.max, cols)).max(0.0);
                    let least = (min - sum(|c| c.min, cols)).max(0.0);
                    for c in cols.iter_mut() {
                        let part = if weight > 1.0 {
                            c.max / weight
                        } else {
                            1.0 / n
                        };
                        c.min += least * part;
                        c.max = (c.max + more * part).max(c.min);
                    }
                }
            }
        }
        t
    }

    fn spans(&self, k: usize) -> (usize, usize) {
        let p = &self.boxes[k].style.place;
        (p[0].span.clamp(1, 1000), p[1].span.clamp(1, 1000))
    }

    fn table(&self, b: usize, cw: f32, ch: Option<f32>, out: &mut Frag) -> f32 {
        let s = self.style(b);
        let mut t = self.table_grid(b);
        let n = t.cols.len();
        let sp = if s.collapse { 0.0 } else { s.border_spacing };
        let avail = (cw - t.extra(self, b)).max(0.0);
        if s.fixed_table && s.width != Len::Auto {
            for c in &mut t.cols {
                if !c.fixed {
                    (c.min, c.max) = (0.0, 1.0);
                }
            }
        }
        // Percentages first, then between the least and the most, then the rest.
        let mut w: Vec<f32> = t
            .cols
            .iter()
            .map(|c| {
                if c.pct > 0.0 {
                    c.min.max(c.pct * avail)
                } else {
                    c.min
                }
            })
            .collect();
        let sum: f32 = w.iter().sum();
        if sum > avail && t.cols.iter().any(|c| c.pct > 0.0) {
            let least: f32 = t.cols.iter().map(|c| c.min).sum();
            let k = ((avail - least) / (sum - least).max(0.01)).clamp(0.0, 1.0);
            for (w, c) in w.iter_mut().zip(&t.cols) {
                *w = c.min + (*w - c.min) * k;
            }
        }
        let want: Vec<f32> = w
            .iter()
            .zip(&t.cols)
            .map(|(w, c)| {
                if c.pct > 0.0 {
                    0.0
                } else {
                    (c.max - w).max(0.0)
                }
            })
            .collect();
        let sum_want: f32 = want.iter().sum();
        let free = (avail - w.iter().sum::<f32>()).max(0.0);
        if sum_want > 0.0 {
            let k = (free / sum_want).min(1.0);
            w.iter_mut().zip(&want).for_each(|(w, d)| *w += d * k);
        }
        let free = (avail - w.iter().sum::<f32>()).max(0.0);
        if free > 0.01 && n > 0 {
            let mut take: Vec<usize> = (0..n)
                .filter(|i| !t.cols[*i].fixed && t.cols[*i].pct == 0.0)
                .collect();
            if take.is_empty() {
                take = (0..n).collect();
            }
            let sum: f32 = take.iter().map(|i| t.cols[*i].max.max(1.0)).sum();
            for i in take {
                w[i] += free * t.cols[i].max.max(1.0) / sum;
            }
        }
        let mut xs = vec![sp];
        for v in &w {
            xs.push(xs[xs.len() - 1] + v + sp);
        }
        let mut y = 0.0;
        for &c in &t.captions {
            let mut f = self.item(
                c,
                cw,
                None,
                Force {
                    w: Some(cw),
                    ..Force::default()
                },
            );
            f.y = y;
            y += f.h;
            out.kids.push(f);
        }
        let rows = t.rows.len();
        let mut h = vec![0.0f32; rows];
        for (i, r) in t.rows.iter().enumerate() {
            if let Some(v) = r.and_then(|r| self.style(r).height.fixed()) {
                h[i] = v;
            }
        }
        let mut frags: Vec<(Frag, usize)> = t
            .cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let cell_w = xs[c.col + c.cols] - sp - xs[c.col];
                let mut f = self.item(
                    c.of,
                    cell_w,
                    None,
                    Force {
                        w: Some(cell_w),
                        ..Force::default()
                    },
                );
                f.x = xs[c.col];
                (f, i)
            })
            .collect();
        for single in [true, false] {
            for (f, i) in &frags {
                let c = &t.cells[*i];
                if (c.rows == 1) == single {
                    let have: f32 =
                        h[c.row..c.row + c.rows].iter().sum::<f32>() + sp * (c.rows as f32 - 1.0);
                    if f.h > have {
                        h[c.row + c.rows - 1] += f.h - have;
                    }
                }
            }
        }
        let total = y + h.iter().sum::<f32>() + sp * (rows as f32 + 1.0);
        if let Some(extra) = ch.map(|ch| ch - total).filter(|e| *e > 0.0 && rows > 0) {
            let sum: f32 = h.iter().sum::<f32>().max(1.0);
            h.iter_mut().for_each(|v| *v += extra * (*v / sum));
        }
        let mut ys = vec![y + if rows > 0 { sp } else { 0.0 }];
        for v in &h {
            ys.push(ys[ys.len() - 1] + v + sp);
        }
        for (i, r) in t.rows.iter().enumerate() {
            if let Some(r) = r {
                // Only for its background, and to find it by name.
                let mut f = frag(*r, FragKind::Box);
                (f.x, f.y, f.w, f.h) = (sp, ys[i], cw - 2.0 * sp, h[i]);
                out.kids.push(f);
            }
        }
        for (f, i) in &mut frags {
            let c = &t.cells[*i];
            let cs = self.style(c.of);
            let room = ys[c.row + c.rows] - sp - ys[c.row];
            let down = match cs.valign {
                VAlign::Middle => (room - f.h) / 2.0,
                VAlign::Bottom => room - f.h,
                _ => 0.0,
            }
            .max(0.0);
            for k in &mut f.kids {
                k.y += down;
            }
            f.h = room;
            f.y = ys[c.row];
            if out.baseline.is_none() {
                out.baseline = f.baseline.map(|l| l + f.y);
            }
        }
        out.kids.extend(frags.into_iter().map(|f| f.0));
        ys[ys.len() - 1]
    }

    // ------------------------------------------------------------ absolute

    /// Lay out the absolutely positioned boxes that belong to `b`.
    fn place_later(&self, b: usize, out: &mut Frag, root: bool) {
        let mut found = Vec::new();
        find_later(out, 0.0, 0.0, &mut found);
        let e = self.borders(b);
        let (cw, ch) = if root {
            self.view
        } else {
            (out.w - e[1] - e[3], out.h - e[0] - e[2])
        };
        let (ox, oy) = if root { (0.0, 0.0) } else { (e[3], e[0]) };
        let mut next = 0;
        while let Some(&(k, sx, sy)) = found.get(next) {
            next += 1;
            let s = self.style(k);
            if s.position == Position::Fixed && !root {
                // Belongs to the window; keep looking further out.
                let mut f = frag(k, FragKind::Later);
                (f.x, f.y) = (sx, sy);
                out.kids.push(f);
                continue;
            }
            let m = self.margin(k, cw);
            let [t, r, bt, l] = [
                s.inset[0].resolve(ch),
                s.inset[1].resolve(cw),
                s.inset[2].resolve(ch),
                s.inset[3].resolve(cw),
            ];
            let mut force = Force {
                shrink: true,
                ..Force::default()
            };
            if let (Some(l), Some(r), Len::Auto) = (l, r, s.width) {
                let w = (cw - l - r - m[1] - m[3]).max(0.0);
                if !matches!(self.boxes[k].what, What::Replaced(_)) {
                    force.w = Some(self.limit(k, w, Some(cw), 0.0, true));
                }
            }
            if let (Some(t), Some(b), Len::Auto) = (t, bt, s.height) {
                if !matches!(self.boxes[k].what, What::Replaced(_)) {
                    force.h = Some((ch - t - b - m[0] - m[2]).max(0.0));
                }
            }
            let mut f = self.item(k, cw, Some(ch), force);
            let side = |a: Option<f32>,
                        z: Option<f32>,
                        full: f32,
                        size: f32,
                        m: (f32, f32),
                        auto: bool,
                        o: f32,
                        still: f32| match (a, z) {
                (Some(a), Some(z)) if auto => o + a + (full - a - z - size).max(0.0) / 2.0,
                (Some(a), _) => o + a + m.0,
                (None, Some(z)) => o + full - z - size - m.1,
                _ => still + m.0,
            };
            f.x = side(
                l,
                r,
                cw,
                f.w,
                (m[3], m[1]),
                s.margin[3] == Len::Auto && s.margin[1] == Len::Auto,
                ox,
                sx,
            );
            f.y = side(
                t,
                bt,
                ch,
                f.h,
                (m[0], m[2]),
                s.margin[0] == Len::Auto && s.margin[2] == Len::Auto,
                oy,
                sy,
            );
            // What is fixed to the window may be inside of it.
            let (x, y) = (f.x, f.y);
            find_later(&mut f, x, y, &mut found);
            out.kids.push(f);
        }
    }
}

/// Form controls line up by their text although they hide what does not fit.
fn is_control(node: Option<Id>, s: &Style) -> bool {
    node.is_some() && s.border_box && s.space == Space::NoWrap
}

fn find_later(f: &mut Frag, x: f32, y: f32, out: &mut Vec<(usize, f32, f32)>) {
    f.kids.retain_mut(|k| {
        if k.kind == FragKind::Later {
            out.push((k.of, x + k.x, y + k.y));
            return false;
        }
        find_later(k, x + k.x, y + k.y, out);
        true
    });
}

/// Where the first item starts, and the extra space between items.
fn justify(how: Justify, free: f32, n: usize) -> (f32, f32) {
    let n = n as f32;
    match how {
        Justify::Start => (0.0, 0.0),
        Justify::Center => (free / 2.0, 0.0),
        Justify::End => (free, 0.0),
        Justify::Between if n > 1.0 => (0.0, free / (n - 1.0)),
        Justify::Between => (0.0, 0.0),
        Justify::Around => (free / n / 2.0, free / n),
        Justify::Evenly => (free / (n + 1.0), free / (n + 1.0)),
    }
}

#[derive(Default)]
struct Table {
    captions: Vec<usize>,
    rows: Vec<Option<usize>>,
    cells: Vec<TableCell>,
    cols: Vec<Column>,
}

struct TableCell {
    of: usize,
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
}

#[derive(Default, Clone, Copy)]
struct Column {
    min: f32,
    max: f32,
    pct: f32,
    fixed: bool,
}

impl Table {
    /// The space between and around the columns.
    fn extra(&self, l: &Layout, b: usize) -> f32 {
        let s = l.style(b);
        if s.collapse || self.cols.is_empty() {
            0.0
        } else {
            s.border_spacing * (self.cols.len() as f32 + 1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::page::{render, View};
    use crate::scene::{Rect, Scene, Shape};

    const BASE: &str =
        "<!doctype html><style>*{margin:0;padding:0}body{font:10px/20px Arial}</style>";

    fn page(html: &str) -> Scene {
        render(
            &format!("{BASE}{html}"),
            "https://a.test/",
            View {
                width: 400.0,
                height: 300.0,
                dark: false,
            },
        )
    }

    /// Where the box with this background colour is.
    fn at(s: &Scene, c: [u8; 3]) -> (f32, f32, f32, f32) {
        s.draws
            .iter()
            .find(|d| matches!(d.shape, Shape::Fill(f) if f[..3] == c))
            .map(|d| {
                let Rect { x, y, w, h } = d.at;
                (x.round(), y.round(), w.round(), h.round())
            })
            .unwrap_or_else(|| panic!("no {c:?}"))
    }

    const R: [u8; 3] = [255, 0, 0];
    const B: [u8; 3] = [0, 0, 255];

    fn texts(s: &Scene) -> Vec<(String, f32, f32)> {
        s.draws
            .iter()
            .filter_map(|d| match &d.shape {
                Shape::Text { text, .. } => Some((text.clone(), d.at.x.round(), d.at.y.round())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn blocks_and_margins() {
        let s = page("<div style='margin:10px 0'><div style='margin:30px auto;width:50%;height:10px;padding:5px;background:red'></div></div><div style='margin-top:20px;height:5px;background:blue'></div>");
        assert_eq!(at(&s, R), (95.0, 30.0, 210.0, 20.0));
        assert_eq!(at(&s, B), (0.0, 80.0, 400.0, 5.0));
    }

    #[test]
    fn floats_move_text_aside() {
        let s = page("<div style='float:left;width:100px;height:30px;background:red'></div><div style='float:right;width:50px;height:10px;background:blue'></div>a<br>b<br>c<p style='clear:both'>d");
        assert_eq!(at(&s, B), (350.0, 0.0, 50.0, 10.0));
        let t = texts(&s);
        let x: Vec<f32> = t.iter().map(|t| t.1).collect();
        assert_eq!(x, [100.0, 100.0, 0.0, 0.0]);
    }

    #[test]
    fn flexbox() {
        let s = page("<div style='display:flex;gap:20px;align-items:center;height:40px'><b style='flex:1;height:10px;background:red'></b><i style='flex:2;background:blue;height:20px'></i><u style='width:80px'></u></div>");
        assert_eq!(at(&s, R), (0.0, 15.0, 93.0, 10.0));
        assert_eq!(at(&s, B), (113.0, 10.0, 187.0, 20.0));
        let s = page("<div style='display:flex;justify-content:space-between;flex-wrap:wrap'><p style='width:150px;height:10px;background:red'></p><p style='width:150px;height:30px;background:blue'></p><p style='width:150px'>x</p></div>");
        assert_eq!(at(&s, B), (250.0, 0.0, 150.0, 30.0));
        assert_eq!(at(&s, R).3, 10.0);
        assert_eq!(texts(&s)[0].1, 0.0);
    }

    #[test]
    fn grids() {
        let s = page("<div style='display:grid;grid-template-columns:100px repeat(2,1fr);gap:10px'><p>a<p style='grid-column:span 2;background:red'>b<p><p style='background:blue'>c</div>");
        assert_eq!(at(&s, R), (110.0, 0.0, 290.0, 20.0));
        assert_eq!(at(&s, B), (110.0, 30.0, 140.0, 20.0));
        let s = page("<div style='display:grid;grid-template-areas:\"h h\" \"m s\";grid-template-columns:1fr 60px'><p style='grid-area:s;background:red'>s<p style='grid-area:h'>h<p style='grid-area:m;background:blue'>m</div>");
        assert_eq!(at(&s, R), (340.0, 20.0, 60.0, 20.0));
        assert_eq!(at(&s, B), (0.0, 20.0, 340.0, 20.0));
    }

    #[test]
    fn tables() {
        let s = page("<table style='width:400px;border-spacing:0'><tr><td width=100 rowspan=2 style='background:red'>a<td>b<td width=25%>c<tr><td colspan=2 style='background:blue'>d</table>");
        assert_eq!(at(&s, R), (0.0, 0.0, 100.0, 40.0));
        assert_eq!(at(&s, B), (100.0, 20.0, 300.0, 20.0));
    }

    #[test]
    fn absolute_positions() {
        let s = page("<div style='position:relative;margin-left:50px;width:200px;height:100px'><p style='height:10px'></p><div><i style='position:absolute;right:10px;bottom:0;width:20px;height:20px;background:red'></i><i style='position:absolute;inset:0 50% 0 0;background:blue'></i></div></div>");
        assert_eq!(at(&s, R), (220.0, 80.0, 20.0, 20.0));
        assert_eq!(at(&s, B), (50.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn text_wraps_and_joins() {
        let s = page("<div style='width:60px'>one two <b>thr</b>ee <span>four</span></div><p style='text-align:right'>x</p><pre>a\n  b</pre>");
        let t = texts(&s);
        // Without fonts every letter has the same width; the order still holds.
        assert!(t.iter().any(|t| t.0 == "  b"), "{t:?}");
        let y = |w: &str| t.iter().find(|t| t.0.starts_with(w)).unwrap().2;
        assert_eq!(y("thr"), y("ee"));
        assert!(y("four") >= y("thr") && y("thr") > y("one"));
        assert!(t.iter().find(|t| t.0 == "x").unwrap().1 > 380.0);
    }

    #[test]
    fn finds_text_across_elements() {
        let s = page("<p>Hello <b>big</b> world. Hello</p>");
        assert_eq!(s.find("hello").len(), 2);
        assert_eq!(s.find("O BIG w").len(), 1);
        assert!(s.find("nothing").is_empty());
    }

    #[test]
    fn deep_pages_are_laid_out_in_time() {
        let t = std::time::Instant::now();
        let run = || {
            for open in [
                "<div style='display:flex'>",
                "<table><tr><td>",
                "<div style='display:grid;height:100%'>",
                "<span><div>",
                "<div style='float:left'>",
                "<li>",
            ] {
                page(&format!("{}x", open.repeat(600)));
            }
        };
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(128 << 20)
                .spawn_scoped(s, run)
                .unwrap();
        });
        assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
    }
}
