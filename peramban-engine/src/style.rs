//! Works out the final style of every element.

use crate::css::{self, split, words, Decl, Matcher, Media, PseudoEl, Sheet};
use crate::dom::{Dom, Id};
use std::collections::HashMap;
use std::rc::Rc;

/// Red, green, blue, opacity.
pub type Color = [u8; 4];
pub const CLEAR: Color = [0, 0, 0, 0];

/// `px + pct * base`, kept between two limits. Covers lengths, percentages,
/// `calc()`, `min()`, `max()` and `clamp()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
    Auto,
    /// As wide as the content.
    Fit,
    Val {
        px: f32,
        pct: f32,
        min: f32,
        max: f32,
    },
}

impl Len {
    pub const ZERO: Len = Len::px(0.0);

    pub const fn px(px: f32) -> Len {
        Len::Val {
            px,
            pct: 0.0,
            min: f32::NEG_INFINITY,
            max: f32::INFINITY,
        }
    }

    pub fn resolve(self, base: f32) -> Option<f32> {
        match self {
            Len::Val { px, pct, min, max } => Some((px + pct * base).min(max).max(min)),
            _ => None,
        }
    }

    pub fn or_zero(self, base: f32) -> f32 {
        self.resolve(base).unwrap_or(0.0)
    }

    pub fn is_pct(self) -> bool {
        matches!(self, Len::Val { pct, .. } if pct != 0.0)
    }

    /// The value when it does not depend on the surroundings.
    pub fn fixed(self) -> Option<f32> {
        (!self.is_pct()).then(|| self.resolve(0.0)).flatten()
    }
}

macro_rules! keywords {
    ($name:ident { $($v:ident = $($s:literal)|+),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($v),+ }
        impl $name {
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($($s)|+ => Some(Self::$v),)+ _ => None }
            }
        }
    };
}

keywords!(Display {
    None = "none", Block = "block" | "flow-root" | "-webkit-box", Inline = "inline", InlineBlock = "inline-block",
    ListItem = "list-item", Flex = "flex" | "-webkit-flex", InlineFlex = "inline-flex" | "-webkit-inline-box",
    Grid = "grid", InlineGrid = "inline-grid", Table = "table", InlineTable = "inline-table",
    Row = "table-row", RowGroup = "table-row-group" | "table-header-group" | "table-footer-group",
    Cell = "table-cell", Caption = "table-caption", Column = "table-column" | "table-column-group",
    Contents = "contents",
});
keywords!(Position { Static = "static", Relative = "relative", Sticky = "sticky" | "-webkit-sticky", Absolute = "absolute", Fixed = "fixed" });
keywords!(Float { None = "none", Left = "left" | "inline-start", Right = "right" | "inline-end" });
keywords!(Clear { None = "none", Left = "left" | "inline-start", Right = "right" | "inline-end", Both = "both" });
keywords!(Align { Start = "left" | "start" | "justify" | "-webkit-left", Center = "center" | "-webkit-center", End = "right" | "end" | "-webkit-right" });
keywords!(Space { Normal = "normal", Pre = "pre", NoWrap = "nowrap", PreWrap = "pre-wrap" | "break-spaces", PreLine = "pre-line" });
keywords!(Case { None = "none", Upper = "uppercase", Lower = "lowercase", Title = "capitalize" });
keywords!(Justify {
    Start = "flex-start" | "start" | "left" | "normal" | "stretch" | "baseline" | "self-start", Center = "center" | "safe center",
    End = "flex-end" | "end" | "right" | "self-end", Between = "space-between", Around = "space-around", Evenly = "space-evenly",
});
keywords!(Cross {
    Stretch = "stretch" | "normal", Start = "flex-start" | "start" | "self-start" | "left", Center = "center" | "safe center",
    End = "flex-end" | "end" | "self-end" | "right", Baseline = "baseline" | "first baseline",
});
keywords!(Marker { None = "none", Disc = "disc", Circle = "circle", Square = "square", Decimal = "decimal" | "decimal-leading-zero",
    Alpha = "lower-alpha" | "lower-latin", UpperAlpha = "upper-alpha" | "upper-latin", Roman = "lower-roman", UpperRoman = "upper-roman" });
