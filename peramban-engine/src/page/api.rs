//! The functions that `dom.js` calls as `$.name(...)`. Nodes are numbers.

use super::*;
use crate::js::Host;
use crate::style::{Len, Position};

type F = fn(&mut Core, &[Arg]) -> Ret;

const NONE: Arg = Arg::Nothing;

fn a(args: &[Arg], i: usize) -> &Arg {
    args.get(i).unwrap_or(&NONE)
}
fn id(c: &Core, args: &[Arg], i: usize) -> Option<Id> {
    let n = a(args, i).num();
    (n >= 0.0 && (n as usize) < c.dom.nodes.len()).then_some(n as usize)
}
fn node(n: Option<Id>) -> Ret {
    Ret::Num(n.map_or(-1.0, |n| n as f64))
}
fn nodes(l: impl IntoIterator<Item = Id>) -> Ret {
    Ret::Nums(l.into_iter().map(|n| n as f64).collect())
}
fn nums(l: &[f32]) -> Ret {
    Ret::Nums(l.iter().map(|n| f64::from(*n)).collect())
}

/// Status, address, headers and contents of an answer, as `answer` takes them.
pub(super) fn reply(r: Option<Reply>) -> Vec<Ret> {
    match r {
        Some(r) => vec![
            Ret::Bool(true),
            Ret::Num(f64::from(r.status)),
            Ret::Str(r.url.to_string()),
            Ret::Strs(r.headers.into_iter().flat_map(|(k, v)| [k, v]).collect()),
            Ret::Bytes(r.body),
        ],
        None => vec![
            Ret::Bool(false),
            Ret::Num(0.0),
            Ret::Str(String::new()),
            Ret::Strs(Vec::new()),
            Ret::Bytes(Vec::new()),
        ],
    }
}

fn parts(u: &Url) -> Ret {
    let q = |s: Option<&str>, c: char| match s {
        Some(s) if !s.is_empty() => format!("{c}{s}"),
        _ => String::new(),
    };
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    let name = u.host_str().unwrap_or("").to_string();
    let host = match &*port {
        "" => name.clone(),
        p => format!("{name}:{p}"),
    };
    Ret::Strs(vec![
        u.to_string(),
        format!("{}:", u.scheme()),
        u.username().into(),
        u.password().unwrap_or("").into(),
        host,
        name,
        port,
        u.path().into(),
        q(u.query(), '?'),
        q(u.fragment(), '#'),
        u.origin().ascii_serialization(),
    ])
}

