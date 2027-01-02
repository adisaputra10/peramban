//! Cookies, kept in memory until the browser closes.

use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::{Host, Url};

/// Where the engine gets its cookies. The browser can keep them elsewhere.
pub trait Cookies: Send + Sync {
    /// The `Cookie` header for a request to `url`. `site` is the page that asks;
    /// `top` when the address is going to be the page. `script` hides the ones
    /// that scripts may not see.
    fn get(&self, url: &Url, site: Option<&Url>, how: How) -> String;
    fn set(&self, url: &Url, line: &str, how: How);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// The page itself. `true` if the request changes something (POST).
    Page(bool),
    Part,
    Script,
}

#[derive(Clone, Copy, PartialEq)]
enum Same {
    Strict,
    Lax,
    None,
}

struct Cookie {
    name: String,
    value: String,
    domain: String,
    only_host: bool,
    path: String,
    secure: bool,
    hidden: bool,
    same: Same,
    until: Option<SystemTime>,
}

#[derive(Default)]
pub struct Jar(Mutex<Vec<Cookie>>);

const PER_SITE: usize = 180;
const ALL: usize = 3_000;
/// Names under which anybody can register a site: no cookies for all of them.
const SHARED: &str = " co.id or.id ac.id go.id web.id sch.id my.id net.id mil.id desa.id biz.id \
co.uk org.uk ac.uk gov.uk me.uk ltd.uk plc.uk net.uk sch.uk com.au net.au org.au edu.au gov.au co.jp ne.jp or.jp ac.jp go.jp \
com.br net.br org.br gov.br co.in net.in org.in gov.in ac.in com.sg edu.sg gov.sg com.my net.my org.my gov.my edu.my \
co.kr or.kr go.kr co.nz net.nz org.nz govt.nz co.za org.za com.cn net.cn org.cn gov.cn com.hk com.tw org.tw com.tr com.mx \
com.ar com.ph com.vn com.sa com.eg com.ua co.il co.th in.th github.io gitlab.io pages.dev workers.dev web.app firebaseapp.com \
vercel.app netlify.app herokuapp.com blogspot.com cloudfront.net appspot.com azurewebsites.net myshopify.com ngrok.io ngrok-free.app \
onrender.com fly.dev s3.amazonaws.com surge.sh glitch.me r2.dev ";

fn shared(domain: &str) -> bool {
    !domain.contains('.') || SHARED.contains(&format!(" {domain} "))
}

/// The part of a host name that somebody owns.
pub fn owner(u: &Url) -> String {
    let Some(Host::Domain(h)) = u.host() else {
        return u.host_str().unwrap_or("").to_string();
    };
    let h = h.trim_end_matches('.');
    let mut from = h.len();
    loop {
        from = match h[..from].rfind('.') {
            Some(dot) => dot,
            None => return h.to_string(),
        };
        if !shared(&h[from + 1..]) {
            return h[from + 1..].to_string();
        }
    }
}

pub fn same_site(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme() && owner(a) == owner(b)
}

fn covers(c: &Cookie, host: &str) -> bool {
    host == c.domain
        || !c.only_host
            && host
                .strip_suffix(&c.domain)
                .is_some_and(|r| r.ends_with('.'))
}

/// `Wed, 21 Oct 2026 07:28:00 GMT` and the like.
pub fn date(s: &str) -> Option<SystemTime> {
    let (mut day, mut month, mut year, mut time) = (None, None, None, None);
    for w in s.split([' ', ',', '-']).filter(|w| !w.is_empty()) {
        if w.contains(':') {
            let v: Vec<u64> = w.split(':').filter_map(|v| v.parse().ok()).collect();
            time = (v.len() == 3).then(|| v[0] * 3600 + v[1] * 60 + v[2]);
        } else if let Ok(n) = w.parse::<i64>() {
            if day.is_none() && w.len() <= 2 {
                day = Some(n);
            } else if year.is_none() {
                year = Some(match n {
                    0..=69 => n + 2000,
                    70..=99 => n + 1900,
                    n => n,
                });
            }
        } else if w.len() >= 3 && w.is_ascii() {
            const M: &str = "janfebmaraprmayjunjulaugsepoctnovdec";
            if let Some(i) = M.find(&w[..3].to_ascii_lowercase()).filter(|i| i % 3 == 0) {
                month = Some(i as i64 / 3 + 1);
            }
        }
    }
    let (d, m, y, t) = (day?, month?, year?, time?);
    // Days since 1970, counting years from March.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = u64::try_from(days).unwrap_or(0).checked_mul(86_400)? + t;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn parse(url: &Url, line: &str, how: How) -> Option<Cookie> {
    let host = url.host_str()?.to_string();
    if line.len() > 8192 || line.contains(['\r', '\n', '\0']) {
        return None;
    }
    let mut parts = line.split(';');
    let first = parts.next()?;
    let (name, value) = first.split_once('=').unwrap_or(("", first));
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() && value.is_empty() {
        return None;
    }
    let dir = match url.path().rfind('/') {
        None | Some(0) => "/",
        Some(i) => &url.path()[..i],
    };
    let mut c = Cookie {
        name: name.into(),
        value: value.into(),
        domain: host.clone(),
        only_host: true,
        path: dir.into(),
        secure: false,
        hidden: false,
        same: Same::Lax,
        until: None,
    };
    let now = SystemTime::now();
    let mut age = false;
    for p in parts {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        let v = v.trim();
        match &*k.trim().to_ascii_lowercase() {
            "domain" if !v.is_empty() => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if d == host {
                    c.only_host =
                        shared(&d) || matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_)));
                } else if matches!(url.host(), Some(Host::Domain(h)) if h.ends_with(&format!(".{d}")))
                    && !shared(&d)
                {
                    c.domain = d;
                    c.only_host = false;
                } else {
                    return None;
                }
            }
            "path" if v.starts_with('/') => c.path = v.into(),
            "secure" => c.secure = true,
            "httponly" => c.hidden = true,
            "max-age" => {
                if let Ok(n) = v.parse::<i64>() {
                    age = true;
                    c.until = Some(match u64::try_from(n) {
                        Ok(n) => now + Duration::from_secs(n.min(400 * 86_400)),
                        Err(_) => UNIX_EPOCH,
                    });
                }
            }
            "expires" if !age => c.until = date(v),
            "samesite" => {
                c.same = match &*v.to_ascii_lowercase() {
                    "none" => Same::None,
                    "strict" => Same::Strict,
                    _ => Same::Lax,
                }
            }
            _ => {}
        }
    }
    let safe = url.scheme() == "https";
    let bad = c.secure && !safe && !local(url)
        || c.same == Same::None && !c.secure
        || c.name.starts_with("__Secure-") && !(c.secure && safe)
        || c.name.starts_with("__Host-") && !(c.secure && safe && c.only_host && c.path == "/")
        || how == How::Script && c.hidden;
    (!bad).then_some(c)
}

