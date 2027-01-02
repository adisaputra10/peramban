//! The document tree: every node lives in one list and refers to others by index.

use std::collections::HashMap;

pub type Id = usize;

#[derive(Debug)]
pub enum Kind {
    Document,
    Element {
        tag: String,
        attrs: Vec<(String, String)>,
    },
    Text(String),
    Comment(String),
    /// Holds nodes that are not part of the page yet.
    Fragment,
}

#[derive(Debug)]
pub struct Node {
    pub parent: Option<Id>,
    pub children: Vec<Id>,
    pub kind: Kind,
}

#[derive(Debug)]
pub struct Dom {
    /// No `<!doctype>`: a few old rules apply.
    pub quirks: bool,
    pub nodes: Vec<Node>,
    /// What the user or a script put into form fields.
    pub values: HashMap<Id, String>,
    pub checked: HashMap<Id, bool>,
    /// Goes up with every change.
    pub version: u64,
}

impl Default for Dom {
    fn default() -> Self {
        Self {
            quirks: true,
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                kind: Kind::Document,
            }],
            values: HashMap::new(),
            checked: HashMap::new(),
            version: 0,
        }
    }
}

impl Dom {
    pub fn push(&mut self, kind: Kind) -> Id {
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind,
        });
        self.nodes.len() - 1
    }

    pub fn append(&mut self, parent: Id, child: Id) {
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    /// Put `child` into `parent`, in front of `before` or at the end. It leaves
    /// its old place. Nothing happens if that would make a loop.
    pub fn insert(&mut self, parent: Id, child: Id, before: Option<Id>) -> bool {
        if before == Some(child) {
            return true;
        }
        if self.contains(child, parent) {
            return false;
        }
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        let list = &mut self.nodes[parent].children;
        let at = before
            .and_then(|b| list.iter().position(|c| *c == b))
            .unwrap_or(list.len());
        list.insert(at, child);
        self.version += 1;
        true
    }

    pub fn insert_before(&mut self, sibling: Id, child: Id) {
        if let Some(parent) = self.nodes[sibling].parent {
            self.insert(parent, child, Some(sibling));
        }
    }

    pub fn detach(&mut self, id: Id) {
        if let Some(p) = self.nodes[id].parent.take() {
            self.nodes[p].children.retain(|c| *c != id);
            self.version += 1;
        }
    }

    /// Is `id` the same as `outer`, or inside it?
    pub fn contains(&self, outer: Id, id: Id) -> bool {
        let mut n = Some(id);
        while let Some(i) = n {
            if i == outer {
                return true;
            }
            n = self.nodes[i].parent;
        }
        false
    }

    pub fn set_attr(&mut self, id: Id, name: &str, value: &str) {
        if let Kind::Element { attrs, .. } = &mut self.nodes[id].kind {
            match attrs.iter_mut().find(|(k, _)| k == name) {
                Some((_, v)) if v == value => return,
                Some((_, v)) => *v = value.to_string(),
                None => attrs.push((name.to_string(), value.to_string())),
            }
            self.version += 1;
        }
    }

    pub fn remove_attr(&mut self, id: Id, name: &str) {
        if let Kind::Element { attrs, .. } = &mut self.nodes[id].kind {
            let n = attrs.len();
            attrs.retain(|(k, _)| k != name);
            self.version += u64::from(attrs.len() != n);
        }
    }

    /// Copy a node, perhaps with everything in it, from `from` or this tree.
    pub fn copy(&mut self, from: Option<&Dom>, id: Id, deep: bool) -> Id {
        let copy = |k: &Kind| match k {
            Kind::Element { tag, attrs } => Kind::Element {
                tag: tag.clone(),
                attrs: attrs.clone(),
            },
            Kind::Text(t) => Kind::Text(t.clone()),
            Kind::Comment(t) => Kind::Comment(t.clone()),
            Kind::Document | Kind::Fragment => Kind::Fragment,
        };
        let root = copy(&from.unwrap_or(self).nodes[id].kind);
        let root = self.push(root);
        let mut todo = vec![(id, root)];
        while let Some((old, new)) = todo.pop() {
            if !deep {
                break;
            }
            for i in 0..from.unwrap_or(self).nodes[old].children.len() {
                let of = from.unwrap_or(self);
                let c = of.nodes[old].children[i];
                let kind = copy(&of.nodes[c].kind);
                let n = self.push(kind);
                self.append(new, n);
                todo.push((c, n));
            }
        }
        root
    }

    /// The HTML of what is in `id`, or of `id` itself as well.
    pub fn html(&self, id: Id, outer: bool) -> String {
        enum Step<'a> {
            Open(Id),
            Close(&'a str),
        }
        let mut out = String::new();
        let mut todo: Vec<Step> = if outer {
            vec![Step::Open(id)]
        } else {
            let kids = self.nodes[id].children.iter().rev();
            kids.map(|c| Step::Open(*c)).collect()
        };
        while let Some(s) = todo.pop() {
            let n = match s {
                Step::Open(n) => n,
                Step::Close(tag) => {
                    out += &format!("</{tag}>");
                    continue;
                }
            };
            match &self.nodes[n].kind {
                Kind::Text(t) => {
                    let p = self.nodes[n].parent.map_or("", |p| self.tag(p));
                    if matches!(p, "script" | "style" | "xmp" | "iframe" | "noscript") {
                        out += t;
                    } else {
                        out += &escape(t);
                    }
                }
                Kind::Comment(t) => out += &format!("<!--{t}-->"),
                Kind::Element { tag, attrs } => {
                    out.push('<');
                    out += tag;
                    for (k, v) in attrs {
                        out += &format!(
                            " {k}=\"{}\"",
                            v.replace('&', "&amp;").replace('"', "&quot;")
                        );
                    }
                    out.push('>');
                    if crate::html::VOID.contains(&tag.as_str()) {
                        continue;
                    }
                    todo.push(Step::Close(tag));
                    todo.extend(self.nodes[n].children.iter().rev().map(|c| Step::Open(*c)));
                }
                Kind::Document | Kind::Fragment => {
                    todo.extend(self.nodes[n].children.iter().rev().map(|c| Step::Open(*c)));
                }
            }
        }
        out
    }

    /// What is in a form field now.
    pub fn value(&self, id: Id) -> String {
        if let Some(v) = self.values.get(&id) {
            return v.clone();
        }
        match self.tag(id) {
            "textarea" => self.text(id),
            "select" => self.picked(id).map_or(String::new(), |o| self.value(o)),
            "option" => match self.attr(id, "value") {
                Some(v) => v.to_string(),
                None => self.label(id),
            },
            _ => self.attr(id, "value").unwrap_or("").to_string(),
        }
    }

    pub fn is_checked(&self, id: Id) -> bool {
        self.checked.get(&id).copied().unwrap_or_else(|| {
            let name = if self.tag(id) == "option" {
                "selected"
            } else {
                "checked"
            };
            self.attr(id, name).is_some()
        })
    }

    pub fn options(&self, select: Id) -> Vec<Id> {
        let all = self.descendants(select);
        all.into_iter()
            .filter(|o| self.tag(*o) == "option")
            .collect()
    }

    /// The option that a `<select>` shows.
    pub fn picked(&self, select: Id) -> Option<Id> {
        let all = self.options(select);
        let on = all.iter().rev().find(|o| self.is_checked(**o));
        on.or(all.first()).copied()
    }

    /// Text with single spaces.
    pub fn label(&self, id: Id) -> String {
        let t = self.text(id);
        t.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The tag name, or "" for anything that is not an element.
    pub fn tag(&self, id: Id) -> &str {
        match &self.nodes[id].kind {
            Kind::Element { tag, .. } => tag,
            _ => "",
        }
    }

    pub fn attr(&self, id: Id, name: &str) -> Option<&str> {
        match &self.nodes[id].kind {
            Kind::Element { attrs, .. } => attrs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    pub fn is_element(&self, id: Id) -> bool {
        matches!(self.nodes[id].kind, Kind::Element { .. })
    }

    /// Everything below `id`, in document order.
    pub fn descendants(&self, id: Id) -> Vec<Id> {
        let mut out = Vec::new();
        let mut todo: Vec<Id> = self.nodes[id].children.iter().rev().copied().collect();
        while let Some(n) = todo.pop() {
            out.push(n);
            todo.extend(self.nodes[n].children.iter().rev());
        }
        out
    }

    pub fn text(&self, id: Id) -> String {
        let mut out = String::new();
        for n in std::iter::once(id).chain(self.descendants(id)) {
            if let Kind::Text(t) = &self.nodes[n].kind {
                out.push_str(t);
            }
        }
        out
    }

    /// The first element of the page with this name.
    pub fn find(&self, tag: &str) -> Option<Id> {
        self.descendants(0)
            .into_iter()
            .find(|i| self.tag(*i) == tag)
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
