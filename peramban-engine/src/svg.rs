//! Draws the simple part of SVG: shapes, paths, groups and plain colours.
//! Enough for logos and icons; no text, filters or animation.

use crate::css::declarations;
use crate::dom::{Dom, Id, Kind};
use crate::layout::Picture;
use crate::style::{color, Color};
use std::collections::HashMap;

type P = (f32, f32);
/// a b c d e f, as in `matrix()`.
type M = [f32; 6];

const MAX_STEPS: usize = 20_000;
/// Drawn larger than asked for, so it stays sharp when it is enlarged.
const EXTRA: f32 = 3.0;
const MAX_SIDE: f32 = 1200.0;

#[derive(Clone)]
struct Look {
    fill: Option<Color>,
    stroke: Option<Color>,
    width: f32,
    even: bool,
    current: Color,
    alpha: f32,
    m: M,
}

/// A whole SVG file.
pub fn file(text: &str) -> Option<Picture> {
    let dom = crate::html::parse(text);
    let root = dom.find("svg")?;
    element(&dom, root, [0, 0, 0, 255], None)
}

fn size_of(dom: &Dom, n: Id) -> (Option<f32>, Option<f32>, Option<[f32; 4]>) {
    let len = |k| {
        let v = dom.attr(n, k)?.trim();
        v.strip_suffix("px")
            .unwrap_or(v)
            .parse::<f32>()
            .ok()
            .filter(|v| *v > 0.0)
    };
    let b = numbers(dom.attr(n, "viewbox").unwrap_or(""));
    let b = match b[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Some([x, y, w, h]),
        _ => None,
    };
    (len("width"), len("height"), b)
}

/// An `<svg>` element. `css` has the fill that a style sheet gives it.
pub fn element(dom: &Dom, n: Id, current: Color, css: Option<Color>) -> Option<Picture> {
    let (w, h, view) = size_of(dom, n);
    let (w, h) = match (w, h, view) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(b)) => (w, w * b[3] / b[2]),
        (None, Some(h), Some(b)) => (h * b[2] / b[3], h),
        (None, None, Some(b)) => (b[2], b[3]),
        (w, h, None) => (w.unwrap_or(300.0), h.unwrap_or(150.0)),
    };
    let b = view.unwrap_or([0.0, 0.0, w, h]);
    let up = EXTRA.min(MAX_SIDE / w.max(h)).max(1e-3);
    let (pw, ph) = (
        (w * up).round().max(1.0) as usize,
        (h * up).round().max(1.0) as usize,
    );
    let k = (pw as f32 / b[2]).min(ph as f32 / b[3]);
    let mut d = Draw {
        dom,
        ids: dom
            .descendants(0)
            .into_iter()
            .filter_map(|n| dom.attr(n, "id").map(|i| (i, n)))
            .collect(),
        px: vec![[0.0; 4]; pw * ph],
        w: pw,
        h: ph,
        steps: 0,
    };
    let look = Look {
        fill: Some(css.unwrap_or([0, 0, 0, 255])),
        stroke: None,
        width: 1.0,
        even: false,
        current,
        alpha: 1.0,
        m: [
            k,
            0.0,
            0.0,
            k,
            (pw as f32 - b[2] * k) / 2.0 - b[0] * k,
            (ph as f32 - b[3] * k) / 2.0 - b[1] * k,
        ],
    };
    let look = d.look(n, &look);
    d.kids(n, &look, 0);
    let pixels =
        d.px.iter()
            .flat_map(|p| {
                let a = p[3].max(1e-6);
                [p[0] / a, p[1] / a, p[2] / a, p[3] * 255.0].map(|v| v.clamp(0.0, 255.0) as u8)
            })
            .collect();
    Some(Picture {
        id: 0,
        w: w.round().max(1.0) as u32,
        h: h.round().max(1.0) as u32,
        size: (pw as u32, ph as u32),
        pixels,
    })
}

fn numbers(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some((n, next)) = number(s.as_bytes(), i) {
        out.push(n);
        i = next;
    }
    out
}

