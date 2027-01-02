//! Reads style sheets: rules, selectors and media queries.

use crate::dom::{Dom, Id};
use std::cell::Cell;
use std::rc::Rc;

/// What media queries are answered with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Media {
    pub width: f32,
    pub height: f32,
    pub dark: bool,
}

pub type Decls = Rc<Vec<Decl>>;

#[derive(Debug, Clone, PartialEq)]
pub struct Decl {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug)]
pub struct Rule {
    pub selector: Selector,
    pub decls: Decls,
}

#[derive(Debug, Default)]
pub struct Sheet {
    pub rules: Vec<Rule>,
    /// Addresses of `@import`.
    pub imports: Vec<String>,
}

// ------------------------------------------------------------------ scanning

/// Where the first `stop` outside of quotes, brackets and comments is.
fn scan(s: &str, stop: &[u8]) -> usize {
    let b = s.as_bytes();
    let (mut i, mut depth) = (0, 0usize);
    while i < b.len() {
        let c = b[i];
        if depth == 0 && stop.contains(&c) {
            return i;
        }
        match c {
            b'\\' => i += 1,
            b'"' | b'\'' => {
                i += 1;
                while i < b.len() && b[i] != c && b[i] != b'\n' {
                    i += 1 + usize::from(b[i] == b'\\');
                }
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                // An address may hold anything up to the bracket.
                if c == b'(' && i >= 3 && b[i - 3..i].eq_ignore_ascii_case(b"url") {
                    let quoted = b[i + 1..]
                        .iter()
                        .find(|c| !c.is_ascii_whitespace())
                        .is_some_and(|c| matches!(c, b'"' | b'\''));
                    if !quoted {
                        while i + 1 < b.len() && b[i + 1] != b')' {
                            i += 1;
                        }
                    }
                }
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// Split outside of quotes and brackets.
pub fn split(s: &str, by: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    loop {
        let at = scan(rest, &[by]);
        out.push(rest[..at].trim());
        if at >= rest.len() {
            return out;
        }
        rest = &rest[at + 1..];
    }
}

/// Split at white space outside of quotes and brackets.
pub fn words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let at = scan(rest, b" \t\r\n\x0c");
        out.push(&rest[..at]);
        rest = rest[at..].trim_start();
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        rest = match rest[at + 2..].find("*/") {
            Some(e) => &rest[at + e + 4..],
            None => "",
        };
    }
    out.push_str(rest);
    out.replace("<!--", "").replace("-->", "")
}

// --------------------------------------------------------------------- rules

pub fn parse(css: &str, media: &Media) -> Sheet {
    let mut sheet = Sheet::default();
    rules(&strip_comments(css), media, &mut sheet, 0);
    sheet
}

fn rules(css: &str, media: &Media, out: &mut Sheet, depth: usize) {
    let mut rest = css;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ';' || c == '}');
        if rest.is_empty() {
            return;
        }
        let at = scan(rest, b"{;");
        let head = rest[..at].trim();
        if rest.as_bytes().get(at) != Some(&b'{') {
            if let Some(import) = head.strip_prefix("@import") {
                if let Some((url, cond)) = import_url(import) {
                    if cond.is_empty() || matches_media(cond, media) {
                        out.imports.push(url);
                    }
                }
            }
            rest = rest.get(at + 1..).unwrap_or("");
            continue;
        }
        let inner = &rest[at + 1..];
        let end = scan(inner, b"}");
        let body = &inner[..end];
        rest = inner.get(end + 1..).unwrap_or("");
        if let Some(at_rule) = head.strip_prefix('@') {
            let (name, cond) = at_rule.split_at(
                at_rule
                    .find([' ', '(', '\n', '\t'])
                    .unwrap_or(at_rule.len()),
            );
            let inside = match name.to_ascii_lowercase().as_str() {
                "media" => matches_media(cond, media),
                "supports" => supports(cond),
                "layer" => true,
                _ => false,
            };
            if inside && depth < 16 {
                rules(body, media, out, depth + 1);
            }
            continue;
        }
        let decls = Rc::new(declarations(body));
        if decls.is_empty() {
            continue;
        }
        // One unknown selector makes the whole rule invalid.
        let list: Option<Vec<Selector>> = split(head, b',').into_iter().map(selector).collect();
        for selector in list.unwrap_or_default() {
            out.rules.push(Rule {
                selector,
                decls: decls.clone(),
            });
        }
    }
}