/// This computer.
pub fn local(u: &Url) -> bool {
    match u.host() {
        Some(Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        Some(Host::Ipv4(i)) => i.is_loopback() || i.is_unspecified(),
        Some(Host::Ipv6(i)) => i.is_loopback() || i.is_unspecified(),
        None => false,
    }
}

impl Jar {
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Cookies for Jar {
    fn get(&self, url: &Url, site: Option<&Url>, how: How) -> String {
        let host = url.host_str().unwrap_or("");
        let here = site.is_none_or(|s| same_site(s, url));
        let now = SystemTime::now();
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|c| c.until.is_none_or(|u| u > now));
        let mut out: Vec<&Cookie> = all
            .iter()
            .filter(|c| {
                covers(c, host)
                    && (url.path() == c.path
                        || url
                            .path()
                            .strip_prefix(&*c.path)
                            .is_some_and(|r| c.path.ends_with('/') || r.starts_with('/')))
                    && (!c.secure || url.scheme() == "https" || local(url))
                    && !(how == How::Script && c.hidden)
                    && (here
                        || c.same == Same::None
                        || c.same == Same::Lax && how == How::Page(false))
            })
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        let one = |c: &Cookie| match &*c.name {
            "" => c.value.clone(),
            n => format!("{n}={}", c.value),
        };
        out.into_iter().map(one).collect::<Vec<_>>().join("; ")
    }

    fn set(&self, url: &Url, line: &str, how: How) {
        let Some(mut c) = parse(url, line, how) else {
            return;
        };
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let same = |o: &Cookie| o.name == c.name && o.domain == c.domain && o.path == c.path;
        if let Some(i) = all.iter().position(same) {
            if all[i].hidden && how == How::Script {
                return;
            }
            c.only_host &= all[i].only_host;
            all.remove(i);
        }
        if c.until.is_some_and(|u| u <= SystemTime::now()) {
            return;
        }
        let of = |o: &Cookie| o.domain == c.domain;
        if all.iter().filter(|o| of(o)).count() >= PER_SITE {
            if let Some(i) = all.iter().position(of) {
                all.remove(i);
            }
        }
        if all.len() >= ALL {
            all.remove(0);
        }
        all.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn goes_only_where_it_belongs() {
        let j = Jar::default();
        let a = u("https://www.a.co.id/x/y");
        for c in [
            "s=1; Domain=a.co.id; Path=/; Secure",
            "h=2; HttpOnly",
            "all=3; Domain=co.id",
            "evil=4; Domain=b.co.id",
            "n=5; SameSite=None; Secure; Path=/",
            "strict=6; SameSite=Strict; Path=/",
            "bad=7; SameSite=None",
            "old=8; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
        ] {
            j.set(&a, c, How::Part);
        }
        let get = |at: &str, site: &str, how| j.get(&u(at), Some(&u(site)), how);
        let me = "https://www.a.co.id/";
        assert_eq!(
            get("https://www.a.co.id/x/z", me, How::Part),
            "h=2; s=1; n=5; strict=6"
        );
        assert_eq!(
            get("https://www.a.co.id/xz", me, How::Script),
            "s=1; n=5; strict=6"
        );
        assert_eq!(
            get("https://www.a.co.id/x/", me, How::Script),
            "s=1; n=5; strict=6"
        );
        assert_eq!(get("https://m.a.co.id/", me, How::Part), "s=1");
        assert_eq!(get("http://m.a.co.id/", "http://m.a.co.id/", How::Part), "");
        let other = "https://b.co.id/";
        assert_eq!(get("https://www.a.co.id/", other, How::Part), "n=5");
        assert_eq!(get("https://www.a.co.id/", other, How::Page(true)), "n=5");
        assert_eq!(
            get("https://www.a.co.id/", other, How::Page(false)),
            "s=1; n=5"
        );
        j.set(&a, "h=9", How::Script);
        j.set(&a, "s=; Domain=a.co.id; Path=/; Max-Age=0", How::Script);
        assert_eq!(
            get("https://www.a.co.id/x/z", me, How::Part),
            "h=2; n=5; strict=6"
        );
    }

    #[test]
    fn dates_and_owners() {
        let t = date("Thu, 01-Jan-2026 00:00:10 GMT").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_767_225_610
        );
        assert_eq!(owner(&u("https://a.b.co.uk/")), "b.co.uk");
        assert_eq!(owner(&u("https://x.y.detik.com/")), "detik.com");
        assert_eq!(owner(&u("http://127.0.0.1/")), "127.0.0.1");
    }
}