/// The next number, skipping spaces and commas; also where it ends.
fn number(b: &[u8], mut i: usize) -> Option<(f32, usize)> {
    while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
        i += 1;
    }
    let from = i;
    if matches!(b.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut dot = false;
    while i < b.len() && (b[i].is_ascii_digit() || (b[i] == b'.' && !dot)) {
        dot |= b[i] == b'.';
        i += 1;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if b.get(j).is_some_and(u8::is_ascii_digit) {
            while b.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            i = j;
        }
    }
    let n: f32 = std::str::from_utf8(&b[from..i]).ok()?.parse().ok()?;
    n.is_finite().then_some((n.clamp(-1e7, 1e7), i))
}

fn mul(a: M, b: M) -> M {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn transform(s: &str) -> M {
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for part in s.split(')') {
        let Some((name, arg)) = part.split_once('(') else {
            continue;
        };
        let a = numbers(arg);
        let at = |i: usize, or: f32| a.get(i).copied().unwrap_or(or);
        let t = match name.trim_matches([' ', ',', '\n', '\t']) {
            "translate" => [1.0, 0.0, 0.0, 1.0, at(0, 0.0), at(1, 0.0)],
            "scale" => [at(0, 1.0), 0.0, 0.0, at(1, at(0, 1.0)), 0.0, 0.0],
            "rotate" => {
                let (s, c) = at(0, 0.0).to_radians().sin_cos();
                let (x, y) = (at(1, 0.0), at(2, 0.0));
                [c, s, -s, c, x - c * x + s * y, y - s * x - c * y]
            }
            "skewX" | "skewx" => [1.0, 0.0, at(0, 0.0).to_radians().tan(), 1.0, 0.0, 0.0],
            "skewY" | "skewy" => [1.0, at(0, 0.0).to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            "matrix" if a.len() == 6 => [a[0], a[1], a[2], a[3], a[4], a[5]],
            _ => continue,
        };
        m = mul(m, t);
    }
    m
}

struct Draw<'a> {
    dom: &'a Dom,
    ids: HashMap<&'a str, Id>,
    /// Red, green and blue already multiplied by the opacity (0 to 1).
    px: Vec<[f32; 4]>,
    w: usize,
    h: usize,
    steps: usize,
}

impl Draw<'_> {
    fn paint(&self, v: &str, l: &Look) -> Option<Color> {
        match v.trim() {
            "none" | "transparent" => None,
            "currentColor" | "currentcolor" => Some(l.current),
            v if v.starts_with("url(") => {
                // A gradient: use the colour in the middle of it.
                let id = v[4..]
                    .split(')')
                    .next()?
                    .trim_matches(['"', '\'', '#', ' ']);
                let mut g = *self.ids.get(id)?;
                for _ in 0..4 {
                    let stops: Vec<Color> = self
                        .dom
                        .descendants(g)
                        .into_iter()
                        .filter(|s| self.dom.tag(*s) == "stop")
                        .filter_map(|s| {
                            let style = declarations(self.dom.attr(s, "style").unwrap_or(""));
                            style
                                .iter()
                                .find(|d| d.name == "stop-color")
                                .map(|d| d.value.as_str())
                                .or(self.dom.attr(s, "stop-color"))
                                .and_then(color)
                        })
                        .collect();
                    if !stops.is_empty() {
                        let n = stops.len() as u32;
                        return Some(std::array::from_fn(|i| {
                            (stops.iter().map(|s| u32::from(s[i])).sum::<u32>() / n) as u8
                        }));
                    }
                    let next = self
                        .dom
                        .attr(g, "xlink:href")
                        .or(self.dom.attr(g, "href"))?;
                    g = *self.ids.get(next.trim_start_matches('#'))?;
                }
                None
            }
            v => color(v),
        }
    }

    fn look(&self, n: Id, parent: &Look) -> Look {
        let mut l = parent.clone();
        let Kind::Element { attrs, .. } = &self.dom.nodes[n].kind else {
            return l;
        };
        let style = declarations(self.dom.attr(n, "style").unwrap_or(""));
        let all = attrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain(style.iter().map(|d| (d.name.as_str(), d.value.as_str())));
        let num = |v: &str| v.trim().trim_end_matches("px").parse::<f32>().ok();
        for (k, v) in all {
            match k {
                "color" => l.current = color(v).unwrap_or(l.current),
                "fill" => l.fill = self.paint(v, &l),
                "stroke" => l.stroke = self.paint(v, &l),
                "stroke-width" => l.width = num(v).unwrap_or(l.width),
                "fill-rule" => l.even = v.trim() == "evenodd",
                "opacity" => l.alpha *= num(v).unwrap_or(1.0).clamp(0.0, 1.0),
                "fill-opacity" => {
                    if let (Some(c), Some(a)) = (&mut l.fill, num(v)) {
                        c[3] = (f32::from(c[3]) * a.clamp(0.0, 1.0)) as u8;
                    }
                }
                "transform" => l.m = mul(l.m, transform(v)),
                _ => {}
            }
        }
        l
    }

    fn kids(&mut self, n: Id, l: &Look, depth: usize) {
        for k in self.dom.nodes[n].children.clone() {
            self.node(k, l, depth + 1);
        }
    }

    fn node(&mut self, n: Id, parent: &Look, depth: usize) {
        self.steps += 1;
        if depth > 40 || self.steps > MAX_STEPS || !self.dom.is_element(n) {
            return;
        }
        let num = |k: &str| {
            self.dom
                .attr(n, k)
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let mut l = self.look(n, parent);
        let lines: Vec<(Vec<P>, bool)> = match self.dom.tag(n) {
            "g" | "a" | "switch" => return self.kids(n, &l, depth),
            "svg" | "symbol" => {
                let (w, _, view) = size_of(self.dom, n);
                l.m = mul(l.m, [1.0, 0.0, 0.0, 1.0, num("x"), num("y")]);
                if let Some(b) = view {
                    let k = w.map_or(1.0, |w| w / b[2]);
                    l.m = mul(l.m, [k, 0.0, 0.0, k, -b[0] * k, -b[1] * k]);
                }
                return self.kids(n, &l, depth);
            }
            "use" => {
                let to = self
                    .dom
                    .attr(n, "href")
                    .or(self.dom.attr(n, "xlink:href"))
                    .and_then(|h| h.strip_prefix('#'))
                    .and_then(|h| self.ids.get(h).copied());
                l.m = mul(l.m, [1.0, 0.0, 0.0, 1.0, num("x"), num("y")]);
                if let Some(to) = to {
                    self.node(to, &l, depth + 1);
                }
                return;
            }
            "path" => path(self.dom.attr(n, "d").unwrap_or("")),
            "rect" => {
                let (x, y, w, h) = (num("x"), num("y"), num("width"), num("height"));
                let (rx, ry) = (num("rx"), num("ry"));
                let rx = if rx > 0.0 { rx } else { ry }.min(w / 2.0);
                let ry = if ry > 0.0 { ry } else { rx }.min(h / 2.0);
                let mut p = Vec::new();
                for (cx, cy, from) in [
                    (x + w - rx, y + ry, -90.0f32),
                    (x + w - rx, y + h - ry, 0.0),
                    (x + rx, y + h - ry, 90.0),
                    (x + rx, y + ry, 180.0),
                ] {
                    for i in 0..=8 {
                        let (s, c) = (from + i as f32 * 11.25).to_radians().sin_cos();
                        p.push((cx + c * rx, cy + s * ry));
                    }
                }
                vec![(p, true)]
            }
            t @ ("circle" | "ellipse") => {
                let (rx, ry) = if t == "circle" {
                    (num("r"), num("r"))
                } else {
                    (num("rx"), num("ry"))
                };
                let (cx, cy) = (num("cx"), num("cy"));
                let p = (0..64)
                    .map(|i| {
                        let (s, c) = (i as f32 * 5.625).to_radians().sin_cos();
                        (cx + c * rx, cy + s * ry)
                    })
                    .collect();
                vec![(p, true)]
            }
            "line" => vec![(vec![(num("x1"), num("y1")), (num("x2"), num("y2"))], false)],
            t @ ("polyline" | "polygon") => {
                let p = numbers(self.dom.attr(n, "points").unwrap_or(""))
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|[x, y]| (*x, *y))
                    .collect();
                vec![(p, t == "polygon")]
            }
            _ => return,
        };
        self.shape(&lines, &l);
    }

    fn shape(&mut self, lines: &[(Vec<P>, bool)], l: &Look) {
        let to = |p: &P| {
            (
                l.m[0] * p.0 + l.m[2] * p.1 + l.m[4],
                l.m[1] * p.0 + l.m[3] * p.1 + l.m[5],
            )
        };
        let lines: Vec<(Vec<P>, bool)> = lines
            .iter()
            .map(|(p, c)| (p.iter().map(to).collect(), *c))
            .collect();
        if let Some(c) = l.fill {
            let polys: Vec<Vec<P>> = lines.iter().map(|l| l.0.clone()).collect();
            self.fill(&polys, c, l.alpha, l.even);
        }
        if let Some(c) = l.stroke.filter(|_| l.width > 0.0) {
            let k = (l.m[0] * l.m[3] - l.m[1] * l.m[2]).abs().sqrt();
            let r = (l.width * k / 2.0).max(0.25);
            let mut polys = Vec::new();
            for (p, closed) in &lines {
                let more = closed.then(|| p.first().copied()).flatten();
                let all: Vec<P> = p.iter().copied().chain(more).collect();
                for w in all.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                    let len = (dx * dx + dy * dy).sqrt();
                    if len < 1e-4 {
                        continue;
                    }
                    let (nx, ny) = (-dy / len * r, dx / len * r);
                    polys.push(vec![
                        (a.0 + nx, a.1 + ny),
                        (b.0 + nx, b.1 + ny),
                        (b.0 - nx, b.1 - ny),
                        (a.0 - nx, a.1 - ny),
                    ]);
                }
                // Round corners between the segments.
                let inner = if *closed {
                    0..all.len()
                } else {
                    1..all.len().max(2) - 1
                };
                for p in all.get(inner).unwrap_or(&[]) {
                    polys.push(
                        (0..12)
                            .map(|i| {
                                let (s, c) = (-(i as f32) * 30.0).to_radians().sin_cos();
                                (p.0 + c * r, p.1 + s * r)
                            })
                            .collect(),
                    );
                }
            }
            // All in one direction, or overlaps would cancel each other out.
            for p in &mut polys {
                let area: f32 = (0..p.len())
                    .map(|i| {
                        let (a, b) = (p[i], p[(i + 1) % p.len()]);
                        a.0 * b.1 - b.0 * a.1
                    })
                    .sum();
                if area < 0.0 {
                    p.reverse();
                }
            }
            self.fill(&polys, c, l.alpha, false);
        }
    }

    fn fill(&mut self, polys: &[Vec<P>], c: Color, alpha: f32, even: bool) {
        const SUB: usize = 4;
        let mut edges: Vec<(P, P, i32)> = Vec::new();
        for p in polys {
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if a.1 != b.1 && [a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()) {
                    edges.push(if a.1 < b.1 { (a, b, 1) } else { (b, a, -1) });
                }
            }
        }
        if edges.is_empty() {
            return;
        }
        edges.sort_by(|a, b| a.0 .1.total_cmp(&b.0 .1));
        let top = edges[0].0 .1.floor().max(0.0) as usize;
        let end = edges.iter().map(|e| e.1 .1).fold(0.0, f32::max).ceil();
        let end = (end.max(0.0) as usize).min(self.h);
        let a = f32::from(c[3]) / 255.0 * alpha;
        let mut cover = vec![0.0f32; self.w + 1];
        let mut live: Vec<usize> = Vec::new();
        let mut next = 0;
        for y in top..end {
            self.steps += 1 + live.len() / 50;
            if self.steps > MAX_STEPS * 20 {
                return;
            }
            cover.fill(0.0);
            while next < edges.len() && edges[next].0 .1 < (y + 1) as f32 {
                live.push(next);
                next += 1;
            }
            live.retain(|e| edges[*e].1 .1 > y as f32);
            for s in 0..SUB {
                let sy = y as f32 + (s as f32 + 0.5) / SUB as f32;
                let mut hits: Vec<(f32, i32)> = live
                    .iter()
                    .map(|e| &edges[*e])
                    .filter(|e| e.0 .1 <= sy && e.1 .1 > sy)
                    .map(|(p, q, d)| (p.0 + (q.0 - p.0) * (sy - p.1) / (q.1 - p.1), *d))
                    .collect();
                hits.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0;
                for h in hits.windows(2) {
                    wind += h[0].1;
                    let on = if even { wind % 2 != 0 } else { wind != 0 };
                    if !on {
                        continue;
                    }
                    let x0 = h[0].0.clamp(0.0, self.w as f32);
                    let x1 = h[1].0.clamp(0.0, self.w as f32);
                    let (i0, i1) = (x0 as usize, x1 as usize);
                    if i0 == i1 {
                        cover[i0] += x1 - x0;
                    } else {
                        cover[i0] += (i0 + 1) as f32 - x0;
                        cover[i0 + 1..i1].iter_mut().for_each(|c| *c += 1.0);
                        cover[i1] += x1 - i1 as f32;
                    }
                }
            }
            let row = &mut self.px[y * self.w..(y + 1) * self.w];
            for (p, v) in row.iter_mut().zip(&cover).filter(|(_, v)| **v > 0.0) {
                let k = (v / SUB as f32).min(1.0) * a;
                for i in 0..3 {
                    p[i] = f32::from(c[i]) * k + p[i] * (1.0 - k);
                }
                p[3] = k + p[3] * (1.0 - k);
            }
        }
    }
}

