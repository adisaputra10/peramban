//! Turns HTML text into a [`Dom`]. Follows how browsers repair broken markup
//! for the cases that are common on real sites, not the whole specification.

use crate::dom::{Dom, Id, Kind};

/// Deeper than this, elements become siblings: layout is recursive.
const MAX_DEPTH: usize = 400;
const MAX_NODES: usize = 400_000;

pub const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const IN_HEAD: &[&str] = &[
    "base", "link", "meta", "noscript", "script", "style", "template", "title",
];
const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "ul",
];
const TABLE_PARTS: &[&str] = &[
    "caption", "col", "colgroup", "tbody", "thead", "tfoot", "tr", "td", "th",
];

pub fn parse(src: &str) -> Dom {
    let mut b = Builder::new();
    let mut p = Tokens { s: src, i: 0 };
    while p.i < src.len() && b.dom.nodes.len() < MAX_NODES {
        p.step(&mut b);
    }
    b.dom
}

/// Read the contents of an element, for `innerHTML`. The result is in `.1`.
pub fn fragment(src: &str, context: &str) -> (Dom, Id) {
    if context == "#document" {
        return (parse(src), 0);
    }
    let (before, holder) = match context {
        "table" => ("<table>", "table"),
        "tbody" | "thead" | "tfoot" => ("<table><tbody>", "tbody"),
        "tr" => ("<table><tbody><tr>", "tr"),
        "colgroup" => ("<table><colgroup>", "colgroup"),
        "select" | "optgroup" => ("<select>", "select"),
        "svg" | "g" | "defs" | "symbol" => ("<svg>", "svg"),
        _ => ("<body>", "body"),
    };
    if matches!(context, "script" | "style" | "textarea" | "title") {
        let mut dom = Dom::default();
        let id = dom.push(Kind::Text(src.to_string()));
        dom.append(0, id);
        return (dom, 0);
    }
    let dom = parse(&format!("{before}{src}"));
    let id = dom.find(holder).unwrap_or(0);
    (dom, id)
}

struct Tokens<'a> {
    s: &'a str,
    i: usize,
}

/// Where `needle` starts in `hay`, ignoring ASCII case.
fn find_ci(hay: &[u8], needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    hay.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

impl Tokens<'_> {
    fn step(&mut self, b: &mut Builder) {
        let rest = &self.s[self.i..];
        let next = rest.as_bytes().get(1).copied().unwrap_or(0);
        if !rest.starts_with('<') || !(next.is_ascii_alphabetic() || b"/!?".contains(&next)) {
            let first = rest.chars().next().map_or(1, char::len_utf8);
            let end = rest[first..].find('<').map_or(rest.len(), |e| e + first);
            self.i += end;
            b.text(&decode(&rest[..end], false));
            return;
        }
        if let Some(inside) = rest.strip_prefix("<!--") {
            let end = inside.find("-->");
            self.i += end.map_or(rest.len(), |e| e + 7);
            // Scripts use comments as marks.
            let text = inside[..end.unwrap_or(inside.len())].to_string();
            let id = b.dom.push(Kind::Comment(text));
            b.dom.append(b.top(), id);
            return;
        }
        if next == b'!' || next == b'?' {
            if find_ci(&rest.as_bytes()[..rest.len().min(9)], "<!doctype") == Some(0) {
                b.dom.quirks = false;
            }
            self.i += rest.find('>').map_or(rest.len(), |e| e + 1);
            return;
        }
        if next == b'/' {
            let end = rest.find('>').unwrap_or(rest.len());
            self.i += (end + 1).min(rest.len());
            let name = rest[2..end]
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            b.end(&name.to_ascii_lowercase());
            return;
        }
        let (tag, attrs, closed, len) = start_tag(rest);
        self.i += len;
        let raw = match tag.as_str() {
            "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => 1,
            "textarea" | "title" => 2,
            _ => 0,
        };
        let in_svg = b.in_svg();
        b.start(&tag, attrs, closed);
        if raw > 0 && !(in_svg && closed) {
            let rest = &self.s[self.i..];
            let end = find_ci(rest.as_bytes(), &format!("</{tag}")).unwrap_or(rest.len());
            let body = rest[..end].strip_prefix('\n').unwrap_or(&rest[..end]);
            b.raw(&if raw == 2 {
                decode(body, false)
            } else {
                body.to_string()
            });
            self.i += end;
        }
    }
}

type Attrs = Vec<(String, String)>;