fn import_url(s: &str) -> Option<(String, &str)> {
    let s = s.trim();
    let first = *words(s).first()?;
    Some((url_of(first)?, s[first.len()..].trim()))
}

/// The address in `url(...)` or in quotes.
pub fn url_of(s: &str) -> Option<String> {
    let s = s.trim();
    let inner = match s.get(..4) {
        Some(p) if p.eq_ignore_ascii_case("url(") => s[4..].strip_suffix(')')?.trim(),
        _ if s.starts_with(['"', '\'']) => s,
        _ => return None,
    };
    Some(unquote(inner))
}

pub fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix(['"', '\''])
        .map_or(s, |t| t.strip_suffix(['"', '\'']).unwrap_or(t));
    unescape(s)
}

fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut code = 0u32;
        let mut n = 0;
        while let Some(d) = it.peek().and_then(|c| c.to_digit(16)).filter(|_| n < 6) {
            code = code * 16 + d;
            n += 1;
            it.next();
        }
        if n > 0 {
            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            if it.peek().is_some_and(|c| c.is_whitespace()) {
                it.next();
            }
        } else if let Some(c) = it.next().filter(|c| *c != '\n') {
            out.push(c);
        }
    }
    out
}

pub fn declarations(body: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let at = scan(rest, b";{");
        if rest.as_bytes().get(at) == Some(&b'{') && !rest[..at].trim_start().starts_with("--") {
            // A nested rule, which is not supported: skip it.
            let inner = &rest[at + 1..];
            rest = inner.get(scan(inner, b"}") + 1..).unwrap_or("");
            continue;
        }
        let at = scan(rest, b";");
        if let Some((name, value)) = rest[..at].split_once(':') {
            let name = name.trim();
            let mut value = value.trim();
            let mut important = false;
            if let Some(i) = value.rfind('!') {
                if value[i + 1..].trim().eq_ignore_ascii_case("important") {
                    important = true;
                    value = value[..i].trim();
                }
            }
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                out.push(Decl {
                    name: if name.starts_with("--") {
                        name.to_string()
                    } else {
                        name.to_ascii_lowercase()
                    },
                    value: value.to_string(),
                    important,
                });
            }
        }
        rest = rest.get(at + 1..).unwrap_or("");
    }
    out
}

/// Features of this engine, so a site can pick its simpler version.
pub fn supports(cond: &str) -> bool {
    let c = cond.trim();
    if let Some(r) = c.strip_prefix("not") {
        return !supports(r);
    }
    for (word, all) in [(" and ", true), (" or ", false)] {
        if let Some(i) = top_level(c, word) {
            let (a, b) = (supports(&c[..i]), supports(&c[i + word.len()..]));
            return if all { a && b } else { a || b };
        }
    }
    let inner = c
        .strip_prefix('(')
        .and_then(|c| c.strip_suffix(')'))
        .unwrap_or(c)
        .trim();
    if inner.starts_with('(') || inner.starts_with("not") {
        return supports(inner);
    }
    let Some((name, value)) = inner.split_once(':') else {
        return false;
    };
    let value = value.trim();
    !value.contains("color-mix")
        && !value.contains("subgrid")
        && !value.contains("sticky")
        && !matches!(
            name.trim(),
            "backdrop-filter"
                | "-webkit-backdrop-filter"
                | "animation-timeline"
                | "view-transition-name"
                | "container-type"
                | "mask-image"
                | "-webkit-mask-image"
        )
}

fn top_level(s: &str, word: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth == 0 && s[i..].starts_with(word) => return Some(i),
            _ => {}
        }
    }
    None
}

pub fn matches_media(list: &str, m: &Media) -> bool {
    split(list, b',')
        .iter()
        .any(|q| media_query(&q.to_ascii_lowercase(), m))
}