/// Lines that follow the path closely enough.
fn path(d: &str) -> Vec<(Vec<P>, bool)> {
    let b = d.as_bytes();
    let mut out: Vec<(Vec<P>, bool)> = Vec::new();
    let mut cur: Vec<P> = Vec::new();
    let (mut at, mut start): (P, P) = ((0.0, 0.0), (0.0, 0.0));
    // The last control point, for the smooth curves.
    let (mut cubic, mut quad): (Option<P>, Option<P>) = (None, None);
    let (mut i, mut cmd) = (0, b' ');
    let mut total = 0;
    'all: while total < MAX_STEPS * 4 {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        let Some(&c) = b.get(i) else { break };
        if c.is_ascii_alphabetic() {
            cmd = c;
            i += 1;
        } else if matches!(cmd, b'z' | b'Z' | b' ') {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let up = cmd.to_ascii_uppercase();
        let n = match up {
            b'M' | b'L' | b'T' => 2,
            b'H' | b'V' => 1,
            b'C' => 6,
            b'S' | b'Q' => 4,
            b'A' => 7,
            b'Z' => 0,
            _ => break,
        };
        let mut v = [0.0f32; 7];
        for (k, v) in v.iter_mut().enumerate().take(n) {
            // The two flags of an arc may be written without spaces.
            if up == b'A' && (k == 3 || k == 4) {
                while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
                    i += 1;
                }
                match b.get(i) {
                    Some(b'0') => *v = 0.0,
                    Some(b'1') => *v = 1.0,
                    _ => break 'all,
                }
                i += 1;
                continue;
            }
            let Some((x, next)) = number(b, i) else {
                break 'all;
            };
            (*v, i) = (x, next);
        }
        let o = if rel { at } else { (0.0, 0.0) };
        let p = |k: usize| (v[k] + o.0, v[k + 1] + o.1);
        let bez = |cur: &mut Vec<P>, a: P, b: P, c: P, d: P| {
            for s in 1..=16 {
                let t = s as f32 / 16.0;
                let u = 1.0 - t;
                let (k0, k1, k2, k3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                cur.push((
                    k0 * a.0 + k1 * b.0 + k2 * c.0 + k3 * d.0,
                    k0 * a.1 + k1 * b.1 + k2 * c.1 + k3 * d.1,
                ));
            }
        };
        let mirror = |c: Option<P>| c.map_or(at, |c| (2.0 * at.0 - c.0, 2.0 * at.1 - c.1));
        let (mut new_cubic, mut new_quad) = (None, None);
        if cur.is_empty() && !matches!(up, b'M' | b'Z') {
            cur.push(at);
        }
        total += 1;
        match up {
            b'M' => {
                if cur.len() > 1 {
                    out.push((std::mem::take(&mut cur), false));
                }
                at = p(0);
                start = at;
                cur = vec![at];
                // More pairs after it are lines.
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                at = p(0);
                cur.push(at);
            }
            b'H' => {
                at.0 = v[0] + o.0;
                cur.push(at);
            }
            b'V' => {
                at.1 = v[0] + o.1;
                cur.push(at);
            }
            b'C' | b'S' => {
                let (c1, c2, to) = if up == b'C' {
                    (p(0), p(2), p(4))
                } else {
                    (mirror(cubic), p(0), p(2))
                };
                bez(&mut cur, at, c1, c2, to);
                new_cubic = Some(c2);
                at = to;
                total += 16;
            }
            b'Q' | b'T' => {
                let (c, to) = if up == b'Q' {
                    (p(0), p(2))
                } else {
                    (mirror(quad), p(0))
                };
                let near = |e: P| (e.0 + (c.0 - e.0) * 2.0 / 3.0, e.1 + (c.1 - e.1) * 2.0 / 3.0);
                bez(&mut cur, at, near(at), near(to), to);
                new_quad = Some(c);
                at = to;
                total += 16;
            }
            b'A' => {
                let to = p(5);
                arc(&mut cur, at, v, to);
                at = to;
                total += 32;
            }
            _ => {
                if !cur.is_empty() {
                    out.push((std::mem::take(&mut cur), true));
                }
                at = start;
            }
        }
        (cubic, quad) = (new_cubic, new_quad);
    }
    if cur.len() > 1 {
        out.push((cur, false));
    }
    out
}

