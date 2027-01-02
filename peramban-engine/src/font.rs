//! System fonts: which one has a character, how wide it is, and its shape.

use crate::style::Family;
use ab_glyph::{Font, FontVec, Glyph, GlyphId, PxScale};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Regular, bold, italic, bold italic.
type Files = [&'static str; 4];

fn files(f: Family) -> &'static [Files] {
    match f {
        Family::Sans => &[
            ["arial.ttf", "arialbd.ttf", "ariali.ttf", "arialbi.ttf"],
            LIBERATION_SANS,
            DEJAVU,
        ],
        Family::Ui => &[
            [
                "segoeui.ttf",
                "segoeuib.ttf",
                "segoeuii.ttf",
                "segoeuiz.ttf",
            ],
            LIBERATION_SANS,
            DEJAVU,
        ],
        Family::Verdana => &[
            [
                "verdana.ttf",
                "verdanab.ttf",
                "verdanai.ttf",
                "verdanaz.ttf",
            ],
            DEJAVU,
        ],
        Family::Tahoma => &[
            ["tahoma.ttf", "tahomabd.ttf", "tahoma.ttf", "tahomabd.ttf"],
            DEJAVU,
        ],
        Family::Serif => &[
            ["times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"],
            LIBERATION_SERIF,
            DEJAVU,
        ],
        Family::Georgia => &[
            [
                "georgia.ttf",
                "georgiab.ttf",
                "georgiai.ttf",
                "georgiaz.ttf",
            ],
            LIBERATION_SERIF,
            DEJAVU,
        ],
        Family::Mono => &[
            [
                "consola.ttf",
                "consolab.ttf",
                "consolai.ttf",
                "consolaz.ttf",
            ],
            [
                "liberation/LiberationMono-Regular.ttf",
                "liberation/LiberationMono-Bold.ttf",
                "liberation/LiberationMono-Italic.ttf",
                "liberation/LiberationMono-BoldItalic.ttf",
            ],
            ["dejavu/DejaVuSansMono.ttf"; 4],
        ],
    }
}

const LIBERATION_SANS: Files = [
    "liberation/LiberationSans-Regular.ttf",
    "liberation/LiberationSans-Bold.ttf",
    "liberation/LiberationSans-Italic.ttf",
    "liberation/LiberationSans-BoldItalic.ttf",
];
const LIBERATION_SERIF: Files = [
    "liberation/LiberationSerif-Regular.ttf",
    "liberation/LiberationSerif-Bold.ttf",
    "liberation/LiberationSerif-Italic.ttf",
    "liberation/LiberationSerif-BoldItalic.ttf",
];
const DEJAVU: Files = [
    "dejavu/DejaVuSans.ttf",
    "dejavu/DejaVuSans-Bold.ttf",
    "dejavu/DejaVuSans.ttf",
    "dejavu/DejaVuSans-Bold.ttf",
];

/// Asked in this order for characters the chosen font does not have.
const FALLBACK: &[&str] = &[
    "segoeui.ttf",
    "seguisym.ttf",
    "seguiemj.ttf",
    "msyh.ttc",
    "msgothic.ttc",
    "malgun.ttf",
    "Nirmala.ttc",
    "dejavu/DejaVuSans.ttf",
];

fn folders() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(w) = std::env::var("WINDIR") {
        out.push(format!("{w}\\Fonts\\"));
    }
    out.extend(["/usr/share/fonts/truetype/", "/usr/share/fonts/"].map(str::to_string));
    out
}

pub struct Face {
    font: FontVec,
    /// Everything below is for a font size of 1.
    pub ascent: f32,
    pub descent: f32,
    /// What ab_glyph wants for a font size of 1.
    scale: f32,
    advances: Mutex<HashMap<char, Option<(GlyphId, f32)>>>,
}

impl Face {
    fn new(bytes: Vec<u8>) -> Option<Face> {
        let font = FontVec::try_from_vec_and_index(bytes, 0).ok()?;
        let em = font.units_per_em()?;
        Some(Face {
            ascent: font.ascent_unscaled() / em,
            descent: -font.descent_unscaled() / em,
            scale: font.height_unscaled() / em,
            font,
            advances: Mutex::default(),
        })
    }