fn media_query(q: &str, m: &Media) -> bool {
    let q = q.trim();
    if let Some(r) = q.strip_prefix("not ") {
        return !media_query(r, m);
    }
    let q = q.strip_prefix("only ").unwrap_or(q);
    if let Some(i) = top_level(q, " and ") {
        return media_query(&q[..i], m) && media_query(&q[i + 5..], m);
    }
    if let Some(i) = top_level(q, " or ") {
        return media_query(&q[..i], m) || media_query(&q[i + 4..], m);
    }
    let Some(f) = q.strip_prefix('(').and_then(|q| q.strip_suffix(')')) else {
        return matches!(q, "" | "all" | "screen");
    };
    let f = f.trim();
    if f.starts_with('(') || f.starts_with("not ") {
        return media_query(f, m);
    }
    let len = |v: &str| length_px(v.trim()).unwrap_or(f32::NAN);
    if f.contains(['<', '>']) {
        return range(f, m);
    }
    let (name, value) = f
        .split_once(':')
        .map_or((f, ""), |(a, b)| (a.trim(), b.trim()));
    match name {
        "min-width" | "min-device-width" => m.width >= len(value),
        "max-width" | "max-device-width" => m.width <= len(value),
        "min-height" => m.height >= len(value),
        "max-height" => m.height <= len(value),
        "width" => m.width == len(value),
        "orientation" => (value == "landscape") == (m.width >= m.height),
        "prefers-color-scheme" => (value == "dark") == m.dark,
        // No animations here, so this is the honest answer.
        "prefers-reduced-motion" => value != "no-preference",
        "hover" | "any-hover" => value != "none",
        "pointer" | "any-pointer" => value.is_empty() || value == "fine",
        "scripting" => value == "none",
        "color" => true,
        _ => false,
    }
}

/// `(400px <= width < 900px)`
fn range(f: &str, m: &Media) -> bool {
    let mut parts = Vec::new();
    let mut rest = f;
    while let Some(i) = rest.find(['<', '>']) {
        let n = 1 + usize::from(rest.as_bytes().get(i + 1) == Some(&b'='));
        parts.push((rest[..i].trim(), &rest[i..i + n]));
        rest = &rest[i + n..];
    }
    parts.push((rest.trim(), ""));
    let val = |s: &str| match s {
        "width" => m.width,
        "height" => m.height,
        s => length_px(s).unwrap_or(f32::NAN),
    };
    parts.windows(2).all(|w| {
        let (a, b) = (val(w[0].0), val(w[1].0));
        match w[0].1 {
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            _ => a >= b,
        }
    })
}

/// A plain length as media queries use it.
fn length_px(v: &str) -> Option<f32> {
    let at = v
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(v.len());
    let n: f32 = v[..at].trim().parse().ok()?;
    match &v[at..] {
        "px" => Some(n),
        "em" | "rem" => Some(n * 16.0),
        "" if n == 0.0 => Some(0.0),
        "pt" => Some(n * 4.0 / 3.0),
        "cm" => Some(n * 37.795),
        "in" => Some(n * 96.0),
        _ => None,
    }
}

// ----------------------------------------------------------------- selectors

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Comb {
    Descendant,
    Child,
    Next,
    Later,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PseudoEl {
    Before,
    After,
    /// `::selection` and others that never produce a box here.
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    attrs: Vec<(String, u8, String, bool)>,
    pseudos: Vec<Pseudo>,
}

#[derive(Debug, Clone)]
enum Pseudo {
    /// Step, offset, counted from the end, same tag only.
    Nth(i32, i32, bool, bool),
    Only(bool),
    Is(Vec<Selector>),
    Not(Vec<Selector>),
    /// What has to be inside. `true`: as a direct child.
    Has(Vec<(bool, Selector)>),
    Root,
    Link,
    Empty,
    Checked,
    Disabled,
    Enabled,
    /// States that need a mouse or keyboard.
    Never,
}

#[derive(Debug, Clone)]
pub struct Selector {
    /// From right to left; the combinator says how a part relates to the one
    /// on its right.
    pub parts: Vec<(Compound, Comb)>,
    pub specificity: u32,
    pub pseudo: Option<PseudoEl>,
}

struct Chars<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Chars<'a> {
    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }
    fn ident(&mut self) -> Option<String> {
        let from = self.i;
        while let Some(c) = self.peek() {
            if c == '\\' {
                self.bump();
                self.bump();
            } else if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                self.bump();
            } else {
                break;
            }
        }
        (self.i > from).then(|| unescape(&self.s[from..self.i]))
    }
    /// What is in the brackets that open here.
    fn brackets(&mut self, close: u8) -> Option<&'a str> {
        self.bump()?;
        let s = self.s;
        let inner = &s[self.i..];
        let end = scan(inner, &[close]);
        if end >= inner.len() {
            return None;
        }
        self.i += end + 1;
        Some(&inner[..end])
    }
}