/// Name, attributes, whether it ends in `/>`, and its length.
fn start_tag(s: &str) -> (String, Attrs, bool, usize) {
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' && b[i] != b'/' {
        i += 1;
    }
    let tag = s[1..i].to_ascii_lowercase();
    let mut attrs: Attrs = Vec::new();
    let mut closed = false;
    while i < b.len() && b[i] != b'>' {
        if b[i].is_ascii_whitespace() || b[i] == b'/' {
            closed = b[i] == b'/';
            i += 1;
            continue;
        }
        closed = false;
        let from = i;
        i += 1;
        while i < b.len() && !b[i].is_ascii_whitespace() && !b"=>/".contains(&b[i]) {
            i += 1;
        }
        let name = s[from..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut value = "";
        if b.get(j) == Some(&b'=') {
            i = j + 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let from = i;
            match b.get(i) {
                Some(&q) if q == b'"' || q == b'\'' => {
                    i += 1;
                    while i < b.len() && b[i] != q {
                        i += 1;
                    }
                    value = &s[from + 1..i];
                    i = (i + 1).min(b.len());
                }
                _ => {
                    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    value = &s[from..i];
                }
            }
        }
        if !attrs.iter().any(|(k, _)| *k == name) {
            attrs.push((name, decode(value, true)));
        }
    }
    (tag, attrs, closed, (i + 1).min(b.len()))
}

struct Builder {
    dom: Dom,
    open: Vec<Id>,
    head: Id,
    body: Id,
    in_head: bool,
}

impl Builder {
    fn new() -> Self {
        let mut dom = Dom::default();
        let el = |dom: &mut Dom, tag: &str, parent| {
            let id = dom.push(Kind::Element {
                tag: tag.into(),
                attrs: Vec::new(),
            });
            dom.append(parent, id);
            id
        };
        let html = el(&mut dom, "html", 0);
        let head = el(&mut dom, "head", html);
        let body = el(&mut dom, "body", html);
        Self {
            dom,
            open: vec![html, head],
            head,
            body,
            in_head: true,
        }
    }

    fn top(&self) -> Id {
        *self.open.last().unwrap_or(&self.body)
    }

    fn in_svg(&self) -> bool {
        self.open
            .iter()
            .any(|n| matches!(self.dom.tag(*n), "svg" | "math"))
    }

    fn leave_head(&mut self) {
        if self.in_head {
            self.in_head = false;
            self.open.truncate(1);
            self.open.push(self.body);
        }
    }

    /// The open element with one of these names, looking no further out than
    /// the nearest `until`.
    fn on_stack(&self, tags: &[&str], until: &[&str]) -> Option<usize> {
        for i in (2..self.open.len()).rev() {
            let t = self.dom.tag(self.open[i]);
            if tags.contains(&t) {
                return Some(i);
            }
            if until.contains(&t) {
                return None;
            }
        }
        None
    }

    fn close(&mut self, tags: &[&str], until: &[&str]) {
        if let Some(i) = self.on_stack(tags, until) {
            self.open.truncate(i);
        }
    }

    fn merge(&mut self, id: Id, attrs: Attrs) {
        if let Kind::Element { attrs: have, .. } = &mut self.dom.nodes[id].kind {
            for (k, v) in attrs {
                if !have.iter().any(|(h, _)| *h == k) {
                    have.push((k, v));
                }
            }
        }
    }

    fn start(&mut self, tag: &str, attrs: Attrs, closed: bool) {
        match tag {
            "html" => return self.merge(1, attrs),
            "head" => return self.merge(self.head, attrs),
            "body" => {
                self.leave_head();
                return self.merge(self.body, attrs);
            }
            "frameset" | "frame" => return,
            _ => {}
        }
        if self.in_head && !IN_HEAD.contains(&tag) {
            self.leave_head();
        }
        if self.in_svg() {
            self.insert(tag, attrs, closed || tag == "image");
            return;
        }
        const CELL: &[&str] = &["table", "td", "th", "caption", "button", "template"];
        if CLOSES_P.contains(&tag) {
            self.close(&["p"], CELL);
        }
        match tag {
            "li" => self.close(&["li"], &["ul", "ol", "menu", "table", "td", "th"]),
            "dd" | "dt" => self.close(&["dd", "dt"], &["dl", "table", "td", "th"]),
            "option" => self.close(&["option"], &["select"]),
            "optgroup" => self.close(&["option", "optgroup"], &["select"]),
            "a" => self.close(&["a"], CELL),
            "button" => self.close(&["button"], CELL),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                if matches!(
                    self.dom.tag(self.top()),
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                ) =>
            {
                self.open.pop();
            }
            _ => {}
        }
        if TABLE_PARTS.contains(&tag) {
            if self.on_stack(&["table"], &[]).is_none() {
                return;
            }
            self.table_part(tag);
        } else if self.needs_foster(tag, &attrs) {
            let table = self.on_stack(&["table"], &[]).map(|i| self.open[i]);
            let id = self.element(tag, attrs);
            if let Some(table) = table {
                self.dom.insert_before(table, id);
            }
            if !VOID.contains(&tag) && self.open.len() < MAX_DEPTH {
                self.open.push(id);
            }
            return;
        }
        self.insert(tag, attrs, VOID.contains(&tag));
    }