fn arc(out: &mut Vec<P>, from: P, v: [f32; 7], to: P) {
    let (mut rx, mut ry) = (v[0].abs(), v[1].abs());
    if rx < 1e-6 || ry < 1e-6 || from == to {
        out.push(to);
        return;
    }
    let (s, c) = v[2].to_radians().sin_cos();
    let (dx, dy) = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
    let (x, y) = (c * dx + s * dy, -s * dx + c * dy);
    let big = (x / rx).powi(2) + (y / ry).powi(2);
    if big > 1.0 {
        rx *= big.sqrt();
        ry *= big.sqrt();
    }
    let den = (rx * y).powi(2) + (ry * x).powi(2);
    let k = (((rx * ry).powi(2) - den) / den).max(0.0).sqrt()
        * if (v[3] != 0.0) == (v[4] != 0.0) {
            -1.0
        } else {
            1.0
        };
    let (cx, cy) = (k * rx * y / ry, -k * ry * x / rx);
    let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    let centre = (c * cx - s * cy + mid.0, s * cx + c * cy + mid.1);
    let a0 = ((y - cy) / ry).atan2((x - cx) / rx);
    let mut turn = ((-y - cy) / ry).atan2((-x - cx) / rx) - a0;
    let full = std::f32::consts::TAU;
    if v[4] != 0.0 && turn < 0.0 {
        turn += full;
    } else if v[4] == 0.0 && turn > 0.0 {
        turn -= full;
    }
    for i in 1..=32 {
        let (sa, ca) = (a0 + turn * i as f32 / 32.0).sin_cos();
        out.push((
            centre.0 + c * rx * ca - s * ry * sa,
            centre.1 + s * rx * ca + c * ry * sa,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: &Picture, x: f32, y: f32) -> [u8; 4] {
        let (w, h) = p.size;
        let i = ((y * h as f32) as usize * w as usize + (x * w as f32) as usize) * 4;
        p.pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn draws_shapes() {
        let p = file(
            "<?xml version='1.0'?><svg xmlns='x' viewBox='0 0 10 10' width='20'><defs><path id='a' d='M0 0h5v5H0z'/></defs>
             <use href='#a' fill='red'/><g transform='translate(5 5)' style='fill:#00f'><circle cx='2.5' cy='2.5' r='2.5'/></g>
             <path d='M6 1a2 2 0 104 0a2 2 0 10-4 0zm1 0a1 1 0 102 0a1 1 0 10-2 0z' fill-rule='evenodd'/>
             <path d='M0 7.5H4' stroke='currentColor' stroke-width='1' fill='none'/></svg>",
        )
        .unwrap();
        assert_eq!((p.w, p.h), (20, 20));
        assert_eq!(at(&p, 0.25, 0.25), [255, 0, 0, 255]);
        assert_eq!(at(&p, 0.75, 0.75), [0, 0, 255, 255]);
        assert_eq!(at(&p, 0.52, 0.98)[3], 0);
        assert_eq!(at(&p, 0.8, 0.1)[3], 0, "hole of the ring");
        assert_eq!(at(&p, 0.8, 0.25), [0, 0, 0, 255]);
        assert_eq!(at(&p, 0.2, 0.75), [0, 0, 0, 255]);
    }

    #[test]
    fn survives_anything() {
        for s in [
            "<svg>",
            "<svg width=1e9 height=1><path d='M'/><path d='M0 0 C'/><path d='zzz'/><path d='M0 0a1 1 0 2'/></svg>",
            "<svg id=a viewBox='0 0 1 1'><use href='#a'/><use href='#a'/><use href='#a'/></svg>",
            "<svg viewBox='0 0 1e-30 1'><polygon points='1 2 3'/><rect width='-5' height='nan'/></svg>",
        ] {
            file(s);
        }
    }
}