    fn glyph(&self, c: char) -> Option<(GlyphId, f32)> {
        let mut map = self.advances.lock().unwrap_or_else(|e| e.into_inner());
        *map.entry(c).or_insert_with(|| {
            let id = self.font.glyph_id(c);
            let em = self.font.units_per_em().unwrap_or(1000.0);
            (id.0 != 0).then(|| (id, self.font.h_advance_unscaled(id) / em))
        })
    }

    /// The shape of `c` as coverage from 0 to 255, and where it goes relative to
    /// the pen. `sub` moves it right by quarters of a pixel.
    pub fn draw(&self, c: char, size: f32, sub: u8) -> Option<Shape> {
        let (id, _) = self.glyph(c)?;
        let glyph = Glyph {
            id,
            scale: PxScale::from(size * self.scale),
            position: ab_glyph::point(f32::from(sub) / 4.0, 0.0),
        };
        let o = self.font.outline_glyph(glyph)?;
        let b = o.px_bounds();
        let (w, h) = (b.width() as usize, b.height() as usize);
        if w * h > 4_000_000 {
            return None;
        }
        let mut cover = vec![0u8; w * h];
        o.draw(|x, y, v| {
            if let Some(p) = cover.get_mut(y as usize * w + x as usize) {
                // A little stronger than linear, or thin strokes look washed out.
                *p = (v.clamp(0.0, 1.0).powf(0.8) * 255.0) as u8;
            }
        });
        Some(Shape {
            x: b.min.x as i32,
            y: b.min.y as i32,
            w,
            cover,
        })
    }
}

pub struct Shape {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub cover: Vec<u8>,
}

fn load(name: &'static str) -> Option<Arc<Face>> {
    type Loaded = Mutex<HashMap<&'static str, Option<Arc<Face>>>>;
    static LOADED: OnceLock<Loaded> = OnceLock::new();
    let mut map = LOADED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(name)
        .or_insert_with(|| {
            folders()
                .iter()
                .find_map(|d| std::fs::read(format!("{d}{name}")).ok())
                .and_then(Face::new)
                .map(Arc::new)
        })
        .clone()
}

/// The font for a piece of text, resolved once and then asked per character.
#[derive(Clone)]
pub struct TextFont {
    faces: Vec<Arc<Face>>,
}

pub type Key = (Family, bool, bool);

impl TextFont {
    pub fn get(key: Key) -> TextFont {
        thread_local! {
            static CACHE: std::cell::RefCell<HashMap<(u8, bool, bool), TextFont>> = Default::default();
        }
        let (family, bold, italic) = key;
        CACHE.with(|c| {
            c.borrow_mut()
                .entry((family as u8, bold, italic))
                .or_insert_with(|| {
                    let style = usize::from(bold) + 2 * usize::from(italic);
                    TextFont {
                        faces: files(family)
                            .iter()
                            .find_map(|f| load(f[style]))
                            .into_iter()
                            .collect(),
                    }
                })
                .clone()
        })
    }

    /// Height above and below the baseline for a font size of 1.
    pub fn metrics(&self) -> (f32, f32) {
        self.faces
            .first()
            .map_or((0.9, 0.25), |f| (f.ascent, f.descent))
    }

    /// The font that has `c` and how wide it is there.
    pub fn find(&self, c: char) -> (Option<Arc<Face>>, f32) {
        if c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{ad}' | '\u{fe00}'..='\u{fe0f}' | '\u{2060}' | '\u{feff}')
        {
            return (None, 0.0);
        }
        // Private characters only make sense in a web font, which is not loaded.
        if matches!(c, '\u{e000}'..='\u{f8ff}') {
            return (None, 1.0);
        }
        let c = if c == '\u{a0}' { ' ' } else { c };
        for f in &self.faces {
            if let Some((_, w)) = f.glyph(c) {
                return (Some(f.clone()), w);
            }
        }
        for name in FALLBACK {
            if let Some(f) = load(name) {
                if let Some((_, w)) = f.glyph(c) {
                    return (Some(f), w);
                }
            }
        }
        (None, 0.5)
    }

    pub fn width(&self, text: &str, size: f32, spacing: f32) -> f32 {
        text.chars()
            .map(|c| {
                let w = self.find(c).1;
                if w > 0.0 {
                    w * size + spacing
                } else {
                    0.0
                }
            })
            .sum()
    }
}