    /// Content between table tags that does not belong in a cell goes in front
    /// of the table.
    fn needs_foster(&self, tag: &str, attrs: &Attrs) -> bool {
        matches!(
            self.dom.tag(self.top()),
            "table" | "tbody" | "thead" | "tfoot" | "tr"
        ) && !matches!(tag, "script" | "style" | "template" | "form")
            && !(tag == "input" && attrs.iter().any(|(k, v)| k == "type" && v == "hidden"))
    }

    fn table_part(&mut self, tag: &str) {
        const T: &[&str] = &["table"];
        match tag {
            "td" | "th" => {
                self.close(&["td", "th", "caption", "colgroup"], T);
                if self.on_stack(&["tr"], T).is_none() {
                    self.table_part("tr");
                    self.insert("tr", Vec::new(), false);
                } else {
                    self.close_above(&["tr"]);
                }
            }
            "tr" => {
                self.close(&["tr", "caption", "colgroup"], T);
                if self.on_stack(&["tbody", "thead", "tfoot"], T).is_none() {
                    self.close_above(T);
                    self.insert("tbody", Vec::new(), false);
                } else {
                    self.close_above(&["tbody", "thead", "tfoot"]);
                }
            }
            "col" => {
                if self.on_stack(&["colgroup"], T).is_none() {
                    self.close_above(T);
                }
            }
            _ => self.close_above(T),
        }
    }

    /// Close everything inside the nearest of `tags`.
    fn close_above(&mut self, tags: &[&str]) {
        if let Some(i) = self.on_stack(tags, &[]) {
            self.open.truncate(i + 1);
        }
    }

    fn element(&mut self, tag: &str, attrs: Attrs) -> Id {
        self.dom.push(Kind::Element {
            tag: tag.to_string(),
            attrs,
        })
    }

    fn insert(&mut self, tag: &str, attrs: Attrs, void: bool) {
        let id = self.element(tag, attrs);
        self.dom.append(self.top(), id);
        if !void && self.open.len() < MAX_DEPTH {
            self.open.push(id);
        }
    }

    fn end(&mut self, tag: &str) {
        match tag {
            "head" => {
                if self.in_head {
                    self.leave_head();
                }
                return;
            }
            // Anything after them still belongs to the body.
            "html" | "body" => return,
            "br" => return self.start("br", Vec::new(), false),
            "p" if self.on_stack(&["p"], &["table", "td", "th"]).is_none() => {
                self.start("p", Vec::new(), false);
            }
            _ => {}
        }
        let until: &[&str] = match tag {
            "table" => &[],
            "tr" | "td" | "th" | "tbody" | "thead" | "tfoot" => &["table"],
            _ => &["table", "td", "th"],
        };
        if let Some(i) = self.on_stack(&[tag], until) {
            self.open.truncate(i);
        }
    }

    fn raw(&mut self, text: &str) {
        let id = self.dom.push(Kind::Text(text.to_string()));
        self.dom.append(self.top(), id);
    }

    fn text(&mut self, text: &str) {
        let blank = text.bytes().all(|b| b.is_ascii_whitespace());
        if self.in_head {
            if blank || self.top() != self.head {
                // Inside <noscript> in the head, for example.
                if !blank {
                    self.raw(text);
                }
                return;
            }
            self.leave_head();
        }
        if matches!(
            self.dom.tag(self.top()),
            "table" | "tbody" | "thead" | "tfoot" | "tr" | "colgroup"
        ) {
            if !blank {
                if let Some(i) = self.on_stack(&["table"], &[]) {
                    let id = self.dom.push(Kind::Text(text.to_string()));
                    self.dom.insert_before(self.open[i], id);
                }
            }
            return;
        }
        // A `<` that is only text splits it; keep one node.
        if let Some(&last) = self.dom.nodes[self.top()].children.last() {
            if let Kind::Text(t) = &mut self.dom.nodes[last].kind {
                t.push_str(text);
                return;
            }
        }
        self.raw(text);
    }
}