/// What a script wants to send: method, address, headers, contents, whether it
/// reads the answer, cookies for other sites, and whether only simple things
/// may be sent.
fn ask(c: &Core, args: &[Arg]) -> Ask {
    let mut headers = Vec::new();
    if let Arg::Strs(l) = a(args, 2) {
        for p in l.as_chunks::<2>().0 {
            headers.push((p[0].clone(), p[1].clone()));
        }
    }
    let simple = a(args, 6).on();
    if simple {
        headers.retain(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    }
    let method = a(args, 0).str();
    let fine = !method.is_empty()
        && method.bytes().all(|b| b.is_ascii_uppercase())
        && !matches!(method, "CONNECT" | "TRACE" | "TRACK");
    Ask {
        method: if fine { method.into() } else { String::new() },
        headers,
        body: match a(args, 3) {
            Arg::Bytes(b) => b.clone(),
            _ => Vec::new(),
        },
        site: Some(c.url.clone()),
        how: Some(How::Part),
        cors: a(args, 4).on(),
        credentials: a(args, 5).on(),
    }
}

fn selectors(c: &mut Core, text: &str) -> Option<Rc<Vec<Selector>>> {
    if let Some(s) = c.selectors.get(text) {
        return s.clone();
    }
    let all: Option<Vec<Selector>> = css::split(text, b',')
        .into_iter()
        .map(|s| css::selector(s.trim()))
        .collect();
    let all = all.filter(|a| !a.is_empty()).map(Rc::new);
    if c.selectors.len() > 4_000 {
        c.selectors.clear();
    }
    c.selectors.insert(text.to_string(), all.clone());
    all
}

/// `:scope` is the element that is asked.
const SCOPE: &str = "peramban-scope";

fn scoped<T>(c: &mut Core, n: Id, text: &str, f: impl FnOnce(&mut Core, &str) -> T) -> T {
    if !text.contains(":scope") || !c.dom.is_element(n) {
        return f(c, text);
    }
    let version = c.dom.version;
    c.dom.set_attr(n, SCOPE, "");
    let out = f(c, &text.replace(":scope", &format!("[{SCOPE}]")));
    c.dom.remove_attr(n, SCOPE);
    c.dom.version = version;
    out
}

fn query(c: &mut Core, args: &[Arg]) -> Ret {
    let Some(root) = id(c, args, 0) else {
        return Ret::Nums(vec![]);
    };
    let all = a(args, 2).on();
    scoped(c, root, a(args, 1).str(), |c, text| {
        let Some(sel) = selectors(c, text) else {
            return Ret::Null;
        };
        let m = css::Matcher::new(&c.dom);
        let mut out = Vec::new();
        for n in c.dom.descendants(root) {
            if c.dom.is_element(n) && sel.iter().any(|s| s.pseudo.is_none() && m.matches(s, n)) {
                out.push(n);
                if !all {
                    break;
                }
            }
        }
        nodes(out)
    })
}

fn matches(c: &mut Core, args: &[Arg]) -> Ret {
    let Some(n) = id(c, args, 0) else {
        return Ret::Bool(false);
    };
    scoped(c, n, a(args, 1).str(), |c, text| {
        let Some(sel) = selectors(c, text) else {
            return Ret::Null;
        };
        let m = css::Matcher::new(&c.dom);
        Ret::Bool(sel.iter().any(|s| s.pseudo.is_none() && m.matches(s, n)))
    })
}

fn sibling(c: &Core, n: Id, step: i32) -> Option<Id> {
    let list = &c.dom.nodes[c.dom.nodes[n].parent?].children;
    let at = list.iter().position(|k| *k == n)?;
    match step {
        1 => list.get(at + 1).copied(),
        -1 => at.checked_sub(1).map(|i| list[i]),
        2 => list[at + 1..]
            .iter()
            .find(|k| c.dom.is_element(**k))
            .copied(),
        _ => list[..at]
            .iter()
            .rev()
            .find(|k| c.dom.is_element(**k))
            .copied(),
    }
}

fn inline_style(c: &Core, n: Id) -> Vec<css::Decl> {
    c.dom
        .attr(n, "style")
        .map(css::declarations)
        .unwrap_or_default()
}

fn set_style(c: &mut Core, args: &[Arg]) -> Ret {
    let (Some(n), name) = (id(c, args, 0), a(args, 1).str()) else {
        return Ret::Nothing;
    };
    let value = a(args, 2).str().trim();
    if value.contains([';', '{', '}']) && !value.contains(['"', '\'', '(']) {
        return Ret::Nothing;
    }
    let mut all = inline_style(c, n);
    let long = format!("{name}-");
    all.retain(|d| d.name != name && !(value.is_empty() && d.name.starts_with(&long)));
    if !value.is_empty() {
        all.push(css::Decl {
            name: name.into(),
            value: value.into(),
            important: a(args, 3).on(),
        });
    }
    let text: Vec<String> = all
        .iter()
        .map(|d| {
            let strong = if d.important { " !important" } else { "" };
            format!("{}: {}{strong};", d.name, d.value)
        })
        .collect();
    if text.is_empty() {
        c.dom.remove_attr(n, "style");
    } else {
        c.dom.set_attr(n, "style", &text.join(" "));
    }
    Ret::Nothing
}

fn rect(c: &mut Core, args: &[Arg]) -> Ret {
    let Some(n) = id(c, args, 0) else {
        return Ret::Null;
    };
    c.fresh();
    let place = c.laid.as_ref().and_then(|l| l.scene.places.get(&n));
    match place {
        Some((r, fixed)) => nums(&[r.x, r.y, r.w, r.h, f32::from(u8::from(*fixed))]),
        None => Ret::Null,
    }
}

/// A value as `getComputedStyle` tells it.
fn computed(c: &mut Core, args: &[Arg]) -> Ret {
    let none = Ret::Str(String::new());
    let (Some(n), name) = (id(c, args, 0), a(args, 1).str()) else {
        return none;
    };
    c.fresh();
    let Some(l) = &c.laid else { return none };
    let Some(s) = l.styles.of.get(n).and_then(Option::as_ref) else {
        return Ret::Str(if name == "display" && c.dom.contains(0, n) {
            "none".into()
        } else {
            String::new()
        });
    };
    let px = |v: f32| format!("{}px", (v * 1000.0).round() / 1000.0);
    let place = l.scene.places.get(&n).map(|p| p.0);
    let (w, h) = place.map_or((0.0, 0.0), |r| (r.w, r.h));
    let len = |v: Len, base: f32| v.resolve(base).map_or("auto".to_string(), px);
    let color = |c: style::Color| match c[3] {
        255 => format!("rgb({}, {}, {})", c[0], c[1], c[2]),
        a => {
            let a = (f32::from(a) / 255.0 * 1000.0).round() / 1000.0;
            format!("rgba({}, {}, {}, {a})", c[0], c[1], c[2])
        }
    };
    let side = |p: &str| {
        ["top", "right", "bottom", "left"]
            .iter()
            .position(|s| *s == p)
    };
    // The names of our own lists are the words of CSS without their hyphens.
    let word = |d: String| {
        let mut out = String::new();
        for c in d.chars() {
            if c.is_ascii_uppercase() && !out.is_empty() {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        }
        out
    };
    let inner = |full: f32, a: usize, b: usize, base: f32| {
        if s.border_box {
            full
        } else {
            full - s.border_width(a)
                - s.border_width(b)
                - s.padding[a].or_zero(base)
                - s.padding[b].or_zero(base)
        }
    };
    let out = match name {
        "display" => match word(format!("{:?}", s.display)).as_str() {
            "row" => "table-row".into(),
            "cell" => "table-cell".into(),
            "row-group" => "table-row-group".into(),
            d => d.to_string(),
        },
        "position" => word(format!("{:?}", s.position)),
        "float" => word(format!("{:?}", s.float)),
        "clear" => word(format!("{:?}", s.clear)),
        "visibility" => if s.visible { "visible" } else { "hidden" }.into(),
        "width" if place.is_some() => px(inner(w, 1, 3, view_width(c)).max(0.0)),
        "height" if place.is_some() => px(inner(h, 0, 2, view_width(c)).max(0.0)),
        "width" | "height" => "auto".into(),
        "min-width" | "min-height" => "0px".into(),
        "max-width" => s.max_width.fixed().map_or("none".into(), px),
        "max-height" => s.max_height.fixed().map_or("none".into(), px),
        "color" => color(s.color),
        "background-color" => color(s.background.unwrap_or(style::CLEAR)),
        "background-image" => match s.images.first() {
            Some(Paint::Url(u)) => format!("url(\"{u}\")"),
            _ => "none".into(),
        },
        "font-size" => px(s.size),
        "font-weight" => if s.bold { "700" } else { "400" }.into(),
        "font-style" => if s.italic { "italic" } else { "normal" }.into(),
        "font-family" => word(format!("{:?}", s.family)),
        "line-height" => "normal".into(),
        "opacity" => s.opacity.to_string(),
        "z-index" => s.z.map_or("auto".into(), |z| z.to_string()),
        "overflow" | "overflow-x" | "overflow-y" => if s.overflow_hidden {
            "hidden"
        } else {
            "visible"
        }
        .into(),
        "text-align" => word(format!("{:?}", s.align)),
        "box-sizing" => if s.border_box {
            "border-box"
        } else {
            "content-box"
        }
        .into(),
        "flex-direction" => if s.column { "column" } else { "row" }.into(),
        "pointer-events" => if s.clickable { "auto" } else { "none" }.into(),
        "direction" => "ltr".into(),
        "transform" | "animation-name" | "filter" | "content" => "none".into(),
        "transition-duration" | "animation-duration" | "transition-delay" | "animation-delay" => {
            "0s".into()
        }
        "top" | "right" | "bottom" | "left" => {
            let i = side(name).unwrap_or(0);
            match s.position {
                Position::Static => "auto".into(),
                _ => len(
                    s.inset[i],
                    if i % 2 == 0 {
                        c.view.height
                    } else {
                        c.view.width
                    },
                ),
            }
        }
        _ => {
            if let Some(i) = name.strip_prefix("margin-").and_then(side) {
                s.margin[i].resolve(w).map_or("0px".into(), px)
            } else if let Some(i) = name.strip_prefix("padding-").and_then(side) {
                px(s.padding[i].or_zero(w))
            } else if let Some(i) = name
                .strip_prefix("border-")
                .and_then(|n| n.strip_suffix("-width"))
                .and_then(side)
            {
                px(s.border_width(i))
            } else if name.starts_with("--") {
                s.vars.get(name).cloned().unwrap_or_default()
            } else {
                String::new()
            }
        }
    };
    Ret::Str(out)
}

fn view_width(c: &Core) -> f32 {
    c.view.width
}

/// Text as it is seen: without what is hidden, with line breaks.
fn inner_text(c: &mut Core, args: &[Arg]) -> Ret {
    let Some(root) = id(c, args, 0) else {
        return Ret::Str(String::new());
    };
    c.fresh();
    let Some(l) = &c.laid else {
        return Ret::Str(c.dom.text(root));
    };
    let mut out = String::new();
    // A number is a node to read; `None` ends a block.
    let mut todo: Vec<Option<Id>> = vec![Some(root)];
    let line = |out: &mut String| {
        while out.ends_with(' ') {
            out.pop();
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    };
    while let Some(n) = todo.pop() {
        let Some(n) = n else {
            line(&mut out);
            continue;
        };
        match &c.dom.nodes[n].kind {
            Kind::Text(t) => {
                for ch in t.chars() {
                    let ch = if ch.is_ascii_whitespace() { ' ' } else { ch };
                    if ch != ' ' || !(out.is_empty() || out.ends_with([' ', '\n'])) {
                        out.push(ch);
                    }
                }
            }
            Kind::Element { tag, .. } => {
                if tag == "br" {
                    out.push('\n');
                    continue;
                }
                let Some(Some(s)) = l.styles.of.get(n) else {
                    continue;
                };
                let block = !matches!(
                    s.display,
                    style::Display::Inline
                        | style::Display::InlineBlock
                        | style::Display::InlineFlex
                        | style::Display::Contents
                );
                if block && n != root {
                    line(&mut out);
                    todo.push(None);
                }
                todo.extend(c.dom.nodes[n].children.iter().rev().map(|k| Some(*k)));
            }
            _ => {}
        }
    }
    Ret::Str(out.trim().to_string())
}

fn before(c: &Core, x: Id, y: Id) -> bool {
    let path = |mut n: Id| {
        let mut p = vec![n];
        while let Some(up) = c.dom.nodes[n].parent {
            p.push(up);
            n = up;
        }
        p.reverse();
        p
    };
    let (p, q) = (path(x), path(y));
    let same = p.iter().zip(&q).take_while(|(a, b)| a == b).count();
    if same == 0 {
        return x < y;
    }
    match (p.get(same), q.get(same)) {
        (Some(a), Some(b)) => {
            let list = &c.dom.nodes[p[same - 1]].children;
            list.iter().position(|k| k == a) < list.iter().position(|k| k == b)
        }
        (None, _) => true,
        _ => false,
    }
}

fn special(c: &mut Core, args: &[Arg]) -> Ret {
    let Some(root) = id(c, args, 0) else {
        return Ret::Nums(vec![]);
    };
    let want = a(args, 1).str().to_string();
    let all = std::iter::once(root).chain(c.dom.descendants(root));
    nodes(all.filter(|n| match &*want {
        "custom" => c.dom.tag(*n).contains('-'),
        t => c.dom.tag(*n) == t,
    }))
}

/// Move the page under the window.
fn scroll_to(c: &mut Core, x: f32, y: f32) {
    if !c.is_laid() {
        c.lay();
    }
    let old = c.scroll;
    c.scroll = (x, y);
    c.clamp();
    if c.scroll != old {
        (c.tell)(Event::Scroll(c.scroll.0, c.scroll.1));
    }
}

fn now(c: &Core) -> f64 {
    (c.start.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

const API: &[(&str, F)] = &[
    ("now", |c, _| Ret::Num(now(c))),
    ("log", |c, v| {
        if c.log {
            let text: String = a(v, 1).str().chars().take(3_000).collect();
            eprintln!("[{}] {text}", a(v, 0).str());
        }
        Ret::Nothing
    }),
    // ---- nodes
    ("kind", |c, v| {
        Ret::Num(match id(c, v, 0).map(|n| &c.dom.nodes[n].kind) {
            Some(Kind::Element { .. }) => 1.0,
            Some(Kind::Text(_)) => 3.0,
            Some(Kind::Comment(_)) => 8.0,
            Some(Kind::Document) => 9.0,
            _ => 11.0,
        })
    }),
    ("tag", |c, v| {
        Ret::Str(id(c, v, 0).map_or("", |n| c.dom.tag(n)).into())
    }),
    ("create", |c, v| {
        let text = a(v, 1).str().to_string();
        let n = c.dom.push(match a(v, 0).str() {
            "#text" => Kind::Text(text),
            "#comment" => Kind::Comment(text),
            "#fragment" => Kind::Fragment,
            tag => Kind::Element {
                tag: tag.to_string(),
                attrs: Vec::new(),
            },
        });
        node(Some(n))
    }),
    ("parse", |c, v| {
        let (dom, root) = crate::html::fragment(a(v, 0).str(), a(v, 1).str());
        let holder = c.dom.push(Kind::Fragment);
        for k in dom.nodes[root].children.clone() {
            let n = c.dom.copy(Some(&dom), k, true);
            c.dom.append(holder, n);
        }
        node(Some(holder))
    }),
    ("copy", |c, v| {
        let Some(n) = id(c, v, 0) else {
            return node(None);
        };
        node(Some(c.dom.copy(None, n, a(v, 1).on())))
    }),
    ("parent", |c, v| {
        node(id(c, v, 0).and_then(|n| c.dom.nodes[n].parent))
    }),
    ("kids", |c, v| {
        nodes(id(c, v, 0).map_or(vec![], |n| c.dom.nodes[n].children.clone()))
    }),
    ("elements", |c, v| {
        let all = id(c, v, 0).map_or(vec![], |n| c.dom.nodes[n].children.clone());
        nodes(all.into_iter().filter(|n| c.dom.is_element(*n)))
    }),
    ("child", |c, v| {
        let Some(n) = id(c, v, 0) else {
            return node(None);
        };
        let l = &c.dom.nodes[n].children;
        node(
            if a(v, 1).num() < 0.0 {
                l.last()
            } else {
                l.first()
            }
            .copied(),
        )
    }),
    ("sibling", |c, v| {
        node(id(c, v, 0).and_then(|n| sibling(c, n, a(v, 1).num() as i32)))
    }),
    ("connected", |c, v| {
        Ret::Bool(id(c, v, 0).is_some_and(|n| c.dom.contains(0, n)))
    }),
    ("contains", |c, v| {
        Ret::Bool(matches!((id(c, v, 0), id(c, v, 1)), (Some(x), Some(y)) if c.dom.contains(x, y)))
    }),
    ("before", |c, v| {
        Ret::Bool(matches!((id(c, v, 0), id(c, v, 1)), (Some(x), Some(y)) if before(c, x, y)))
    }),
    ("insert", |c, v| {
        let (Some(p), Some(n)) = (id(c, v, 0), id(c, v, 1)) else {
            return Ret::Bool(false);
        };
        let b = id(c, v, 2);
        Ret::Bool(c.dom.insert(p, n, b))
    }),
    ("detach", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.detach(n);
        }
        Ret::Nothing
    }),
    ("clear", |c, v| {
        if let Some(n) = id(c, v, 0) {
            for k in std::mem::take(&mut c.dom.nodes[n].children) {
                c.dom.nodes[k].parent = None;
            }
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("text", |c, v| {
        Ret::Str(id(c, v, 0).map_or(String::new(), |n| c.dom.text(n)))
    }),
    ("innerText", inner_text),
    ("data", |c, v| {
        Ret::Str(match id(c, v, 0).map(|n| &c.dom.nodes[n].kind) {
            Some(Kind::Text(t) | Kind::Comment(t)) => t.clone(),
            _ => String::new(),
        })
    }),
    ("setData", |c, v| {
        if let Some(n) = id(c, v, 0) {
            if let Kind::Text(t) | Kind::Comment(t) = &mut c.dom.nodes[n].kind {
                if t != a(v, 1).str() {
                    *t = a(v, 1).str().to_string();
                    c.dom.version += 1;
                }
            }
        }
        Ret::Nothing
    }),
    ("html", |c, v| {
        Ret::Str(id(c, v, 0).map_or(String::new(), |n| c.dom.html(n, a(v, 1).on())))
    }),
    ("attr", |c, v| {
        id(c, v, 0)
            .and_then(|n| c.dom.attr(n, a(v, 1).str()))
            .map(str::to_string)
            .into()
    }),
    ("attrs", |c, v| {
        Ret::Strs(match id(c, v, 0).map(|n| &c.dom.nodes[n].kind) {
            Some(Kind::Element { attrs, .. }) => attrs.iter().map(|a| a.0.clone()).collect(),
            _ => Vec::new(),
        })
    }),
    ("setAttr", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.set_attr(n, a(v, 1).str(), a(v, 2).str());
        }
        Ret::Nothing
    }),
    ("removeAttr", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.remove_attr(n, a(v, 1).str());
        }
        Ret::Nothing
    }),
    ("query", query),
    ("matches", matches),
    ("byId", |c, v| {
        let (root, want) = (id(c, v, 0).unwrap_or(0), a(v, 1).str());
        let mut hits = (0..c.dom.nodes.len())
            .filter(|n| c.dom.attr(*n, "id") == Some(want) && c.dom.contains(root, *n));
        let first = hits.next();
        let more: Vec<Id> = hits.collect();
        node(first.map(|f| {
            more.into_iter()
                .fold(f, |f, n| if before(c, n, f) { n } else { f })
        }))
    }),
    ("special", special),
    ("touch", |c, _| {
        c.dom.version += 1;
        Ret::Nothing
    }),
    ("quirks", |c, _| Ret::Bool(c.dom.quirks)),
    // ---- looks
    ("rect", rect),
    ("css", computed),
    ("styleGet", |c, v| {
        let Some(n) = id(c, v, 0) else {
            return Ret::Str(String::new());
        };
        let all = inline_style(c, n);
        let name = a(v, 1).str();
        Ret::Str(if name.is_empty() {
            let l: Vec<String> = all.into_iter().map(|d| d.name).collect();
            l.join(" ")
        } else {
            let hit = all.into_iter().rev().find(|d| d.name == name);
            hit.map_or(String::new(), |d| d.value)
        })
    }),
    ("styleSet", set_style),
    ("sheet", |c, v| {
        let u = a(v, 0).str();
        let here = matches!(c.sheets.get(u), Some(Some(_)));
        c.sheet(u);
        c.dom.version += 1;
        Ret::Bool(here)
    }),
    ("extra", |c, v| {
        if let Some(n) = id(c, v, 0) {
            let text = full_urls(a(v, 1).str(), &c.base);
            c.extra.insert(n, text);
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("supports", |_, v| Ret::Bool(css::supports(a(v, 0).str()))),
    ("media", |c, v| {
        Ret::Bool(css::matches_media(a(v, 0).str(), &c.media()))
    }),
    ("view", |c, _| nums(&[c.view.width, c.view.height])),
    ("pageSize", |c, _| {
        c.fresh();
        let l = c.laid.as_ref();
        l.map_or(nums(&[0.0, 0.0]), |l| {
            nums(&[l.scene.width, l.scene.height])
        })
    }),
    ("scrolled", |c, _| nums(&[c.scroll.0, c.scroll.1])),
    ("scroll", |c, v| {
        scroll_to(c, a(v, 0).num() as f32, a(v, 1).num() as f32);
        Ret::Nothing
    }),
    ("jump", |c, v| {
        let name = a(v, 0).str();
        let name = String::from_utf8_lossy(&percent(name)).into_owned();
        c.fresh();
        let at = c.laid.as_ref().and_then(|l| {
            let top = (name.is_empty() || name == "top").then_some(0.0);
            l.scene.anchors.get(&name).copied().or(top)
        });
        if let Some(y) = at {
            scroll_to(c, c.scroll.0, y);
        }
        Ret::Nothing
    }),
    ("stamp", |c, _| {
        c.fresh();
        let n = c.laid.as_ref().map_or(0, |l| l.version);
        Ret::Str(format!("{n} {:?} {:?}", c.scroll, c.view))
    }),
    ("at", |c, v| {
        c.fresh();
        let (x, y) = (a(v, 0).num() as f32, a(v, 1).num() as f32);
        node(
            c.laid
                .as_ref()
                .and_then(|l| l.scene.element_at(x, y, c.scroll)),
        )
    }),
    // ---- pictures
    ("source", |c, v| {
        let u = id(c, v, 0).and_then(|n| c.source(n));
        u.into()
    }),
    ("picture", |c, v| {
        let Some(u) = id(c, v, 0).and_then(|n| c.source(n)) else {
            return Ret::Null;
        };
        match c.pictures.get(&u) {
            Some(p) => nums(&[p.w as f32, p.h as f32]),
            None if c.failed.contains(&u) => nums(&[0.0, 0.0]),
            None => Ret::Null,
        }
    }),
    ("wantPicture", |c, v| {
        let u = a(v, 0).str();
        if c.pictures.contains_key(u) || c.failed.contains(u) {
            return Ret::Bool(true);
        }
        c.want(u);
        Ret::Bool(!c.tried.contains(u))
    }),
    ("showing", |c, v| {
        let u = a(v, 0).str();
        let all = c.dom.descendants(0);
        nodes(
            all.into_iter()
                .filter(|n| c.dom.tag(*n) == "img" && c.source(*n).as_deref() == Some(u)),
        )
    }),
    // ---- fields
    ("value", |c, v| {
        Ret::Str(id(c, v, 0).map_or(String::new(), |n| c.dom.value(n)))
    }),
    ("setValue", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.values.insert(n, a(v, 1).str().to_string());
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("checked", |c, v| {
        Ret::Bool(id(c, v, 0).is_some_and(|n| c.dom.is_checked(n)))
    }),
    ("check", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.checked.insert(n, a(v, 1).on());
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("resetField", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.dom.values.remove(&n);
            c.dom.checked.remove(&n);
            for o in c.dom.options(n) {
                c.dom.checked.remove(&o);
            }
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("picked", |c, v| {
        node(id(c, v, 0).and_then(|n| c.dom.picked(n)))
    }),
    ("options", |c, v| {
        nodes(id(c, v, 0).map_or(vec![], |n| c.dom.options(n)))
    }),
    ("caret", |c, v| {
        let new = id(c, v, 0).map(|n| (n, a(v, 1).num() as usize));
        if c.caret != new {
            c.caret = new;
            c.dom.version += 1;
        }
        Ret::Nothing
    }),
    ("choose", |c, v| {
        if let Some(n) = id(c, v, 0) {
            let all = c.dom.options(n);
            let pick = c.dom.picked(n);
            let at = all.iter().position(|o| Some(*o) == pick).unwrap_or(0);
            let names = all.iter().map(|o| c.dom.label(*o)).collect();
            let (x, y) = (a(v, 1).num() as f32, a(v, 2).num() as f32);
            (c.tell)(Event::Choose(n, x, y, names, at));
        }
        Ret::Nothing
    }),
    ("hover", |_, _| Ret::Nothing),
    // ---- addresses
    ("address", |c, v| {
        if let Arg::Str(u) = a(v, 0) {
            if let Ok(u) = Url::parse(u) {
                c.url = u;
                c.work
                    .page
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone_from(&c.url);
                (c.tell)(Event::Address(c.url.to_string()));
            }
        }
        Ret::Str(c.url.to_string())
    }),
    ("base", |c, _| Ret::Str(c.base.to_string())),
    ("resolve", |c, v| {
        let u = a(v, 0).str();
        Ret::Str(c.base.join(u.trim()).map_or(u.to_string(), String::from))
    }),
    ("referrer", |c, _| {
        // Other sites only learn which site it was.
        Ret::Str(match Url::parse(&c.referrer) {
            Ok(r) if r.origin() == c.url.origin() => r.to_string(),
            Ok(r) => r.origin().ascii_serialization() + "/",
            Err(_) => String::new(),
        })
    }),
    ("url", |_, v| {
        let base = match a(v, 1) {
            Arg::Str(b) => match Url::parse(b) {
                Ok(b) => Some(b),
                Err(_) => return Ret::Null,
            },
            _ => None,
        };
        let u = Url::options().base_url(base.as_ref()).parse(a(v, 0).str());
        u.map_or(Ret::Null, |u| parts(&u))
    }),
    ("urlSet", |_, v| {
        let Ok(mut u) = Url::parse(a(v, 0).str()) else {
            return Ret::Null;
        };
        let to = a(v, 2).str();
        let some = |p: char| Some(to.strip_prefix(p).unwrap_or(to)).filter(|t| !t.is_empty());
        let ok = match a(v, 1).str() {
            "protocol" => u.set_scheme(to.trim_end_matches(':')).is_ok(),
            "username" => u.set_username(to).is_ok(),
            "password" => u.set_password(some('\0')).is_ok(),
            "host" => match to.rsplit_once(':') {
                Some((h, p)) if p.parse::<u16>().is_ok() => {
                    u.set_host(Some(h)).is_ok() && u.set_port(p.parse().ok()).is_ok()
                }
                _ => u.set_host(Some(to)).is_ok(),
            },
            "hostname" => u.set_host(Some(to)).is_ok(),
            "port" => u.set_port(to.parse().ok()).is_ok(),
            "pathname" => {
                u.set_path(to);
                true
            }
            "search" => {
                u.set_query(some('?'));
                true
            }
            _ => {
                u.set_fragment(some('#'));
                true
            }
        };
        if ok {
            parts(&u)
        } else {
            Ret::Null
        }
    }),
    ("go", |c, v| {
        let Ok(u) = Url::parse(a(v, 0).str()) else {
            return Ret::Nothing;
        };
        // A site must not lead to files on this computer.
        let fresh = a(v, 4).on();
        if matches!(u.scheme(), "http" | "https") && (!fresh || c.by_user()) {
            let to = Start {
                url: u.to_string(),
                method: a(v, 1).str().into(),
                kind: a(v, 2).str().into(),
                body: match a(v, 3) {
                    Arg::Bytes(b) => b.clone(),
                    _ => Vec::new(),
                },
                referrer: c.url.to_string(),
            };
            (c.tell)(Event::Go(to, fresh));
        }
        Ret::Nothing
    }),
    ("history", |c, v| {
        (c.tell)(Event::History(a(v, 0).num() as i32));
        Ret::Nothing
    }),
    ("other", |c, _| {
        (c.tell)(Event::Better);
        Ret::Nothing
    }),
    ("played", |c, _| {
        // Only when the user asked for it, not for a video that starts alone.
        if c.by_user() {
            (c.tell)(Event::Better);
        }
        Ret::Nothing
    }),
    ("cookie", |c, _| {
        let jar = &c.work.o.cookies;
        Ret::Str(jar.get(&c.url, Some(&c.url), How::Script))
    }),
    ("setCookie", |c, v| {
        c.work.o.cookies.set(&c.url, a(v, 0).str(), How::Script);
        Ret::Nothing
    }),
    // ---- videos and sounds
    ("filmOpen", |c, v| {
        let Some(n) = id(c, v, 0) else {
            return Ret::Bool(false);
        };
        let bytes = match a(v, 2) {
            Arg::Bytes(b) => Some((b.clone(), a(v, 3).str().to_string())),
            _ => None,
        };
        let url = a(v, 1).str().to_string();
        Ret::Bool(c.open_film(n, &url, bytes))
    }),
    ("filmClose", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.close_film(n);
        }
        Ret::Nothing
    }),
    ("filmDo", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.film_do(n, a(v, 1).str(), a(v, 2).num());
        }
        Ret::Nothing
    }),
    ("filmLost", |c, v| {
        if let Some(n) = id(c, v, 0) {
            c.film_lost(n);
        }
        Ret::Nothing
    }),
    ("film", |c, v| {
        let p = id(c, v, 0).and_then(|n| c.player(n));
        match p.map(|p| p.info()) {
            Some(i) => Ret::Nums(vec![
                i.time,
                i.duration,
                f64::from(i.size.0),
                f64::from(i.size.1),
                f64::from(i.ready),
                f64::from(u8::from(i.ended)),
                f64::from(u8::from(i.seeking)),
            ]),
            None => Ret::Null,
        }
    }),
    ("filmRanges", |c, v| {
        let b = a(v, 1).num();
        let p = id(c, v, 0).and_then(|n| c.player(n));
        Ret::Nums(p.map_or(Vec::new(), |p| p.ranges((b >= 0.0).then_some(b as usize))))
    }),
    ("streams", |_, v| {
        Ret::Bool(crate::media::can_stream(a(v, 0).str()))
    }),
    ("bufferAdd", |c, v| {
        let p = id(c, v, 0).and_then(|n| c.player(n));
        let b = p.and_then(|p| p.add(a(v, 1).str()));
        Ret::Num(b.map_or(-1.0, |b| b as f64))
    }),
    ("bufferFill", |c, v| {
        let p = id(c, v, 0).and_then(|n| c.player(n));
        let (b, Arg::Bytes(data)) = (a(v, 1).num() as usize, a(v, 2)) else {
            return Ret::Bool(false);
        };
        Ret::Bool(p.is_some_and(|p| p.append(b, data)))
    }),
    ("bufferDo", |c, v| {
        let p = id(c, v, 0).and_then(|n| c.player(n));
        let (b, what) = (a(v, 1).num() as usize, a(v, 2).str());
        let (x, y) = (a(v, 3).num(), a(v, 4).num());
        Ret::Bool(p.is_some_and(|p| p.buffer(b, what, x, y)))
    }),
    ("grip", |c, v| {
        let (x, y) = (a(v, 1).num() as f32, a(v, 2).num() as f32);
        let hit = id(c, v, 0).and_then(|n| c.grip(n, x, y, a(v, 3).str()));
        hit.map_or(Ret::Null, |(name, at)| {
            Ret::List(vec![Ret::Str(name.into()), Ret::Num(at)])
        })
    }),
    ("touched", |c, _| Ret::Bool(c.touched.is_some())),
    // ---- requests
    ("send", |c, v| {
        let ask = ask(c, v.get(2..).unwrap_or(&[]));
        let script = a(v, 1).str() == "script";
        let url = a(v, 3).str().to_string();
        c.work
            .add(Job::Data(a(v, 0).num() as u64, Box::new(ask), url, script));
        Ret::Nothing
    }),
    ("sendNow", |c, v| {
        let ask = ask(c, v.get(1..).unwrap_or(&[]));
        let r = c.work.data(&ask, a(v, 2).str(), &c.url, false).ok();
        Ret::List(reply(r))
    }),
    ("abort", |c, v| {
        c.dropped.insert(a(v, 0).num() as u64);
        Ret::Nothing
    }),
    // ---- bytes
    ("utf8", |_, v| {
        let Arg::Bytes(b) = a(v, 0) else {
            return Ret::Str(String::new());
        };
        let label = a(v, 1).str();
        let e = encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        Ret::Str(e.decode(b).0.into_owned())
    }),
    ("zip", |_, v| {
        let Arg::Bytes(b) = a(v, 0) else {
            return Ret::Null;
        };
        crate::net::zip(b, a(v, 1).str()).map_or(Ret::Null, Ret::Bytes)
    }),
    ("unzip", |_, v| {
        let Arg::Bytes(b) = a(v, 0) else {
            return Ret::Null;
        };
        crate::net::unzip(b, a(v, 1).str()).map_or(Ret::Null, Ret::Bytes)
    }),
    ("bytes", |_, v| {
        Ret::Bytes(a(v, 0).str().as_bytes().to_vec())
    }),
    ("random", |_, v| {
        let mut b = vec![0; (a(v, 0).num() as usize).min(65_536)];
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.secure_random.fill(&mut b);
        Ret::Bytes(b)
    }),
    ("copyText", |c, v| {
        if c.by_user() {
            (c.tell)(Event::Copy(a(v, 0).str().into()));
        }
        Ret::Nothing
    }),
    ("agent", |c, _| Ret::Str(c.agent.clone())),
];

impl Host for Shared {
    fn names(&self) -> Vec<&'static str> {
        API.iter().map(|a| a.0).collect()
    }

    fn call(&self, which: usize, args: &[Arg]) -> Ret {
        let (Some((_, f)), Ok(mut c)) = (API.get(which), self.0.try_borrow_mut()) else {
            return Ret::Nothing;
        };
        f(&mut c, args)
    }

    fn resolve(&self, name: &str, from: &str) -> Option<String> {
        let c = self.0.borrow();
        if name.starts_with(['/', '.']) {
            return Some(Url::parse(from).ok()?.join(name).ok()?.to_string());
        }
        if let Ok(u) = Url::parse(name) {
            return Some(u.to_string());
        }
        // `<script type=importmap>` gives names to addresses.
        let map =
            c.dom.descendants(0).into_iter().find(|n| {
                c.dom.tag(*n) == "script" && c.dom.attr(*n, "type") == Some("importmap")
            })?;
        let text = c.dom.text(map);
        let entry = |key: &str| {
            let at = text.find(&format!("\"{key}\""))?;
            let v = text[at + key.len() + 2..].trim_start().strip_prefix(':')?;
            v.trim_start().strip_prefix('"')?.split('"').next()
        };
        let to = match entry(name) {
            Some(t) => t.to_string(),
            None => {
                let (dir, rest) = name.split_at(name.find('/')? + 1);
                format!("{}{rest}", entry(dir)?)
            }
        };
        Some(c.base.join(&to).ok()?.to_string())
    }

    fn module(&self, url: &str) -> Option<String> {
        let c = self.0.borrow();
        let ask = Ask {
            cors: true,
            ..c.work.part(&c.url)
        };
        let r = c.work.data(&ask, url, &c.url, true).ok()?;
        (r.status < 400).then(|| decode(&r))
    }
}