keywords!(Fit { Fill = "fill", Contain = "contain" | "scale-down", Cover = "cover", None = "none" });
keywords!(Family { Sans = "sans-serif" | "arial" | "helvetica" | "helvetica neue" | "liberation sans" | "roboto" | "inter" | "open sans" | "lato",
    Ui = "system-ui" | "segoe ui" | "-apple-system" | "blinkmacsystemfont" | "ui-sans-serif",
    Serif = "serif" | "times" | "times new roman" | "ui-serif" | "cambria" | "garamond" | "palatino",
    Georgia = "georgia", Verdana = "verdana" | "geneva", Tahoma = "tahoma", 
    Mono = "monospace" | "consolas" | "ui-monospace" | "menlo" | "monaco" | "sfmono-regular" | "liberation mono" | "courier" | "courier new" });

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VAlign {
    Baseline,
    Middle,
    Top,
    Bottom,
    Sub,
    Super,
    Shift(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Times(f32),
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Size(Len),
    Fr(f32),
    /// `minmax()`: at least, at most.
    Between(Len, Result<Len, f32>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tracks {
    None,
    List(Vec<Track>),
    /// `repeat(auto-fill, minmax(200px, 1fr))`: how wide at least, and whether
    /// columns without content disappear.
    Fill(Track, bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    Url(String),
    /// Angle in degrees, 0 is upwards; stops from 0 to 1.
    Linear(f32, Vec<(f32, Color)>),
}

#[derive(Clone, Debug)]
pub struct Style {
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub border_box: bool,
    pub width: Len,
    pub height: Len,
    pub min_width: Len,
    pub max_width: Len,
    pub min_height: Len,
    pub max_height: Len,
    pub aspect: Option<f32>,
    /// Top, right, bottom, left, as everywhere below.
    pub margin: [Len; 4],
    pub padding: [Len; 4],
    pub inset: [Len; 4],
    pub border: [f32; 4],
    pub border_on: [bool; 4],
    /// `None` is the text colour.
    pub border_color: [Option<Color>; 4],
    /// From the top left, clockwise.
    pub radius: [Len; 4],
    pub background: Option<Color>,
    pub images: Vec<Paint>,
    pub bg_repeat: bool,
    /// Width and height, or contain/cover.
    pub bg_size: Result<[Len; 2], Fit>,
    pub bg_pos: [Len; 2],
    pub overflow_hidden: bool,
    pub opacity: f32,
    pub z: Option<i32>,
    pub translate: [Len; 2],
    pub valign: VAlign,
    pub underline: bool,
    pub strike: bool,
    pub object_fit: Fit,
    pub content: Option<String>,
    pub clip_text: bool,
    /// Only the shape of this picture is shown, in the background colour.
    pub mask: Option<String>,
    /// For SVG; `Some(None)` is the text colour.
    pub fill: Option<Option<Color>>,
    // flex and grid
    pub column: bool,
    pub reverse: bool,
    pub wrap: bool,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Len,
    pub order: i32,
    pub gap: [Len; 2],
    pub justify: Justify,
    pub justify_items: Cross,
    pub align_items: Cross,
    pub align_self: Option<Cross>,
    pub justify_self: Option<Cross>,
    pub cols: Tracks,
    pub rows: Tracks,
    pub areas: Vec<Vec<String>>,
    /// Row and column: start line, end line, span, or an area name.
    pub place: [Place; 2],
    pub fixed_table: bool,
    // inherited
    pub color: Color,
    pub family: Family,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub line_height: LineHeight,
    pub align: Align,
    /// `<center>` and `align=center` also move blocks.
    pub align_blocks: bool,
    pub indent: Len,
    pub spacing: f32,
    pub space: Space,
    pub case: Case,
    pub marker: Marker,
    pub visible: bool,
    pub clickable: bool,
    pub break_words: bool,
    pub collapse: bool,
    pub border_spacing: f32,
    pub vars: Rc<HashMap<String, String>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub start: Option<i32>,
    pub end: Option<i32>,
    pub span: usize,
    pub area: Option<String>,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            border_box: false,
            width: Len::Auto,
            height: Len::Auto,
            min_width: Len::Auto,
            max_width: Len::Auto,
            min_height: Len::Auto,
            max_height: Len::Auto,
            aspect: None,
            margin: [Len::ZERO; 4],
            padding: [Len::ZERO; 4],
            inset: [Len::Auto; 4],
            border: [3.0; 4],
            border_on: [false; 4],
            border_color: [None; 4],
            radius: [Len::ZERO; 4],
            background: None,
            images: Vec::new(),
            bg_repeat: true,
            bg_size: Ok([Len::Auto; 2]),
            bg_pos: [Len::ZERO; 2],
            overflow_hidden: false,
            opacity: 1.0,
            z: None,
            translate: [Len::ZERO; 2],
            valign: VAlign::Baseline,
            underline: false,
            strike: false,
            object_fit: Fit::Fill,
            content: None,
            clip_text: false,
            mask: None,
            fill: None,
            column: false,
            reverse: false,
            wrap: false,
            grow: 0.0,
            shrink: 1.0,
            basis: Len::Auto,
            order: 0,
            gap: [Len::ZERO; 2],
            justify: Justify::Start,
            justify_items: Cross::Stretch,
            align_items: Cross::Stretch,
            align_self: None,
            justify_self: None,
            cols: Tracks::None,
            rows: Tracks::None,
            areas: Vec::new(),
            place: Default::default(),
            fixed_table: false,
            color: [0, 0, 0, 255],
            family: Family::Serif,
            size: 16.0,
            bold: false,
            italic: false,
            line_height: LineHeight::Normal,
            align: Align::Start,
            align_blocks: false,
            indent: Len::ZERO,
            spacing: 0.0,
            space: Space::Normal,
            case: Case::None,
            marker: Marker::Disc,
            visible: true,
            clickable: true,
            break_words: false,
            collapse: false,
            border_spacing: 2.0,
            vars: Rc::default(),
        }
    }
}

impl Style {
    /// What a child starts with.
    pub fn inherit(&self) -> Style {
        Style {
            color: self.color,
            family: self.family,
            size: self.size,
            bold: self.bold,
            italic: self.italic,
            line_height: self.line_height,
            align: self.align,
            align_blocks: self.align_blocks,
            indent: self.indent,
            spacing: self.spacing,
            space: self.space,
            case: self.case,
            marker: self.marker,
            visible: self.visible,
            clickable: self.clickable,
            break_words: self.break_words,
            collapse: self.collapse,
            border_spacing: self.border_spacing,
            vars: self.vars.clone(),
            ..Style::default()
        }
    }

    pub fn border_width(&self, side: usize) -> f32 {
        if self.border_on[side] {
            self.border[side]
        } else {
            0.0
        }
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }
}

// ------------------------------------------------------------------- values

struct Ctx {
    em: f32,
    rem: f32,
    vw: f32,
    vh: f32,
    dark: bool,
}

fn number(s: &str) -> Option<(f32, &str)> {
    let b = s.as_bytes();
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        i += 1;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) && b.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    let n: f32 = s[..i].parse().ok()?;
    n.is_finite().then_some((n.clamp(-1e7, 1e7), &s[i..]))
}

impl Ctx {
    fn len(&self, s: &str) -> Option<Len> {
        let s = s.trim();
        match s {
            "auto" => return Some(Len::Auto),
            "fit-content"
            | "max-content"
            | "min-content"
            | "-webkit-fit-content"
            | "-moz-fit-content" => return Some(Len::Fit),
            _ => {}
        }
        if s.ends_with(')') {
            return self.func(s, 0).map(|(l, _)| l);
        }
        let (n, unit) = number(s)?;
        if unit.is_empty() && n != 0.0 {
            return None;
        }
        self.unit(n, unit)
    }

    fn unit(&self, n: f32, unit: &str) -> Option<Len> {
        let k = match &*unit.to_ascii_lowercase() {
            "px" | "" => 1.0,
            "em" => self.em,
            "rem" => self.rem,
            "%" => {
                return Some(Len::Val {
                    px: 0.0,
                    pct: n / 100.0,
                    min: f32::NEG_INFINITY,
                    max: f32::INFINITY,
                })
            }
            "vw" | "svw" | "dvw" | "lvw" | "vi" => self.vw / 100.0,
            "vh" | "svh" | "dvh" | "lvh" | "vb" => self.vh / 100.0,
            "vmin" => self.vw.min(self.vh) / 100.0,
            "vmax" => self.vw.max(self.vh) / 100.0,
            "pt" => 4.0 / 3.0,
            "pc" => 16.0,
            "ch" | "ex" => self.em * 0.5,
            "in" => 96.0,
            "cm" => 37.795,
            "mm" => 3.7795,
            _ => return None,
        };
        Some(Len::px(n * k))
    }

    /// A function or bracket; also says whether the result is a plain number.
    fn func(&self, s: &str, depth: usize) -> Option<(Len, bool)> {
        let open = s.find('(')?;
        let inner = s[open + 1..].strip_suffix(')')?;
        if depth > 12 {
            return None;
        }
        let args = || -> Option<Vec<(Len, bool)>> {
            split(inner, b',')
                .into_iter()
                .map(|a| self.sum(a, depth + 1))
                .collect()
        };
        match &*s[..open].trim().to_ascii_lowercase() {
            "" | "calc" | "-webkit-calc" => self.sum(inner, depth + 1),
            "min" => args()?
                .into_iter()
                .reduce(|a, b| (least(a.0, b.0, true), a.1)),
            "max" => args()?
                .into_iter()
                .reduce(|a, b| (least(a.0, b.0, false), a.1)),
            "clamp" => match args()?[..] {
                [lo, mid, hi] => Some((least(least(mid.0, hi.0, true), lo.0, false), mid.1)),
                _ => None,
            },
            "env" => Some((self.len(split(inner, b',').get(1)?)?, false)),
            _ => None,
        }
    }

    fn sum(&self, s: &str, depth: usize) -> Option<(Len, bool)> {
        let mut total: Option<(Len, bool)> = None;
        let mut sign = 1.0;
        let mut term: Vec<&str> = Vec::new();
        let w = words(s);
        for (i, t) in w.iter().enumerate() {
            let op = matches!(*t, "+" | "-");
            if !op {
                term.push(t);
            }
            if op || i + 1 == w.len() {
                let v = self.product(&term.join(" "), depth)?;
                term.clear();
                total = Some(match total {
                    None => (times(v.0, sign), v.1),
                    Some(t) => (add(t.0, times(v.0, sign))?, t.1 && v.1),
                });
                sign = if *t == "-" { -1.0 } else { 1.0 };
            }
        }
        total
    }

    fn product(&self, s: &str, depth: usize) -> Option<(Len, bool)> {
        let mut out: Option<(Len, bool)> = None;
        for (i, part) in split(s, b'*').into_iter().enumerate() {
            for (j, f) in split(part, b'/').into_iter().enumerate() {
                let v = if f.ends_with(')') {
                    self.func(f, depth)?
                } else {
                    let (n, unit) = number(f)?;
                    (self.unit(n, unit)?, unit.is_empty())
                };
                out = Some(match out {
                    None => v,
                    Some(a) if j > 0 => {
                        let by = v.0.fixed().filter(|d| v.1 && *d != 0.0)?;
                        (times(a.0, 1.0 / by), a.1)
                    }
                    Some(a) if i > 0 && v.1 => (times(a.0, v.0.fixed()?), a.1),
                    Some(a) if a.1 => (times(v.0, a.0.fixed()?), v.1),
                    _ => return None,
                });
            }
        }
        out
    }
}

fn times(l: Len, k: f32) -> Len {
    match l {
        Len::Val { px, pct, min, max } => {
            let (a, b) = (min * k, max * k);
            let keep = |v: f32, or: f32| if v.is_nan() { or } else { v };
            Len::Val {
                px: px * k,
                pct: pct * k,
                min: keep(a.min(b), f32::NEG_INFINITY),
                max: keep(a.max(b), f32::INFINITY),
            }
        }
        l => l,
    }
}

fn add(a: Len, b: Len) -> Option<Len> {
    match (a, b) {
        (
            Len::Val {
                px: p,
                pct: q,
                min: m,
                max: n,
            },
            Len::Val { px, pct, min, max },
        ) => {
            // Limits only survive when the other side is a plain length.
            let (min, max) = if pct == 0.0 && min.is_infinite() && max.is_infinite() {
                (m + px, n + px)
            } else if q == 0.0 && m.is_infinite() && n.is_infinite() {
                (min + p, max + p)
            } else {
                (f32::NEG_INFINITY, f32::INFINITY)
            };
            Some(Len::Val {
                px: p + px,
                pct: q + pct,
                min,
                max,
            })
        }
        _ => None,
    }
}

/// The smaller (or larger) of two lengths.
fn least(a: Len, b: Len, smaller: bool) -> Len {
    let (rel, abs) = match (a.fixed(), b.fixed()) {
        (Some(x), Some(y)) => return Len::px(if smaller { x.min(y) } else { x.max(y) }),
        (None, Some(y)) => (a, y),
        (Some(x), None) => (b, x),
        _ => return a,
    };
    match rel {
        Len::Val { px, pct, min, max } => Len::Val {
            px,
            pct,
            min: if smaller { min.min(abs) } else { min.max(abs) },
            max: if smaller { max.min(abs) } else { max.max(abs) },
        },
        l => l,
    }
}

pub fn color(s: &str) -> Option<Color> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let d: Option<Vec<u8>> = h.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect();
        let d = d?;
        return match d.len() {
            3 | 4 => Some([
                d[0] * 17,
                d[1] * 17,
                d[2] * 17,
                d.get(3).map_or(255, |a| a * 17),
            ]),
            6 | 8 => Some([
                d[0] * 16 + d[1],
                d[2] * 16 + d[3],
                d[4] * 16 + d[5],
                if d.len() == 8 { d[6] * 16 + d[7] } else { 255 },
            ]),
            _ => None,
        };
    }
    if let Some((f, rest)) = s.split_once('(') {
        let rest = rest.strip_suffix(')')?;
        let p: Vec<&str> = rest
            .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        let part = |i: usize, full: f32| -> Option<f32> {
            let p = *p.get(i)?;
            if p == "none" {
                return Some(0.0);
            }
            let (n, unit) = number(p)?;
            Some(if unit == "%" { n / 100.0 * full } else { n })
        };
        let a = if p.len() > 3 {
            (part(3, 1.0)?.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        return match f {
            "rgb" | "rgba" => {
                let c = |i| part(i, 255.0).map(|v| v.clamp(0.0, 255.0).round() as u8);
                Some([c(0)?, c(1)?, c(2)?, a])
            }
            "hsl" | "hsla" => {
                let h = part(0, 360.0)?.rem_euclid(360.0);
                let pct = |i| part(i, 100.0).map(|v: f32| (v / 100.0).clamp(0.0, 1.0));
                let (s, l) = (pct(1)?, pct(2)?);
                let k = |n: f32| {
                    let k = (n + h / 30.0) % 12.0;
                    l - s * l.min(1.0 - l) * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
                };
                Some([to(k(0.0)), to(k(8.0)), to(k(4.0)), a])
            }
            "oklch" | "oklab" => {
                let l = part(0, 1.0)?;
                let (x, y) = (part(1, 0.4)?, part(2, 0.4)?);
                let (ca, cb) = if f == "oklch" {
                    let h = y.to_radians();
                    (x * h.cos(), x * h.sin())
                } else {
                    (x, y)
                };
                let cube = |v: f32| v * v * v;
                let lms = [
                    cube(l + 0.396_337_8 * ca + 0.215_803_76 * cb),
                    cube(l - 0.105_561_346 * ca - 0.063_854_17 * cb),
                    cube(l - 0.089_484_18 * ca - 1.291_485_5 * cb),
                ];
                let out = |k: [f32; 3]| {
                    let v = k[0] * lms[0] + k[1] * lms[1] + k[2] * lms[2];
                    to(if v <= 0.003_130_8 {
                        v * 12.92
                    } else {
                        1.055 * v.powf(1.0 / 2.4) - 0.055
                    })
                };
                Some([
                    out([4.076_741_7, -3.307_711_6, 0.230_969_94]),
                    out([-1.268_438, 2.609_757_4, -0.341_319_4]),
                    out([-0.004_196_086_3, -0.703_418_6, 1.707_614_7]),
                    a,
                ])
            }
            _ => None,
        };
    }
    let hex = match &*s {
        "transparent" => return Some(CLEAR),
        "black" | "canvastext" | "buttontext" | "fieldtext" | "windowtext" => 0x000000,
        "white" | "canvas" | "field" | "window" => 0xffffff,
        "red" => 0xff0000,
        "green" => 0x008000,
        "blue" => 0x0000ff,
        "gray" | "grey" | "graytext" => 0x808080,
        "silver" => 0xc0c0c0,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "dimgray" | "dimgrey" => 0x696969,
        "gainsboro" => 0xdcdcdc,
        "whitesmoke" => 0xf5f5f5,
        "buttonface" => 0xefefef,
        "yellow" => 0xffff00,
        "orange" => 0xffa500,
        "darkorange" => 0xff8c00,
        "orangered" => 0xff4500,
        "gold" => 0xffd700,
        "purple" => 0x800080,
        "rebeccapurple" => 0x663399,
        "indigo" => 0x4b0082,
        "violet" => 0xee82ee,
        "magenta" | "fuchsia" => 0xff00ff,
        "pink" => 0xffc0cb,
        "hotpink" => 0xff69b4,
        "deeppink" => 0xff1493,
        "crimson" => 0xdc143c,
        "maroon" => 0x800000,
        "darkred" => 0x8b0000,
        "firebrick" => 0xb22222,
        "tomato" => 0xff6347,
        "coral" => 0xff7f50,
        "salmon" => 0xfa8072,
        "brown" => 0xa52a2a,
        "sienna" => 0xa0522d,
        "chocolate" => 0xd2691e,
        "tan" => 0xd2b48c,
        "beige" => 0xf5f5dc,
        "ivory" => 0xfffff0,
        "linen" => 0xfaf0e6,
        "snow" => 0xfffafa,
        "khaki" => 0xf0e68c,
        "olive" => 0x808000,
        "lime" => 0x00ff00,
        "lightgreen" => 0x90ee90,
        "darkgreen" => 0x006400,
        "forestgreen" => 0x228b22,
        "seagreen" => 0x2e8b57,
        "limegreen" => 0x32cd32,
        "teal" => 0x008080,
        "aqua" | "cyan" => 0x00ffff,
        "turquoise" => 0x40e0d0,
        "navy" => 0x000080,
        "darkblue" => 0x00008b,
        "mediumblue" => 0x0000cd,
        "royalblue" => 0x4169e1,
        "steelblue" => 0x4682b4,
        "cornflowerblue" => 0x6495ed,
        "dodgerblue" => 0x1e90ff,
        "deepskyblue" => 0x00bfff,
        "skyblue" => 0x87ceeb,
        "lightblue" => 0xadd8e6,
        "lightskyblue" => 0x87cefa,
        "aliceblue" => 0xf0f8ff,
        "lavender" => 0xe6e6fa,
        "slategray" | "slategrey" => 0x708090,
        "darkslategray" | "darkslategrey" => 0x2f4f4f,
        "lightyellow" => 0xffffe0,
        "ghostwhite" => 0xf8f8ff,
        "floralwhite" => 0xfffaf0,
        "linktext" => 0x0000ee,
        _ => return None,
    };
    Some([(hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255])
}

/// Replace every `var(--x, fallback)`.
fn substitute(s: &str, vars: &HashMap<String, String>, budget: &mut u32) -> Option<String> {
    let Some(at) = s.find("var(") else {
        return Some(s.to_string());
    };
    if *budget < 20 || s.len() > 20_000 {
        *budget = 0;
        return None;
    }
    *budget -= 20;
    let rest = &s[at + 4..];
    let mut level = 1;
    let end = rest.bytes().position(|b| {
        level += match b {
            b'(' => 1,
            b')' => -1,
            _ => 0,
        };
        level == 0
    })?;
    let inner = &rest[..end];
    let (name, fallback) = match inner.split_once(',') {
        Some((n, f)) => (n.trim(), Some(f)),
        None => (inner.trim(), None),
    };
    let value = vars
        .get(name)
        .and_then(|v| substitute(v, vars, budget))
        .or_else(|| fallback.and_then(|f| substitute(f, vars, budget)))?;
    let tail = substitute(&rest[end + 1..], vars, budget)?;
    let out = format!("{}{value}{tail}", &s[..at]);
    (out.len() <= 20_000).then_some(out)
}

/// `light-dark(a, b)` has a colour for each.
fn pick_scheme(s: &str, dark: bool) -> String {
    let mut s = s.to_string();
    for _ in 0..20 {
        let Some(at) = s.find("light-dark(") else {
            break;
        };
        let inner = &s[at + 11..];
        let mut level = 1;
        let Some(end) = inner.bytes().position(|b| {
            level += i32::from(b == b'(') - i32::from(b == b')');
            level == 0
        }) else {
            break;
        };
        let p = split(&inner[..end], b',');
        let one = p.get(usize::from(dark)).copied().unwrap_or("");
        s = format!("{}{one}{}", &s[..at], &inner[end + 1..]);
    }
    s
}

fn gradient(s: &str) -> Option<Paint> {
    let open = s.find('(')?;
    let name = s[..open].trim_start_matches("-webkit-");
    if !matches!(name, "linear-gradient" | "radial-gradient") {
        return None;
    }
    let args = split(s[open + 1..].strip_suffix(')')?, b',');
    let mut angle = 180.0;
    let mut stops: Vec<(Option<f32>, Color)> = Vec::new();
    for (i, a) in args.iter().enumerate() {
        let w = words(a);
        if let Some(c) = w.first().and_then(|c| color(c)) {
            let at = |p: &&str| number(p).filter(|(_, u)| *u == "%").map(|(n, _)| n / 100.0);
            stops.push((w.get(1).and_then(at), c));
            if let Some(second) = w.get(2).and_then(at) {
                stops.push((Some(second), c));
            }
        } else if i == 0 {
            angle = match a.strip_prefix("to ") {
                Some(t) => match (
                    t.contains("top"),
                    t.contains("bottom"),
                    t.contains("left"),
                    t.contains("right"),
                ) {
                    (true, _, true, _) => 315.0,
                    (true, _, _, true) => 45.0,
                    (_, true, true, _) => 225.0,
                    (_, true, _, true) => 135.0,
                    (true, ..) => 0.0,
                    (_, _, true, _) => 270.0,
                    (_, _, _, true) => 90.0,
                    _ => 180.0,
                },
                None => match number(a) {
                    Some((n, "deg")) => n,
                    Some((n, "turn")) => n * 360.0,
                    Some((n, "rad")) => n.to_degrees(),
                    _ => 180.0,
                },
            };
        } else {
            return None;
        }
    }
    let n = stops.len();
    if n == 0 {
        return None;
    }
    stops[0].0.get_or_insert(0.0);
    stops[n - 1].0.get_or_insert(1.0);
    let mut out = Vec::new();
    for i in 0..n {
        let at = stops[i].0.unwrap_or_else(|| {
            // Spread evenly between the known neighbours.
            let (a, pa) = (0..i)
                .rev()
                .find_map(|j| stops[j].0.map(|p| (j, p)))
                .unwrap_or((0, 0.0));
            let (b, pb) = (i..n)
                .find_map(|j| stops[j].0.map(|p| (j, p)))
                .unwrap_or((n - 1, 1.0));
            pa + (pb - pa) * (i - a) as f32 / (b - a).max(1) as f32
        });
        out.push((at, stops[i].1));
    }
    Some(Paint::Linear(angle, out))
}

fn track(s: &str, cx: &Ctx) -> Option<Track> {
    if let Some(n) = s.strip_suffix("fr") {
        return Some(Track::Fr(n.parse().ok()?));
    }
    if let Some(inner) = s.strip_prefix("minmax(").and_then(|s| s.strip_suffix(')')) {
        let [a, b] = split(inner, b',')[..] else {
            return None;
        };
        let max = match b.strip_suffix("fr") {
            Some(n) => Err(n.parse().ok()?),
            None => Ok(cx.len(b)?),
        };
        return Some(Track::Between(cx.len(a)?, max));
    }
    if s.starts_with("fit-content(") {
        return Some(Track::Size(Len::Auto));
    }
    Some(Track::Size(cx.len(s)?))
}

fn tracks(s: &str, cx: &Ctx) -> Option<Tracks> {
    if s == "none" {
        return Some(Tracks::None);
    }
    let mut out = Vec::new();
    for w in words(s) {
        if w.starts_with('[') {
            continue;
        }
        if let Some(inner) = w.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
            let (n, list) = inner.split_once(',')?;
            let list: Option<Vec<Track>> = words(list)
                .into_iter()
                .filter(|w| !w.starts_with('['))
                .map(|t| track(t, cx))
                .collect();
            let list = list?;
            match n.trim() {
                "auto-fill" => return Some(Tracks::Fill(*list.first()?, false)),
                "auto-fit" => return Some(Tracks::Fill(*list.first()?, true)),
                n => {
                    for _ in 0..n.parse::<usize>().ok()?.min(200) {
                        out.extend(&list);
                    }
                }
            }
        } else {
            out.push(track(w, cx)?);
        }
        if out.len() > 500 {
            return None;
        }
    }
    Some(Tracks::List(out))
}

fn place(s: &str) -> Place {
    let mut p = Place {
        span: 1,
        ..Place::default()
    };
    for (i, side) in s.split('/').map(str::trim).enumerate() {
        if let Some(n) = side.strip_prefix("span") {
            p.span = n.trim().parse().unwrap_or(1).clamp(1, 200);
        } else if let Ok(n) = side.parse::<i32>() {
            let n = n.clamp(-200, 200);
            if i == 0 {
                p.start = Some(n);
            } else {
                p.end = Some(n);
            }
        } else if side != "auto" && i == 0 && !side.is_empty() {
            p.area = Some(side.to_string());
        }
    }
    p
}

/// One to four values for top, right, bottom and left.
fn sides<T: Copy>(v: &[T]) -> Option<[T; 4]> {
    match *v {
        [a] => Some([a; 4]),
        [a, b] => Some([a, b, a, b]),
        [a, b, c] => Some([a, b, c, b]),
        [a, b, c, d] => Some([a, b, c, d]),
        _ => None,
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn logical(name: &str) -> Option<&'static [usize]> {
    Some(match name {
        "top" | "block-start" => &[0],
        "right" | "inline-end" => &[1],
        "bottom" | "block-end" => &[2],
        "left" | "inline-start" => &[3],
        "block" => &[0, 2],
        "inline" => &[1, 3],
        _ => return None,
    })
}

fn border_width(s: &str, cx: &Ctx) -> Option<f32> {
    match s {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        s => cx
            .len(s)?
            .fixed()
            .filter(|w| *w >= 0.0)
            .map(|w| if w > 0.0 { w.max(1.0) } else { 0.0 }),
    }
}

fn border_style(s: &str) -> Option<bool> {
    match s {
        "none" | "hidden" => Some(false),
        "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
            Some(true)
        }
        _ => None,
    }
}

impl Style {
    fn font_family(&mut self, s: &str) {
        for f in split(s, b',') {
            if let Some(f) = Family::parse(&css::unquote(f).to_ascii_lowercase()) {
                self.family = f;
                return;
            }
        }
    }

    fn font_size(&mut self, s: &str, parent: f32, cx: &Ctx) -> Option<()> {
        let size = match s {
            "xx-small" => 9.0,
            "x-small" => 10.0,
            "small" => 13.0,
            "medium" => 16.0,
            "large" => 18.0,
            "x-large" => 24.0,
            "xx-large" => 32.0,
            "xxx-large" => 48.0,
            "smaller" => parent / 1.2,
            "larger" => parent * 1.2,
            s => Ctx { em: parent, ..*cx }.len(s)?.resolve(parent)?,
        };
        self.size = size.clamp(0.0, 1000.0);
        Some(())
    }

    fn apply(&mut self, d: &Decl, value: &str, parent: &Style, cx: &Ctx) -> Option<()> {
        let v = value.trim();
        let low = v.to_ascii_lowercase();
        if matches!(
            &*low,
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
        ) {
            self.reset(&d.name, &low, parent);
            return Some(());
        }
        let l = &*low;
        let pair = |k: &str| -> Option<[Len; 2]> {
            let w = words(k);
            let a = cx.len(w.first()?)?;
            Some([a, w.get(1).and_then(|b| cx.len(b)).unwrap_or(a)])
        };
        let size = |k: &str| match k {
            "none" => Some(Len::Auto),
            k => cx.len(k).filter(|l| l.fixed().is_none_or(|v| v >= 0.0)),
        };
        match &*d.name {
            "display" => {
                self.display = match l {
                    "inline flex" => Display::InlineFlex,
                    "block flow" | "block flow-root" => Display::Block,
                    l => Display::parse(l)?,
                }
            }
            "position" => self.position = Position::parse(l)?,
            "float" => self.float = Float::parse(l)?,
            "clear" => self.clear = Clear::parse(l)?,
            "box-sizing" => self.border_box = l == "border-box",
            "width" | "inline-size" => self.width = size(l)?,
            "height" | "block-size" => self.height = size(l)?,
            "min-width" | "min-inline-size" => self.min_width = size(l)?,
            "max-width" | "max-inline-size" => self.max_width = size(l)?,
            "min-height" | "min-block-size" => self.min_height = size(l)?,
            "max-height" | "max-block-size" => self.max_height = size(l)?,
            "aspect-ratio" => {
                let mut p = l
                    .trim_start_matches("auto")
                    .split('/')
                    .filter_map(|p| p.trim().parse::<f32>().ok());
                let a = p.next()?;
                self.aspect = Some(a / p.next().unwrap_or(1.0)).filter(|r| *r > 0.0);
            }
            "margin" | "padding" | "inset" => {
                let list: Option<Vec<Len>> = words(l).iter().map(|w| cx.len(w)).collect();
                let s = sides(&list?)?;
                match &*d.name {
                    "margin" => self.margin = s,
                    "padding" => self.padding = s,
                    _ => self.inset = s,
                }
            }
            "top" | "right" | "bottom" | "left" => {
                self.inset[SIDES.iter().position(|s| *s == d.name)?] = cx.len(l)?
            }
            n if n.starts_with("margin-")
                || n.starts_with("padding-")
                || n.starts_with("inset-") =>
            {
                let (what, side) = n.split_once('-')?;
                let which = logical(side)?;
                let p = pair(l)?;
                let to = match what {
                    "margin" => &mut self.margin,
                    "padding" => &mut self.padding,
                    _ => &mut self.inset,
                };
                for (i, s) in which.iter().enumerate() {
                    // The start of a line is its left side, which is listed last.
                    to[*s] = p[if which == [1, 3] { 1 - i } else { i }];
                }
            }
            "border-collapse" => self.collapse = l == "collapse",
            "border-spacing" => self.border_spacing = cx.len(words(l).first()?)?.fixed()?,
            "border-radius" => {
                let list: Option<Vec<Len>> = words(l.split('/').next()?)
                    .iter()
                    .map(|w| cx.len(w))
                    .collect();
                self.radius = sides(&list?)?;
            }
            "border-top-left-radius" | "border-start-start-radius" => self.radius[0] = pair(l)?[0],
            "border-top-right-radius" | "border-start-end-radius" => self.radius[1] = pair(l)?[0],
            "border-bottom-right-radius" | "border-end-end-radius" => self.radius[2] = pair(l)?[0],
            "border-bottom-left-radius" | "border-end-start-radius" => self.radius[3] = pair(l)?[0],
            "border-width" => {
                let w: Option<Vec<f32>> = words(l).iter().map(|w| border_width(w, cx)).collect();
                self.border = sides(&w?)?;
            }
            "border-style" => {
                let w: Option<Vec<bool>> = words(l).iter().map(|w| border_style(w)).collect();
                self.border_on = sides(&w?)?;
            }
            "border-color" => {
                let w: Option<Vec<Option<Color>>> =
                    words(l).iter().map(|w| border_color(w)).collect();
                self.border_color = sides(&w?)?;
            }
            n if n == "border" || n.starts_with("border-") => {
                let rest = n
                    .strip_prefix("border")
                    .unwrap_or("")
                    .trim_start_matches('-');
                let (side, what) = ["-width", "-style", "-color"]
                    .iter()
                    .find_map(|w| rest.strip_suffix(w).map(|s| (s, *w)))
                    .unwrap_or((rest, ""));
                let which: &[usize] = if side.is_empty() {
                    &[0, 1, 2, 3]
                } else {
                    logical(side)?
                };
                let (mut w, mut on, mut c) = (3.0, false, None);
                for p in words(l) {
                    if let Some(x) = border_style(p).filter(|_| what != "-width") {
                        on = x;
                    } else if let Some(x) = border_width(p, cx) {
                        w = x;
                    } else {
                        c = border_color(p)?;
                    }
                }
                for s in which {
                    if matches!(what, "" | "-width") {
                        self.border[*s] = w;
                    }
                    if matches!(what, "" | "-style") {
                        self.border_on[*s] = on;
                    }
                    if matches!(what, "" | "-color") {
                        self.border_color[*s] = c;
                    }
                }
            }
            "background" => self.background_shorthand(v, cx)?,
            "background-color" => {
                self.background = if l == "currentcolor" {
                    Some(self.color)
                } else {
                    Some(color(l)?)
                }
            }
            "background-image" => {
                self.images = split(v, b',')
                    .into_iter()
                    .filter_map(|p| css::url_of(p).map(Paint::Url).or_else(|| gradient(p)))
                    .collect()
            }
            "background-repeat" => self.bg_repeat = !l.starts_with("no-repeat"),
            "background-size" => self.bg_size = bg_size(split(l, b',').first()?, cx)?,
            "background-position" => self.bg_pos = bg_pos(split(l, b',').first()?, cx)?,
            "background-clip" | "-webkit-background-clip" => self.clip_text = l == "text",
            "overflow" | "overflow-x" | "overflow-y" => {
                self.overflow_hidden = !l.starts_with("visible")
            }
            "opacity" => {
                let (n, u) = number(l)?;
                self.opacity = (if u == "%" { n / 100.0 } else { n }).clamp(0.0, 1.0);
            }
            "z-index" => {
                self.z = if l == "auto" {
                    None
                } else {
                    Some(l.parse().ok()?)
                }
            }
            "transform" | "translate" => self.transform(&d.name, l, cx),
            "vertical-align" => {
                self.valign = match l {
                    "baseline" => VAlign::Baseline,
                    "middle" => VAlign::Middle,
                    "top" | "text-top" => VAlign::Top,
                    "bottom" | "text-bottom" => VAlign::Bottom,
                    "sub" => VAlign::Sub,
                    "super" => VAlign::Super,
                    l => VAlign::Shift(cx.len(l)?.or_zero(self.size * 1.2)),
                }
            }
            "text-decoration" | "text-decoration-line" => {
                self.underline = l.contains("underline");
                self.strike = l.contains("line-through");
            }
            "object-fit" => self.object_fit = Fit::parse(l)?,
            "content" => self.content = content(v),
            "flex-direction" => {
                self.column = l.starts_with("column");
                self.reverse = l.ends_with("reverse");
            }
            "flex-wrap" => self.wrap = l != "nowrap",
            "flex-flow" => {
                for w in words(l) {
                    match w {
                        "wrap" | "wrap-reverse" => self.wrap = true,
                        "nowrap" => self.wrap = false,
                        w => {
                            self.column = w.starts_with("column");
                            self.reverse = w.ends_with("reverse");
                        }
                    }
                }
            }
            "flex" => {
                let (g, s, b) = match l {
                    "none" => (0.0, 0.0, Len::Auto),
                    "auto" => (1.0, 1.0, Len::Auto),
                    l => {
                        let (mut nums, mut basis) = (Vec::new(), None);
                        for w in words(l) {
                            match number(w) {
                                Some((n, "")) if nums.len() < 2 => nums.push(n),
                                _ => basis = Some(cx.len(w)?),
                            }
                        }
                        (
                            nums.first().copied().unwrap_or(1.0),
                            nums.get(1).copied().unwrap_or(1.0),
                            basis.unwrap_or(Len::ZERO),
                        )
                    }
                };
                (self.grow, self.shrink, self.basis) = (g.max(0.0), s.max(0.0), b);
            }
            "flex-grow" => self.grow = number(l)?.0.max(0.0),
            "flex-shrink" => self.shrink = number(l)?.0.max(0.0),
            "flex-basis" => {
                self.basis = if l == "content" {
                    Len::Auto
                } else {
                    cx.len(l)?
                }
            }
            "order" => self.order = l.parse().ok()?,
            "gap" | "grid-gap" => self.gap = pair(l)?,
            "row-gap" | "grid-row-gap" => self.gap[0] = cx.len(l)?,
            "column-gap" | "grid-column-gap" => self.gap[1] = cx.len(l)?,
            "justify-content" => self.justify = Justify::parse(l)?,
            "justify-items" => self.justify_items = Cross::parse(l)?,
            "align-items" => self.align_items = Cross::parse(l)?,
            "align-self" => self.align_self = if l == "auto" { None } else { Cross::parse(l) },
            "justify-self" => self.justify_self = if l == "auto" { None } else { Cross::parse(l) },
            "place-items" => {
                let w = words(l);
                self.align_items = Cross::parse(w.first()?)?;
                self.justify_items = Cross::parse(w.last()?)?;
            }
            "place-content" => self.justify = Justify::parse(words(l).last()?)?,
            "grid-template-columns" => self.cols = tracks(l, cx)?,
            "grid-template-rows" => self.rows = tracks(l, cx)?,
            "grid-template-areas" => {
                self.areas = words(v)
                    .iter()
                    .map(|r| {
                        css::unquote(r)
                            .split_whitespace()
                            .map(str::to_string)
                            .collect()
                    })
                    .collect()
            }
            "grid-template" => {
                let (r, c) = l.split_once('/')?;
                if !r.contains('"') {
                    self.rows = tracks(r.trim(), cx)?;
                }
                self.cols = tracks(c.trim(), cx)?;
            }
            "grid-area" => {
                let p: Vec<&str> = v.split('/').collect();
                if p.len() == 1 {
                    self.place = [place(v), place(v)];
                } else {
                    let at = |a: usize, b: usize| {
                        place(&format!(
                            "{}/{}",
                            p.get(a).unwrap_or(&"auto"),
                            p.get(b).unwrap_or(&"auto")
                        ))
                    };
                    self.place = [at(0, 2), at(1, 3)];
                }
            }
            "grid-row" => self.place[0] = place(v),
            "grid-column" => self.place[1] = place(v),
            "grid-row-start" | "grid-column-start" | "grid-row-end" | "grid-column-end" => {
                let to = &mut self.place[usize::from(d.name.contains("column"))];
                let p = place(l);
                to.span = p.span.max(to.span);
                if d.name.ends_with("start") {
                    to.start = p.start;
                } else {
                    to.end = p.start;
                }
            }
            "fill" if l != "none" => self.fill = Some(border_color(l)?),
            "table-layout" => self.fixed_table = l == "fixed",
            "color" => {
                if l != "currentcolor" {
                    self.color = color(l)?
                }
            }
            "font-family" => self.font_family(v),
            "font-size" => self.font_size(l, parent.size, cx)?,
            "font-weight" => {
                self.bold = match l {
                    "bold" | "bolder" => true,
                    "normal" | "lighter" => false,
                    l => number(l)?.0 >= 600.0,
                }
            }
            "font-style" => self.italic = l != "normal",
            "font" => self.font_shorthand(v, parent, cx)?,
            "line-height" => self.line_height = self.parse_line_height(l, cx)?,
            "text-align" => {
                self.align = Align::parse(l)?;
                self.align_blocks = l.starts_with("-webkit-");
            }
            "text-indent" => self.indent = cx.len(words(l).first()?)?,
            "letter-spacing" => {
                self.spacing = if l == "normal" {
                    0.0
                } else {
                    cx.len(l)?.fixed()?
                }
            }
            "white-space" => self.space = Space::parse(l)?,
            "text-wrap" => {
                if l == "nowrap" {
                    self.space = Space::NoWrap
                }
            }
            "text-transform" => self.case = Case::parse(l)?,
            "list-style" | "list-style-type" => {
                for w in words(l) {
                    if let Some(m) = Marker::parse(w) {
                        self.marker = m;
                    }
                }
            }
            "visibility" => self.visible = l == "visible",
            "pointer-events" => self.clickable = l != "none",
            "mask" | "mask-image" | "-webkit-mask" | "-webkit-mask-image" => {
                self.mask = split(v, b',').into_iter().find_map(css::url_of)
            }
            // How text for screen readers is hidden.
            "clip" | "clip-path" if l.starts_with("rect(") || l == "inset(50%)" => {
                let n = l.trim_start_matches(|c: char| !c.is_ascii_digit());
                if l == "inset(50%)" || !n.contains(|c: char| matches!(c, '2'..='9')) {
                    self.visible = false;
                }
            }
            "overflow-wrap" | "word-wrap" => self.break_words = l != "normal",
            "word-break" => self.break_words = matches!(l, "break-all" | "break-word"),
            _ => {}
        }
        Some(())
    }

    fn parse_line_height(&self, l: &str, cx: &Ctx) -> Option<LineHeight> {
        if l == "normal" {
            return Some(LineHeight::Normal);
        }
        if let Some((n, "")) = number(l) {
            return Some(LineHeight::Times(n.max(0.0)));
        }
        let v = cx.len(l)?;
        Some(LineHeight::Px(v.resolve(self.size)?.max(0.0)))
    }

    fn transform(&mut self, name: &str, l: &str, cx: &Ctx) {
        self.translate = [Len::ZERO; 2];
        let pair = |s: &str, by: u8| {
            let p: Vec<Len> = split(s, by).iter().filter_map(|p| cx.len(p)).collect();
            [
                p.first().copied().unwrap_or(Len::ZERO),
                p.get(1).copied().unwrap_or(Len::ZERO),
            ]
        };
        if name == "translate" {
            let w = words(l).join(",");
            self.translate = pair(&w, b',');
            return;
        }
        for f in words(l) {
            let Some((name, arg)) = f.split_once('(') else {
                continue;
            };
            let arg = arg.strip_suffix(')').unwrap_or(arg);
            match name {
                "translate" | "translate3d" => self.translate = pair(arg, b','),
                "translatex" => self.translate[0] = pair(arg, b',')[0],
                "translatey" => self.translate[1] = pair(arg, b',')[0],
                _ => {}
            }
        }
    }

    fn background_shorthand(&mut self, v: &str, cx: &Ctx) -> Option<()> {
        let layers = split(v, b',');
        let (mut images, mut bg) = (Vec::new(), None);
        let (mut repeat, mut size, mut pos) = (true, Ok([Len::Auto; 2]), [Len::ZERO; 2]);
        for (i, layer) in layers.iter().enumerate() {
            let (before, after) = match css::split(layer, b'/')[..] {
                [a, b] => (a, b),
                _ => (*layer, ""),
            };
            let mut place = Vec::new();
            for w in words(before) {
                let l = w.to_ascii_lowercase();
                if let Some(u) = css::url_of(w) {
                    images.push(Paint::Url(u));
                } else if let Some(g) = gradient(&l) {
                    images.push(g);
                } else if let Some(c) = color(&l) {
                    bg = Some(c);
                } else if l.contains("repeat") {
                    repeat = l != "no-repeat";
                } else if cx.len(&l).is_some()
                    || matches!(&*l, "left" | "right" | "top" | "bottom" | "center")
                {
                    place.push(l);
                } else if !matches!(
                    &*l,
                    "none"
                        | "scroll"
                        | "fixed"
                        | "local"
                        | "border-box"
                        | "padding-box"
                        | "content-box"
                ) && !l.contains("gradient(")
                {
                    return None;
                }
            }
            if i == 0 {
                if !place.is_empty() {
                    pos = bg_pos(&place.join(" "), cx)?;
                }
                let s: Vec<&str> = words(after)
                    .into_iter()
                    .filter(|w| !w.contains("repeat") && !w.ends_with("-box"))
                    .collect();
                repeat &= !after.contains("no-repeat");
                if !s.is_empty() {
                    size = bg_size(&s[..s.len().min(2)].join(" "), cx).unwrap_or(size);
                }
            }
        }
        self.background = Some(bg.unwrap_or(CLEAR));
        (self.images, self.bg_repeat, self.bg_size, self.bg_pos) = (images, repeat, size, pos);
        Some(())
    }

    fn font_shorthand(&mut self, v: &str, parent: &Style, cx: &Ctx) -> Option<()> {
        (self.bold, self.italic, self.line_height) = (false, false, LineHeight::Normal);
        let mut rest = v.trim();
        loop {
            let w = *words(rest).first()?;
            let l = w.to_ascii_lowercase();
            let after = rest[w.len()..].trim_start();
            match &*l {
                "bold" | "bolder" => self.bold = true,
                "italic" | "oblique" => self.italic = true,
                "normal" | "small-caps" | "lighter" => {}
                l if l.len() == 3 && l.parse::<u32>().is_ok() => {
                    self.bold = l.parse::<u32>().is_ok_and(|n| n >= 600)
                }
                l => {
                    let (size, lh) = l.split_once('/').unwrap_or((l, ""));
                    self.font_size(size, parent.size, cx)?;
                    if !lh.is_empty() {
                        let cx = Ctx {
                            em: self.size,
                            ..*cx
                        };
                        self.line_height = self.parse_line_height(lh, &cx)?;
                    }
                    self.font_family(after);
                    return Some(());
                }
            }
            rest = after;
        }
    }

    /// `inherit`, `initial` and friends, for the properties that use them.
    fn reset(&mut self, name: &str, how: &str, parent: &Style) {
        let init = Style::default();
        let from = if how == "inherit" { parent } else { &init };
        macro_rules! copy { ($($f:ident),+) => {{ $(self.$f = from.$f.clone();)+ }}; }
        // These follow the parent unless told otherwise.
        let soft = if how == "initial" { &init } else { parent };
        macro_rules! follow { ($($f:ident),+) => {{ $(self.$f = soft.$f.clone();)+ }}; }
        match name {
            "display" => copy!(display),
            "width" => copy!(width),
            "height" => copy!(height),
            "max-width" => copy!(max_width),
            "max-height" => copy!(max_height),
            "min-width" => copy!(min_width),
            "min-height" => copy!(min_height),
            "margin" => copy!(margin),
            "padding" => copy!(padding),
            "border" => copy!(border, border_on, border_color),
            "background" => copy!(background, images),
            "background-color" => copy!(background),
            "background-image" => copy!(images),
            "position" => copy!(position),
            "float" => copy!(float),
            "box-sizing" => copy!(border_box),
            "text-decoration" => copy!(underline, strike),
            "border-radius" => copy!(radius),
            "opacity" => copy!(opacity),
            "overflow" => copy!(overflow_hidden),
            "vertical-align" => copy!(valign),
            "color" => follow!(color),
            "font" => follow!(family, size, bold, italic, line_height),
            "font-size" => follow!(size),
            "font-family" => follow!(family),
            "font-weight" => follow!(bold),
            "font-style" => follow!(italic),
            "line-height" => follow!(line_height),
            "text-align" => follow!(align, align_blocks),
            "white-space" => follow!(space),
            "text-transform" => follow!(case),
            "letter-spacing" => follow!(spacing),
            "list-style" | "list-style-type" => follow!(marker),
            "visibility" => follow!(visible),
            "pointer-events" => follow!(clickable),
            "all" => {
                let keep = self.vars.clone();
                *self = parent.inherit();
                self.vars = keep;
            }
            _ => {}
        }
    }
}

fn border_color(s: &str) -> Option<Option<Color>> {
    if s == "currentcolor" {
        return Some(None);
    }
    color(s).map(Some)
}

fn bg_size(s: &str, cx: &Ctx) -> Option<Result<[Len; 2], Fit>> {
    match s {
        "contain" => Some(Err(Fit::Contain)),
        "cover" => Some(Err(Fit::Cover)),
        s => {
            let w = words(s);
            Some(Ok([
                cx.len(w.first()?)?,
                w.get(1).map_or(Some(Len::Auto), |h| cx.len(h))?,
            ]))
        }
    }
}

fn bg_pos(s: &str, cx: &Ctx) -> Option<[Len; 2]> {
    let pct = |p: f32| Len::Val {
        px: 0.0,
        pct: p,
        min: f32::NEG_INFINITY,
        max: f32::INFINITY,
    };
    let mut out = [None, None];
    for (i, w) in words(s).into_iter().enumerate() {
        match w {
            "left" => out[0] = Some(pct(0.0)),
            "right" => out[0] = Some(pct(1.0)),
            "top" => out[1] = Some(pct(0.0)),
            "bottom" => out[1] = Some(pct(1.0)),
            "center" => {}
            w => out[i.min(1)] = Some(cx.len(w)?),
        }
    }
    Some(out.map(|o| o.unwrap_or(pct(0.5))))
}

fn content(v: &str) -> Option<String> {
    if matches!(v, "none" | "normal") {
        return None;
    }
    let mut out = String::new();
    for w in words(v) {
        if w == "/" {
            break;
        }
        if w.starts_with(['"', '\'']) {
            out.push_str(&css::unquote(w));
        } else if w == "open-quote" {
            out.push('\u{201c}');
        } else if w == "close-quote" {
            out.push('\u{201d}');
        }
    }
    Some(out)
}

// ------------------------------------------------------------------- cascade

const BROWSER: &str = r#"
html,body,address,article,aside,blockquote,center,details,dialog,dd,div,dl,dt,fieldset,figcaption,figure,footer,form,
h1,h2,h3,h4,h5,h6,header,hgroup,hr,main,menu,nav,ol,p,pre,section,summary,ul,search,legend,optgroup { display:block }
head,script,style,template,title,noscript,meta,link,base,datalist,area,param,source,track,col,colgroup,audio:not([controls]),dialog:not([open]),
[hidden],input[type=hidden],svg title,svg desc,svg defs { display:none }
body { margin:8px } video { object-fit:contain }
p,dl,ul,ol,menu,blockquote,figure,pre { margin:1em 0 } blockquote,figure { margin-left:40px; margin-right:40px }
ul,ol,menu { padding-left:40px } ol { list-style:decimal } ul ul,ol ul { list-style:circle; margin:0 } ul ol,ol ol { margin:0 }
ul ul ul,ol ul ul { list-style:square } li { display:list-item } dd { margin-left:40px }
h1 { font-size:2em; margin:.67em 0 } h2 { font-size:1.5em; margin:.83em 0 } h3 { font-size:1.17em; margin:1em 0 }
h4 { margin:1.33em 0 } h5 { font-size:.83em; margin:1.67em 0 } h6 { font-size:.67em; margin:2.33em 0 }
h1,h2,h3,h4,h5,h6,b,strong,th { font-weight:bold } i,em,cite,var,dfn,address { font-style:italic }
a[href] { color:#0000ee; text-decoration:underline } u,ins { text-decoration:underline } s,del,strike { text-decoration:line-through }
code,kbd,samp,tt,pre { font-family:monospace; font-size:.8125em } pre code,pre kbd,pre samp,code code { font-size:1em } pre { white-space:pre }
small { font-size:smaller } big { font-size:larger } sub { vertical-align:sub; font-size:smaller } sup { vertical-align:super; font-size:smaller }
mark { background:#ff0; color:#000 } center { text-align:-webkit-center }
hr { border:1px solid #888; margin:.5em 0; opacity:.6; border-width:1px 0 0 }
table { display:table; border-spacing:2px; text-indent:0; box-sizing:border-box } caption { display:table-caption; text-align:center }
tr { display:table-row } thead,tbody,tfoot { display:table-row-group } td,th { display:table-cell; padding:1px; vertical-align:middle } th { text-align:center }
img,svg,video,canvas,iframe,object,embed { display:inline-block; overflow:hidden }
button,input,select,textarea { display:inline-block; font:13.333px Arial; color:#000; background:#fff; border:1px solid #767676; border-radius:3px;
 padding:1px 4px; box-sizing:border-box; white-space:nowrap; text-align:left; line-height:normal; text-transform:none; letter-spacing:0; overflow:hidden }
button,input[type=submit],input[type=button],input[type=reset] { background:#efefef; text-align:center; padding:2px 8px }
input:not([type]),input[type=text],input[type=search],input[type=email],input[type=password],input[type=url],input[type=tel],input[type=number] { width:170px; min-height:21px }
input[type=checkbox],input[type=radio] { width:13px; height:13px; padding:0; margin:3px } input[type=radio] { border-radius:50% }
input[type=range],progress,meter { width:130px; height:12px } textarea { width:180px; height:40px; white-space:pre-wrap; font-family:monospace }
fieldset { border:2px groove #ccc; margin:0 2px; padding:.35em .75em .6em }
q::before { content:open-quote } q::after { content:close-quote } summary { font-weight:bold }
nobr { white-space:nowrap } rt,rp { display:none } slot { display:contents }
"#;

/// Tables of pages from before the standards start afresh.
const QUIRKS: &str = "table { font-size:medium; font-weight:normal; font-style:normal; line-height:normal; white-space:normal; text-align:left }";

/// Old attributes that stand for styles, such as `bgcolor`.
fn presentational(dom: &Dom, id: Id) -> Vec<Decl> {
    let mut css = String::new();
    let tag = dom.tag(id);
    let size = |v: &str| {
        let v = v.trim();
        match v.strip_suffix('%') {
            Some(n) => n.parse::<f32>().ok().map(|n| format!("{n}%")),
            None => v
                .trim_end_matches("px")
                .parse::<f32>()
                .ok()
                .map(|n| format!("{n}px")),
        }
    };
    let crate::dom::Kind::Element { attrs, .. } = &dom.nodes[id].kind else {
        return Vec::new();
    };
    let table = matches!(
        tag,
        "table" | "td" | "th" | "tr" | "tbody" | "thead" | "tfoot"
    );
    for (k, v) in attrs {
        // Nothing here may end the declaration it is put in.
        if v.contains([';', '{', '}']) {
            continue;
        }
        match &**k {
            "bgcolor" => css += &format!("background-color:{};", legacy_color(v)),
            "text" if tag == "body" => css += &format!("color:{};", legacy_color(v)),
            "color" if tag == "font" => css += &format!("color:{};", legacy_color(v)),
            "face" if tag == "font" => css += &format!("font-family:{v};"),
            "size" if tag == "font" => {
                let n: i32 = match v.strip_prefix(['+', '-']) {
                    Some(d) => 3 + d.parse().unwrap_or(0) * if v.starts_with('-') { -1 } else { 1 },
                    None => v.parse().unwrap_or(3),
                };
                let px = [10, 13, 16, 18, 24, 32, 48][(n.clamp(1, 7) - 1) as usize];
                css += &format!("font-size:{px}px;");
            }
            "width" | "height"
                if table
                    || matches!(
                        tag,
                        "img"
                            | "svg"
                            | "video"
                            | "canvas"
                            | "iframe"
                            | "object"
                            | "embed"
                            | "hr"
                            | "col"
                            | "pre"
                    )
                    || (tag == "input" && dom.attr(id, "type") == Some("image")) =>
            {
                if let Some(s) = size(v) {
                    css += &format!("{k}:{s};");
                }
            }
            "align" => {
                let v = v.to_ascii_lowercase();
                match (tag, &*v) {
                    ("img" | "table" | "iframe" | "object", "left" | "right") => {
                        css += &format!("float:{v};")
                    }
                    ("table", "center") => css += "margin-left:auto;margin-right:auto;",
                    ("img", "middle") => css += "vertical-align:middle;",
                    ("img" | "table", _) => {}
                    ("td" | "th" | "tr" | "tbody" | "thead" | "div" | "tfoot", _) => {
                        css += &format!("text-align:-webkit-{};", v.replace("middle", "center"))
                    }
                    _ => css += &format!("text-align:{v};"),
                }
            }
            "valign" => css += &format!("vertical-align:{v};"),
            "colspan" | "rowspan" if matches!(tag, "td" | "th") => {
                let n = v.trim().parse::<u32>().unwrap_or(1).clamp(1, 200);
                let what = if k == "colspan" { "column" } else { "row" };
                css += &format!("grid-{what}:span {n};");
            }
            "nowrap" if table => css += "white-space:nowrap;",
            "background" if table || tag == "body" => css += &format!("background-image:url({v});"),
            "cellspacing" if tag == "table" => css += &format!("border-spacing:{v}px;"),
            "border" if tag == "table" || tag == "img" => {
                let n = v.parse::<u32>().unwrap_or(1).min(50);
                css += &format!(
                    "border:{n}px {} #808080;",
                    if n > 0 { "solid" } else { "none" }
                );
            }
            "hspace" => css += &format!("margin-left:{v}px;margin-right:{v}px;"),
            "vspace" => css += &format!("margin-top:{v}px;margin-bottom:{v}px;"),
            "type" if matches!(tag, "ol" | "li" | "ul") => {
                let t = match &**v {
                    "a" => "lower-alpha",
                    "A" => "upper-alpha",
                    "i" => "lower-roman",
                    "I" => "upper-roman",
                    "1" => "decimal",
                    v => v,
                };
                css += &format!("list-style-type:{t};");
            }
            "dir" => {}
            _ => {}
        }
    }
    if matches!(tag, "td" | "th") {
        let mut up = dom.nodes[id].parent;
        while let Some(p) = up {
            if dom.tag(p) == "table" {
                let n = |k| dom.attr(p, k).and_then(|v| v.trim().parse::<f32>().ok());
                if let Some(v) = n("cellpadding") {
                    css += &format!("padding:{v}px;");
                }
                if n("border").is_some_and(|b| b > 0.0) || dom.attr(p, "border") == Some("") {
                    css += "border:1px solid #808080;";
                }
                break;
            }
            up = dom.nodes[p].parent;
        }
    }
    css::declarations(&css)
}

/// "ffcc00" without the # was fine in the old days.
fn legacy_color(v: &str) -> String {
    let v = v.trim();
    if v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("#{v}")
    } else {
        v.to_string()
    }
}

/// Rules sorted by what their last part asks for, so that an element is only
/// tested against the few that can apply.
#[derive(Default)]
struct Index<'a> {
    id: HashMap<&'a str, Vec<usize>>,
    class: HashMap<&'a str, Vec<usize>>,
    tag: HashMap<&'a str, Vec<usize>>,
    any: Vec<usize>,
}

pub struct Styles {
    /// By node; `None` for text and what is not shown.
    pub of: Vec<Option<Rc<Style>>>,
    pub before: HashMap<Id, Rc<Style>>,
    pub after: HashMap<Id, Rc<Style>>,
}

pub fn compute(dom: &Dom, sheets: &[&Sheet], media: &Media) -> Styles {
    let browser = css::parse(BROWSER, media);
    let quirks = css::parse(if dom.quirks { QUIRKS } else { "" }, media);
    let rules: Vec<(&css::Rule, u32)> = browser
        .rules
        .iter()
        .chain(&quirks.rules)
        .map(|r| (r, 0))
        .chain(sheets.iter().flat_map(|s| s.rules.iter().map(|r| (r, 1))))
        .collect();
    let mut index = Index::default();
    for (i, (r, _)) in rules.iter().enumerate() {
        let c = &r.selector.parts[0].0;
        if let Some(id) = &c.id {
            index.id.entry(id).or_default().push(i);
        } else if let Some(class) = c.classes.first() {
            index.class.entry(class).or_default().push(i);
        } else if let Some(tag) = &c.tag {
            index.tag.entry(tag).or_default().push(i);
        } else {
            index.any.push(i);
        }
    }
    let m = Matcher::new(dom);
    let mut out = Styles {
        of: vec![None; dom.nodes.len()],
        before: HashMap::new(),
        after: HashMap::new(),
    };
    let mut cx = Ctx {
        em: 16.0,
        rem: 16.0,
        vw: media.width,
        vh: media.height,
        dark: media.dark,
    };
    let root = Rc::new(Style::default());
    for id in dom.descendants(0) {
        if !dom.is_element(id) {
            continue;
        }
        let Some(parent) = dom.nodes[id].parent else {
            continue;
        };
        let parent = match &out.of[parent] {
            Some(p) => p.clone(),
            None if dom.is_element(parent) => continue,
            None => root.clone(),
        };
        let mut hits: Vec<(u32, u32, usize)> = Vec::new();
        let mut pseudo: [Vec<(u32, u32, usize)>; 2] = Default::default();
        let classes = dom.attr(id, "class").unwrap_or("");
        let lists = [
            dom.attr(id, "id").and_then(|i| index.id.get(i)),
            index.tag.get(dom.tag(id)),
            Some(&index.any),
        ]
        .into_iter()
        .chain(classes.split_ascii_whitespace().map(|c| index.class.get(c)))
        .flatten();
        for i in lists.flatten() {
            let (r, origin) = rules[*i];
            if r.selector.pseudo == Some(PseudoEl::Other) || !m.matches(&r.selector, id) {
                continue;
            }
            let hit = (origin, r.selector.specificity, *i);
            match r.selector.pseudo {
                Some(PseudoEl::Before) => pseudo[0].push(hit),
                Some(PseudoEl::After) => pseudo[1].push(hit),
                _ => hits.push(hit),
            }
        }
        let hints = presentational(dom, id);
        let inline = dom
            .attr(id, "style")
            .map(css::declarations)
            .unwrap_or_default();
        let gather = |hits: &mut Vec<(u32, u32, usize)>, hints, inline| -> Vec<&Decl> {
            hits.sort_unstable();
            hits.dedup();
            let (own, page): (Vec<_>, Vec<_>) = hits.iter().partition(|h| h.0 == 0);
            let decls = |h: Vec<&(u32, u32, usize)>| -> Vec<&Decl> {
                h.iter().flat_map(|h| rules[h.2].0.decls.iter()).collect()
            };
            let hints: &Vec<Decl> = hints;
            let inline: &Vec<Decl> = inline;
            let all: Vec<&Decl> = decls(own)
                .into_iter()
                .chain(hints)
                .chain(decls(page))
                .chain(inline)
                .collect();
            let (strong, normal): (Vec<&Decl>, Vec<&Decl>) =
                all.into_iter().partition(|d| d.important);
            normal.into_iter().chain(strong).collect()
        };
        let none = Vec::new();
        let style = cascade(&parent, &gather(&mut hits, &hints, &inline), &mut cx);
        if dom.tag(id) == "html" {
            cx.rem = style.size;
        }
        let shown = style.display != Display::None;
        let style = Rc::new(style);
        if shown {
            let [before, after] = &mut pseudo;
            for (hits, to) in [(before, &mut out.before), (after, &mut out.after)] {
                if !hits.is_empty() {
                    let s = cascade(&style, &gather(hits, &none, &none), &mut cx);
                    if s.content.is_some() && s.display != Display::None {
                        to.insert(id, Rc::new(s));
                    }
                }
            }
            out.of[id] = Some(style);
        }
    }
    out
}

fn cascade(parent: &Style, decls: &[&Decl], cx: &mut Ctx) -> Style {
    let mut s = parent.inherit();
    if decls.iter().any(|d| d.name.starts_with("--")) {
        let vars = Rc::make_mut(&mut s.vars);
        for d in decls.iter().filter(|d| d.name.starts_with("--")) {
            vars.insert(d.name.clone(), d.value.clone());
        }
    }
    let vars = s.vars.clone();
    cx.em = parent.size;
    // Sizes in em need the font size, so that one goes first.
    for first in [true, false] {
        for d in decls {
            let font = matches!(&*d.name, "font" | "font-size");
            if font != first || d.name.starts_with("--") {
                continue;
            }
            if d.value.contains("var(") || d.value.contains("light-dark(") {
                if let Some(v) = substitute(&d.value, &vars, &mut 4_000) {
                    let _ = s.apply(d, &pick_scheme(&v, cx.dark), parent, cx);
                }
            } else {
                let _ = s.apply(d, &d.value, parent, cx);
            }
        }
        cx.em = s.size;
    }
    // Out of the flow, everything is a block.
    if s.float != Float::None || s.is_out_of_flow() {
        s.display = match s.display {
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            Display::Inline | Display::InlineBlock => Display::Block,
            d => d,
        };
    }
    if s.is_out_of_flow() {
        s.float = Float::None;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Media = Media {
        width: 1000.0,
        height: 500.0,
        dark: false,
    };

    fn styled(html: &str, css_text: &str) -> Rc<Style> {
        let d = crate::html::parse(html);
        let s = compute(&d, &[&css::parse(css_text, &M)], &M);
        let id = (0..d.nodes.len())
            .find(|i| d.attr(*i, "id") == Some("t"))
            .unwrap();
        s.of[id].clone().unwrap()
    }

    #[test]
    fn the_right_rule_wins() {
        let s = styled(
            "<p id=t class=a style='top:3px'>x",
            ".a{color:#00f!important;top:1px} p.a{left:1px} #t{color:red;left:2px} p{left:9px}",
        );
        assert_eq!(s.color, [0, 0, 255, 255]);
        assert_eq!(s.inset[3], Len::px(2.0));
        assert_eq!(s.inset[0], Len::px(3.0));
        assert_eq!(s.margin[0], Len::px(16.0));
    }

    #[test]
    fn values_are_worked_out() {
        let s = styled(
            "<div style='font-size:20px;--a:2em;--c:var(--b, rgb(1 2 3 / 50%))'><p id=t>",
            "p{font-size:.5em;width:calc(100% - 2*var(--a));margin:1em auto;color:var(--c);border:solid var(--x,1px);
             max-width:min(90%,600px);height:50vh;padding:var(--none) ;background:#123 url('a b.png') no-repeat center/cover;
             flex:1;line-height:1.5;border-left:none}",
        );
        assert_eq!(s.size, 10.0);
        assert_eq!(s.width.resolve(500.0), Some(460.0));
        assert_eq!((s.margin[0], s.margin[1]), (Len::px(10.0), Len::Auto));
        assert_eq!(s.color, [1, 2, 3, 128]);
        assert_eq!((s.border_width(0), s.border_width(3)), (1.0, 0.0));
        assert_eq!(s.max_width.resolve(500.0), Some(450.0));
        assert_eq!(s.max_width.resolve(5000.0), Some(600.0));
        assert_eq!(s.height, Len::px(250.0));
        assert_eq!(s.images, [Paint::Url("a b.png".into())]);
        assert_eq!(s.bg_size, Err(Fit::Cover));
        assert!(!s.bg_repeat);
        assert_eq!((s.grow, s.basis), (1.0, Len::ZERO));
    }

    #[test]
    fn colors() {
        assert_eq!(color("#FFF8"), Some([255, 255, 255, 136]));
        assert_eq!(color("hsl(120, 100%, 25%)"), Some([0, 128, 0, 255]));
        assert_eq!(color("oklch(1 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(color("nope"), None);
        assert_eq!(color("#éé"), None);
    }

    #[test]
    fn old_attributes_lose_to_css() {
        let s = styled(
            "<table cellpadding=5><tr><td id=t bgcolor=ff6600 width=50% align=right>",
            "td{width:10px}",
        );
        assert_eq!(s.background, Some([255, 102, 0, 255]));
        assert_eq!(s.width, Len::px(10.0));
        assert_eq!(s.align, Align::End);
        assert_eq!(s.padding[0], Len::px(5.0));
    }

    #[test]
    fn variables_cannot_loop_forever() {
        let s = styled(
            "<p id=t>",
            "p{--a:var(--b);--b:var(--a) var(--a);color:var(--a);width:var(--c,3px);
             --l0:;--l1:var(--l0) var(--l0) var(--l0);--l2:var(--l1) var(--l1) var(--l1);--l3:var(--l2) var(--l2) var(--l2);
             --l4:var(--l3) var(--l3) var(--l3);--l5:var(--l4) var(--l4) var(--l4);height:var(--l5)}",
        );
        assert_eq!(s.width, Len::px(3.0));
    }
}