// ----------------------------------------------------------------- entities

const NAMED: &str = "amp & lt < gt > quot \" apos ' nbsp \u{a0} copy © reg ® trade ™ hellip … mdash — ndash – \
lsquo ‘ rsquo ’ ldquo “ rdquo ” sbquo ‚ bdquo „ laquo « raquo » lsaquo ‹ rsaquo › bull • middot · \
times × divide ÷ plusmn ± minus − deg ° micro µ para ¶ sect § dagger † Dagger ‡ permil ‰ \
euro € pound £ yen ¥ cent ¢ curren ¤ larr ← uarr ↑ rarr → darr ↓ harr ↔ lArr ⇐ rArr ⇒ hArr ⇔ \
frac12 ½ frac14 ¼ frac34 ¾ sup1 ¹ sup2 ² sup3 ³ ordf ª ordm º iexcl ¡ iquest ¿ not ¬ macr ¯ acute ´ \
cedil ¸ uml ¨ brvbar ¦ szlig ß agrave à aacute á acirc â atilde ã auml ä aring å aelig æ ccedil ç \
egrave è eacute é ecirc ê euml ë igrave ì iacute í icirc î iuml ï eth ð ntilde ñ ograve ò oacute ó \
ocirc ô otilde õ ouml ö oslash ø ugrave ù uacute ú ucirc û uuml ü yacute ý thorn þ yuml ÿ \
Agrave À Aacute Á Acirc Â Atilde Ã Auml Ä Aring Å AElig Æ Ccedil Ç Egrave È Eacute É Ecirc Ê Euml Ë \
Igrave Ì Iacute Í Icirc Î Iuml Ï ETH Ð Ntilde Ñ Ograve Ò Oacute Ó Ocirc Ô Otilde Õ Ouml Ö Oslash Ø \
Ugrave Ù Uacute Ú Ucirc Û Uuml Ü Yacute Ý THORN Þ OElig Œ oelig œ Scaron Š scaron š Yuml Ÿ fnof ƒ \
circ ˆ tilde ˜ alpha α beta β gamma γ delta δ epsilon ε theta θ lambda λ mu μ pi π rho ρ sigma σ tau τ \
phi φ chi χ psi ψ omega ω Gamma Γ Delta Δ Theta Θ Lambda Λ Pi Π Sigma Σ Phi Φ Psi Ψ Omega Ω \
infin ∞ sum ∑ prod ∏ radic √ int ∫ part ∂ asymp ≈ ne ≠ equiv ≡ le ≤ ge ≥ sub ⊂ sup ⊃ isin ∈ forall ∀ \
exist ∃ empty ∅ nabla ∇ and ∧ or ∨ cap ∩ cup ∪ there4 ∴ loz ◊ spades ♠ clubs ♣ hearts ♥ diams ♦ \
check ✓ star ☆ starf ★ phone ☎ lbrack [ rbrack ] lbrace { rbrace } lpar ( rpar ) colon : semi ; \
comma , period . excl ! quest ? num # dollar $ percnt % ast * plus + equals = sol / bsol \\ vert | \
lowbar _ grave ` commat @ hyphen ‐ hairsp \u{200a}";

fn named(name: &str) -> Option<&'static str> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static MAP: OnceLock<HashMap<&str, &str>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let words: Vec<&str> = NAMED.split(' ').collect();
        let mut m: HashMap<&str, &str> = words
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[k, v]| (*k, *v))
            .collect();
        m.extend([
            ("ensp", "\u{2002}"),
            ("emsp", "\u{2003}"),
            ("thinsp", "\u{2009}"),
            ("zwnj", "\u{200c}"),
            ("zwj", "\u{200d}"),
            ("lrm", "\u{200e}"),
            ("rlm", "\u{200f}"),
            ("shy", "\u{ad}"),
            ("Tab", "\t"),
            ("NewLine", "\n"),
            ("AMP", "&"),
            ("LT", "<"),
            ("GT", ">"),
            ("QUOT", "\""),
            ("COPY", "©"),
            ("REG", "®"),
        ]);
        m
    });
    map.get(name).copied()
}

/// Entities that also work without the closing semicolon.
const BARE: &[&str] = &["amp", "lt", "gt", "quot", "nbsp", "copy", "reg"];