pub fn selector(s: &str) -> Option<Selector> {
    selector_at(s, 0)
}

fn selector_at(s: &str, depth: usize) -> Option<Selector> {
    if depth > 8 {
        return None;
    }
    let mut c = Chars { s: s.trim(), i: 0 };
    let mut parts: Vec<(Compound, Comb)> = Vec::new();
    let mut spec = 0u32;
    let mut pseudo = None;
    let mut comb = Comb::Descendant;
    loop {
        let (part, sp) = compound(&mut c, &mut pseudo, depth)?;
        spec += sp;
        parts.push((part, comb));
        let mut space = false;
        while c.peek().is_some_and(char::is_whitespace) {
            c.bump();
            space = true;
        }
        comb = match c.peek() {
            None => break,
            Some('>') => Comb::Child,
            Some('+') => Comb::Next,
            Some('~') => Comb::Later,
            Some(_) if space => Comb::Descendant,
            Some(_) => return None,
        };
        if comb != Comb::Descendant {
            c.bump();
            while c.peek().is_some_and(char::is_whitespace) {
                c.bump();
            }
        }
    }
    // Move each combinator to the part on its left.
    let combs: Vec<Comb> = parts.iter().map(|p| p.1).collect();
    for (i, p) in parts.iter_mut().enumerate() {
        p.1 = combs.get(i + 1).copied().unwrap_or(Comb::Descendant);
    }
    parts.reverse();
    Some(Selector {
        parts,
        specificity: spec,
        pseudo,
    })
}

fn compound(c: &mut Chars, el: &mut Option<PseudoEl>, depth: usize) -> Option<(Compound, u32)> {
    let mut out = Compound::default();
    let mut spec = 0;
    let from = c.i;
    while let Some(ch) = c.peek() {
        match ch {
            '*' => {
                c.bump();
            }
            '#' => {
                c.bump();
                out.id = Some(c.ident()?);
                spec += 10_000;
            }
            '.' => {
                c.bump();
                out.classes.push(c.ident()?);
                spec += 100;
            }
            '[' => {
                out.attrs.push(attribute(c.brackets(b']')?)?);
                spec += 100;
            }
            ':' => {
                c.bump();
                let double = c.peek() == Some(':');
                if double {
                    c.bump();
                }
                let name = c.ident()?.to_ascii_lowercase();
                let arg = if c.peek() == Some('(') {
                    Some(c.brackets(b')')?)
                } else {
                    None
                };
                if double || matches!(&*name, "before" | "after" | "first-line" | "first-letter") {
                    *el = Some(match &*name {
                        "before" => PseudoEl::Before,
                        "after" => PseudoEl::After,
                        _ => PseudoEl::Other,
                    });
                    spec += 1;
                    continue;
                }
                let (p, s) = pseudo_class(&name, arg, depth)?;
                out.pseudos.push(p);
                spec += s;
            }
            _ if c.i == from => {
                out.tag = Some(c.ident()?.to_ascii_lowercase());
                spec += 1;
            }
            _ => break,
        }
    }
    (c.i > from).then_some((out, spec))
}

fn pseudo_class(name: &str, arg: Option<&str>, depth: usize) -> Option<(Pseudo, u32)> {
    let list = |strict: bool| -> Option<(Vec<Selector>, u32)> {
        let mut out = Vec::new();
        for s in split(arg?, b',') {
            match selector_at(s, depth + 1) {
                Some(s) => out.push(s),
                None if strict => return None,
                None => {}
            }
        }
        let spec = out.iter().map(|s| s.specificity).max().unwrap_or(0);
        Some((out, spec))
    };
    let nth = |end, typed| {
        let (a, b) = nth(arg?)?;
        Some(Pseudo::Nth(a, b, end, typed))
    };
    let p = match name {
        "first-child" => Pseudo::Nth(0, 1, false, false),
        "last-child" => Pseudo::Nth(0, 1, true, false),
        "first-of-type" => Pseudo::Nth(0, 1, false, true),
        "last-of-type" => Pseudo::Nth(0, 1, true, true),
        "only-child" => Pseudo::Only(false),
        "only-of-type" => Pseudo::Only(true),
        "nth-child" => nth(false, false)?,
        "nth-last-child" => nth(true, false)?,
        "nth-of-type" => nth(false, true)?,
        "nth-last-of-type" => nth(true, true)?,
        "is" | "matches" | "-webkit-any" | "-moz-any" => {
            let (l, s) = list(false)?;
            return Some((Pseudo::Is(l), s));
        }
        "where" => return Some((Pseudo::Is(list(false)?.0), 0)),
        "not" => {
            let (l, s) = list(true)?;
            return Some((Pseudo::Not(l), s));
        }
        "has" => {
            let (mut l, mut spec) = (Vec::new(), 0);
            for s in split(arg?, b',') {
                let s = s.trim();
                if s.starts_with(['+', '~']) {
                    return None;
                }
                let child = s.strip_prefix('>');
                let s = selector_at(child.unwrap_or(s), depth + 1)?;
                spec = spec.max(s.specificity);
                l.push((child.is_some(), s));
            }
            return Some((Pseudo::Has(l), spec));
        }
        "root" => Pseudo::Root,
        "link" | "any-link" => Pseudo::Link,
        "empty" => Pseudo::Empty,
        "checked" => Pseudo::Checked,
        "disabled" => Pseudo::Disabled,
        "enabled" => Pseudo::Enabled,
        "host" | "host-context" | "hover" | "focus" | "active" | "visited" | "target"
        | "focus-within" | "focus-visible" | "fullscreen" | "popover-open" | "modal" | "open"
        | "indeterminate" | "invalid" | "user-invalid" | "autofill" | "placeholder-shown" => {
            Pseudo::Never
        }
        _ => return None,
    };
    Some((p, 100))
}