pub fn decode(s: &str, in_attr: bool) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match entity(rest, in_attr) {
            Some((text, len)) => {
                out.push_str(&text);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn entity(s: &str, in_attr: bool) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.get(1) == Some(&b'#') {
        let hex = matches!(b.get(2), Some(b'x' | b'X'));
        let from = if hex { 3 } else { 2 };
        let digits = b[from..]
            .iter()
            .take_while(|c| {
                if hex {
                    c.is_ascii_hexdigit()
                } else {
                    c.is_ascii_digit()
                }
            })
            .count();
        if digits == 0 {
            return None;
        }
        let end = from + digits;
        let code = u32::from_str_radix(&s[from..end], if hex { 16 } else { 10 }).unwrap_or(0xfffd);
        // Written by editors that meant Windows-1252.
        const W1252: [u32; 32] = [
            0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160,
            0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013,
            0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178,
        ];
        let code = match code {
            0 => 0xfffd,
            0x80..=0x9f => W1252[code as usize - 0x80],
            c => c,
        };
        let c = char::from_u32(code).unwrap_or('\u{fffd}');
        return Some((c.to_string(), end + usize::from(b.get(end) == Some(&b';'))));
    }
    let len = b[1..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    let name = &s[1..1 + len];
    if b.get(1 + len) == Some(&b';') {
        return named(name).map(|v| (v.to_string(), len + 2));
    }
    // "?a=1&copy=2" in an address is not a copyright sign.
    if in_attr {
        return None;
    }
    BARE.iter()
        .find(|n| name.starts_with(**n))
        .and_then(|n| named(n).map(|v| (v.to_string(), n.len() + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tree in short form: `p(b(x),y)`.
    fn show(d: &Dom, id: Id) -> String {
        match &d.nodes[id].kind {
            Kind::Text(t) => t.trim().to_string(),
            _ => {
                let inner: Vec<String> = d.nodes[id]
                    .children
                    .iter()
                    .map(|c| show(d, *c))
                    .filter(|s| !s.is_empty())
                    .collect();
                format!("{}({})", d.tag(id), inner.join(","))
            }
        }
    }

    fn body(s: &str) -> String {
        let d = parse(s);
        show(&d, d.find("body").unwrap())
    }

    #[test]
    fn repairs_missing_end_tags() {
        assert_eq!(body("<p>a<p>b"), "body(p(a),p(b))");
        assert_eq!(
            body("<ul><li>a<li>b<ul><li>c</ul></ul>d"),
            "body(ul(li(a),li(b,ul(li(c)))),d)"
        );
        assert_eq!(body("<p>a<div>b</div>"), "body(p(a),div(b))");
        assert_eq!(body("<b>a</i></b>c</p>"), "body(b(a),c,p())");
    }

    #[test]
    fn builds_tables() {
        assert_eq!(
            body("<table><tr><td>a<td>b<tr><td>c</table>d"),
            "body(table(tbody(tr(td(a),td(b)),tr(td(c)))),d)"
        );
        assert_eq!(
            body("<table><tr>x<td>a</table>"),
            "body(x,table(tbody(tr(td(a)))))"
        );
        assert_eq!(
            body("<table><tr><td><table><tr><td>in</table>out</table>"),
            "body(table(tbody(tr(td(table(tbody(tr(td(in)))),out)))))"
        );
        assert_eq!(body("<td>x</td>"), "body(x)");
    }

    #[test]
    fn reads_attributes_entities_and_raw_text() {
        let d = parse(
            "<title>A &amp; B</title><script>if (a<b) '</p>'</script><a HREF='/?a=1&copy=2&amp;b' x>\u{e9} &lt;3 &#8364;&#x41;</a> 1 < 2",
        );
        let a = d.find("a").unwrap();
        assert_eq!(d.attr(a, "href"), Some("/?a=1&copy=2&b"));
        assert_eq!(d.attr(a, "x"), Some(""));
        assert_eq!(d.text(a), "é <3 €A");
        assert_eq!(d.text(d.find("title").unwrap()), "A & B");
        assert!(d.text(d.find("body").unwrap()).ends_with(" 1 < 2"));
        assert_eq!(d.nodes[d.find("script").unwrap()].parent, d.find("head"));
    }

    #[test]
    fn survives_anything() {
        for s in [
            "<", "</", "<!", "<a", "<a b", "<a b=", "<a b='", "&", "&#", "&#x;", "é<é", "<p/><é>",
            "<title>", "<!--",
        ] {
            parse(s);
        }
        let deep = parse(&"<div>".repeat(50_000));
        assert_eq!(deep.nodes.len(), 50_004);
    }
}