/// `odd`, `3`, `2n+1`, `-n + 3`
fn nth(s: &str) -> Option<(i32, i32)> {
    let s: String = s
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    match &*s {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = s.split_once('n') else {
        return Some((0, s.parse().ok()?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => a.parse().ok()?,
    };
    Some((a, if b.is_empty() { 0 } else { b.parse().ok()? }))
}

fn attribute(s: &str) -> Option<(String, u8, String, bool)> {
    let s = s.trim();
    let Some(eq) = s.find('=') else {
        return Some((s.to_ascii_lowercase(), 0, String::new(), false));
    };
    let op = s.as_bytes()[..eq]
        .last()
        .copied()
        .filter(|c| b"~|^$*".contains(c));
    let name = s[..eq - usize::from(op.is_some())].trim();
    let mut value = s[eq + 1..].trim();
    let mut ci = false;
    if let Some(v) = value.strip_suffix(" i").or(value.strip_suffix(" I")) {
        ci = true;
        value = v.trim();
    }
    Some((
        name.to_ascii_lowercase(),
        op.unwrap_or(b'='),
        unquote(value),
        ci,
    ))
}

// ------------------------------------------------------------------ matching

/// Limits how much one page can make us work on a single selector.
pub struct Matcher<'a> {
    pub dom: &'a Dom,
    budget: Cell<u32>,
}

impl<'a> Matcher<'a> {
    pub fn new(dom: &'a Dom) -> Self {
        Self {
            dom,
            budget: Cell::new(0),
        }
    }

    pub fn matches(&self, sel: &Selector, id: Id) -> bool {
        self.budget.set(5_000);
        self.rest(sel, 0, id)
    }

    fn rest(&self, sel: &Selector, at: usize, id: Id) -> bool {
        let left = self.budget.get();
        if left == 0 {
            return false;
        }
        self.budget.set(left - 1);
        if !self.compound(&sel.parts[at].0, id) {
            return false;
        }
        let Some((_, comb)) = sel.parts.get(at + 1) else {
            return true;
        };
        let parent = |n: Id| self.dom.nodes[n].parent.filter(|p| self.dom.is_element(*p));
        match comb {
            Comb::Child => parent(id).is_some_and(|p| self.rest(sel, at + 1, p)),
            Comb::Descendant => {
                let mut n = parent(id);
                while let Some(p) = n {
                    if self.rest(sel, at + 1, p) {
                        return true;
                    }
                    n = parent(p);
                }
                false
            }
            Comb::Next => self
                .siblings(id)
                .rev()
                .skip_while(|s| *s != id)
                .nth(1)
                .is_some_and(|s| self.rest(sel, at + 1, s)),
            Comb::Later => self
                .siblings(id)
                .take_while(|s| *s != id)
                .any(|s| self.rest(sel, at + 1, s)),
        }
    }

    fn siblings(&self, id: Id) -> impl DoubleEndedIterator<Item = Id> + '_ {
        let list: &[Id] = match self.dom.nodes[id].parent {
            Some(p) => &self.dom.nodes[p].children,
            None => &[],
        };
        list.iter().copied().filter(|n| self.dom.is_element(*n))
    }

    fn compound(&self, c: &Compound, id: Id) -> bool {
        if c.tag.as_deref().is_some_and(|t| t != self.dom.tag(id)) {
            return false;
        }
        if c.id.is_some() && self.dom.attr(id, "id") != c.id.as_deref() {
            return false;
        }
        if !c.classes.is_empty() {
            let have = self.dom.attr(id, "class").unwrap_or("");
            if !c
                .classes
                .iter()
                .all(|c| have.split_ascii_whitespace().any(|h| h == c))
            {
                return false;
            }
        }
        c.attrs
            .iter()
            .all(|(name, op, want, ci)| match self.dom.attr(id, name) {
                None => false,
                Some(v) if *ci => attr_test(*op, &v.to_lowercase(), &want.to_lowercase()),
                Some(v) => attr_test(*op, v, want),
            })
            && c.pseudos.iter().all(|p| self.pseudo(p, id))
    }

    fn pseudo(&self, p: &Pseudo, id: Id) -> bool {
        let same = |typed: bool| {
            let tag = self.dom.tag(id);
            self.siblings(id)
                .filter(move |s| !typed || self.dom.tag(*s) == tag)
        };
        match p {
            Pseudo::Nth(a, b, end, typed) => {
                let n = 1 + if *end {
                    same(*typed).rev().take_while(|s| *s != id).count()
                } else {
                    same(*typed).take_while(|s| *s != id).count()
                } as i32;
                match a {
                    0 => n == *b,
                    a => (n - b) % a == 0 && (n - b) / a >= 0,
                }
            }
            Pseudo::Only(typed) => same(*typed).count() == 1,
            Pseudo::Is(list) => list.iter().any(|s| self.rest(s, 0, id)),
            Pseudo::Not(list) => !list.iter().any(|s| self.rest(s, 0, id)),
            Pseudo::Has(list) => list.iter().any(|(child, s)| {
                let inner = if *child {
                    self.dom.nodes[id].children.clone()
                } else {
                    self.dom.descendants(id)
                };
                inner
                    .into_iter()
                    .any(|n| self.dom.is_element(n) && self.rest(s, 0, n))
            }),
            Pseudo::Root => self.dom.tag(id) == "html",
            Pseudo::Link => self.dom.tag(id) == "a" && self.dom.attr(id, "href").is_some(),
            Pseudo::Empty => !self.dom.nodes[id]
                .children
                .iter()
                .any(|c| !matches!(self.dom.nodes[*c].kind, crate::dom::Kind::Comment(_))),
            Pseudo::Checked => {
                matches!(self.dom.tag(id), "input" | "option") && self.dom.is_checked(id)
            }
            Pseudo::Disabled => self.dom.attr(id, "disabled").is_some(),
            Pseudo::Enabled => {
                matches!(self.dom.tag(id), "input" | "button" | "select" | "textarea")
                    && self.dom.attr(id, "disabled").is_none()
            }
            Pseudo::Never => false,
        }
    }
}

fn attr_test(op: u8, have: &str, want: &str) -> bool {
    match op {
        0 => true,
        b'=' => have == want,
        b'~' => have.split_ascii_whitespace().any(|h| h == want),
        b'|' => have == want || have.strip_prefix(want).is_some_and(|r| r.starts_with('-')),
        b'^' => !want.is_empty() && have.starts_with(want),
        b'$' => !want.is_empty() && have.ends_with(want),
        _ => !want.is_empty() && have.contains(want),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Media = Media {
        width: 1000.0,
        height: 700.0,
        dark: false,
    };

    #[test]
    fn selectors_match() {
        let d = crate::html::parse(
            "<div id=a class='x y'><p>1</p><p class=m lang=en-US>2</p><span>3</span></div>",
        );
        let m = Matcher::new(&d);
        let p2 = d
            .descendants(0)
            .into_iter()
            .find(|n| d.attr(*n, "class") == Some("m"))
            .unwrap();
        for (sel, want) in [
            ("p", true),
            ("#a > p", true),
            ("body p.m", true),
            ("html > p", false),
            (".x.y p + p", true),
            ("span ~ p", false),
            ("p:nth-child(2n)", true),
            ("p:last-of-type", true),
            ("p:last-child", false),
            ("p:not(.m, .z)", false),
            ("p:is(.q, .m):not(:first-child)", true),
            ("[lang|=en]", true),
            ("[lang$='us' i]", true),
            ("[lang^=x]", false),
            ("p:hover", false),
            ("p::before", true),
            ("p:has(a)", false),
            ("body:has(> p)", false),
        ] {
            assert_eq!(m.matches(&selector(sel).unwrap(), p2), want, "{sel}");
        }
        for bad in ["p:has(+ a)", "p >", "", ".", "p[", "a:::b"] {
            assert!(selector(bad).is_none(), "{bad}");
        }
        assert_eq!(selector("#a .b c:hover").unwrap().specificity, 10_201);
    }

    #[test]
    fn reads_rules() {
        let s = parse(
            "@charset 'x'; @import url(a.css); @import 'b.css' print;
             /* } */ a, b.c { color: red !important; background: url(data:x;y{z}) ; --V: 1 }
             @media (min-width: 900px) and (max-width:1200px) { i { top: 1px } }
             @media print { i { top: 2px } }
             @media (width < 900px) { i { top: 3px } }
             @supports (display:grid) and (not (display: subgrid)) { u { top: 4px } }
             @font-face { src: url(x) } a:has(+ b), i { top: 5px }
             p { top: 6px; &:hover { top: 7px } left: 1px",
            &M,
        );
        assert_eq!(s.imports, ["a.css"]);
        let tops: Vec<&str> = s
            .rules
            .iter()
            .flat_map(|r| r.decls.iter())
            .filter(|d| d.name == "top")
            .map(|d| d.value.as_str())
            .collect();
        assert_eq!(tops, ["1px", "4px", "6px"]);
        assert_eq!(s.rules.last().unwrap().decls.len(), 2);
        let d = &s.rules[0].decls;
        assert!(d[0].important && d[0].value == "red");
        assert_eq!(d[1].value, "url(data:x;y{z})");
        assert_eq!(d[2].name, "--V");
    }

    #[test]
    fn survives_anything() {
        for s in [
            "{",
            "}",
            "@",
            "@media",
            "a{",
            "a{b",
            "a{b:'",
            "url(",
            "\\",
            "a{b:c\\",
            "/*",
            "é{é:é}",
            "[é",
            "a\\",
        ] {
            parse(s, &M);
            let _ = selector(s);
            declarations(s);
        }
    }
}
