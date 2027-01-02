//! Fetches files over HTTP and HTTPS. Certificates are checked by Windows (or
//! the system this runs on); everything else about the connection is ours.

use crate::jar::{self, Cookies, How};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

const CONNECT: Duration = Duration::from_secs(12);
const TOTAL: Duration = Duration::from_secs(45);
const REDIRECTS: usize = 12;

pub struct Reply {
    pub url: Url,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// What to ask for besides the address.
#[derive(Clone, Default)]
pub struct Ask {
    /// Empty for GET.
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The page this is for; `None` when the user typed the address.
    pub site: Option<Url>,
    pub how: Option<How>,
    /// A script reads the answer, so the other site has to allow that.
    pub cors: bool,
    /// Send cookies to other sites too.
    pub credentials: bool,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The type without parameters, in lower case.
    pub fn mime(&self) -> String {
        let t = self.header("content-type").unwrap_or("");
        t.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }
}

/// What a request is for.
pub struct Want<'a> {
    pub accept: &'a str,
    /// The most bytes to take.
    pub limit: usize,
    /// The page uses HTTPS, so its parts have to as well.
    pub secure: bool,
    /// Looks at the headers before the rest is downloaded.
    pub go_on: &'a dyn Fn(&Reply) -> bool,
}

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

struct Conn {
    stream: Stream,
    buf: Vec<u8>,
}

pub struct Client {
    /// A SOCKS5 proxy. It also looks up names, so nothing goes around it.
    proxy: Option<SocketAddr>,
    agent: String,
    idle: Mutex<HashMap<String, Vec<Conn>>>,
    jar: Arc<dyn Cookies>,
}

fn tls() -> Result<Arc<rustls::ClientConfig>, String> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            // The other provider needs a C compiler and CMake to build.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let verifier = rustls_platform_verifier::Verifier::new(provider.clone())
                .map_err(|e| e.to_string())?;
            let mut c = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(verifier))
                .with_no_client_auth();
            c.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(Arc::new(c))
        })
        .clone()
}

struct Watch<'a> {
    cancel: &'a AtomicBool,
    until: Instant,
}

impl Watch<'_> {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        if Instant::now() > self.until {
            return Err("The site took too long to answer.".into());
        }
        Ok(())
    }
}

impl Conn {
    /// Read some more; 0 at the end.
    fn more(&mut self, w: &Watch) -> Result<usize, String> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            w.check()?;
            let r = match &mut self.stream {
                Stream::Plain(s) => s.read(&mut chunk),
                Stream::Tls(s) => s.read(&mut chunk),
            };
            match r {
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(n);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                // Many servers close without saying goodbye first.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) => return Err(explain(&e)),
            }
        }
    }

    fn send(&mut self, data: &[u8]) -> Result<(), String> {
        let r = match &mut self.stream {
            Stream::Plain(s) => s.write_all(data),
            Stream::Tls(s) => s.write_all(data).and_then(|()| s.flush()),
        };
        r.map_err(|e| explain(&e))
    }

    /// One line without its line break.
    fn line(&mut self, w: &Watch) -> Result<String, String> {
        loop {
            if let Some(n) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=n).collect();
                return Ok(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            if self.buf.len() > 64 * 1024 {
                return Err("The answer of the site makes no sense.".into());
            }
            if self.more(w)? == 0 {
                return Err("The site closed the connection.".into());
            }
        }
    }

    fn take(&mut self, n: usize, w: &Watch) -> Result<Vec<u8>, String> {
        while self.buf.len() < n {
            if self.more(w)? == 0 {
                return Err("The site closed the connection.".into());
            }
        }
        Ok(self.buf.drain(..n).collect())
    }
}

fn explain(e: &std::io::Error) -> String {
    let inner = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>());
    match inner {
        Some(rustls::Error::InvalidCertificate(c)) => {
            format!("The certificate of this site is not valid ({c:?}). Somebody could be pretending to be this site.")
        }
        Some(t) => format!("A secure connection was not possible ({t})."),
        None => format!("The connection failed ({e})."),
    }
}

impl Client {
    pub fn new(proxy: Option<SocketAddr>, agent: &str) -> Self {
        Self::with_cookies(proxy, agent, Arc::new(jar::Jar::default()))
    }

    pub fn with_cookies(proxy: Option<SocketAddr>, agent: &str, jar: Arc<dyn Cookies>) -> Self {
        Self {
            proxy,
            agent: agent.to_string(),
            idle: Mutex::default(),
            jar,
        }
    }

    pub fn get(&self, url: &Url, want: &Want, cancel: &AtomicBool) -> Result<Reply, String> {
        self.ask(url, want, &Ask::default(), cancel)
    }

    pub fn ask(
        &self,
        url: &Url,
        want: &Want,
        ask: &Ask,
        cancel: &AtomicBool,
    ) -> Result<Reply, String> {
        let w = Watch {
            cancel,
            until: Instant::now() + TOTAL,
        };
        let (mut url, mut ask) = (url.clone(), ask.clone());
        let mut left = false;
        for _ in 0..REDIRECTS {
            if want.secure && url.scheme() == "http" && !jar::local(&url) {
                let _ = url.set_scheme("https");
            }
            if !matches!(url.scheme(), "http" | "https") {
                return Err("This kind of address is not supported.".into());
            }
            let site = ask.site.clone();
            // A web page has no business with programs on this computer.
            if jar::local(&url) && site.as_ref().is_some_and(|s| !jar::local(s)) {
                return Err("This address is not open to websites.".into());
            }
            let foreign = site
                .as_ref()
                .is_some_and(|s| left || s.origin() != url.origin());
            let cookies = !ask.cors || !foreign || ask.credentials;
            let origin = match &site {
                Some(s) if !left => s.origin().ascii_serialization(),
                _ => "null".into(),
            };
            if ask.cors && foreign && !simple(&ask) {
                self.preflight(&url, &ask, &origin, want, &w)?;
            }
            let how = ask.how.unwrap_or(if site.is_none() {
                How::Page(false)
            } else {
                How::Part
            });
            let mut head = String::new();
            for (k, v) in &ask.headers {
                head += &format!("{k}: {v}\r\n");
            }
            if let Some(s) = &site {
                let mut from = s.clone();
                from.set_fragment(None);
                let _ = from.set_username("");
                let _ = from.set_password(None);
                let down = s.scheme() == "https" && url.scheme() == "http";
                if !down {
                    let from = if foreign {
                        s.origin().ascii_serialization() + "/"
                    } else {
                        from.to_string()
                    };
                    head += &format!("Referer: {from}\r\n");
                }
                if ask.cors && foreign || !matches!(&*ask.method, "" | "GET" | "HEAD") {
                    head += &format!("Origin: {origin}\r\n");
                }
            }
            if cookies {
                let c = self.jar.get(&url, site.as_ref(), how);
                if !c.is_empty() {
                    head += &format!("Cookie: {c}\r\n");
                }
            }
            let r = self.once(&url, want, &w, &ask, &head)?;
            if cookies {
                for (_, v) in r.headers.iter().filter(|(k, _)| k == "set-cookie") {
                    self.jar.set(&url, v, how);
                }
            }
            if ask.cors && foreign {
                allowed(&r, &origin, ask.credentials)?;
            }
            let to = r
                .header("location")
                .filter(|_| matches!(r.status, 301 | 302 | 303 | 307 | 308));
            let Some(to) = to else {
                return Ok(r);
            };
            let mut next = url
                .join(to)
                .map_err(|_| "The site sent an address that makes no sense.".to_string())?;
            if next.fragment().is_none() {
                next.set_fragment(url.fragment());
            }
            if r.status == 303 || matches!(r.status, 301 | 302) && ask.method == "POST" {
                ask.method.clear();
                ask.body.clear();
                ask.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                if ask.how == Some(How::Page(true)) {
                    ask.how = Some(How::Page(false));
                }
            }
            if next.origin() != url.origin() {
                ask.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                left |= foreign && ask.cors;
            }
            url = next;
        }
        Err("The site keeps sending the browser to another address.".into())
    }

    /// Ask the other site whether a script may send this.
    fn preflight(
        &self,
        url: &Url,
        ask: &Ask,
        origin: &str,
        want: &Want,
        w: &Watch,
    ) -> Result<(), String> {
        let method = if ask.method.is_empty() {
            "GET"
        } else {
            &ask.method
        };
        let mut names: Vec<String> = ask
            .headers
            .iter()
            .filter(|h| !simple_header(h))
            .map(|(k, _)| k.to_ascii_lowercase())
            .collect();
        names.sort();
        names.dedup();
        let mut head = format!("Origin: {origin}\r\nAccess-Control-Request-Method: {method}\r\n");
        if !names.is_empty() {
            head += &format!("Access-Control-Request-Headers: {}\r\n", names.join(","));
        }
        let options = Ask {
            method: "OPTIONS".into(),
            ..Ask::default()
        };
        let r = self.once(url, want, w, &options, &head)?;
        allowed(&r, origin, ask.credentials)?;
        let list = |h: &str| -> Vec<String> {
            let v = r.header(h).unwrap_or("").to_ascii_lowercase();
            v.split(',').map(|v| v.trim().to_string()).collect()
        };
        let has = |l: &[String], v: &str| {
            l.contains(&v.to_ascii_lowercase())
                || !ask.credentials && l.iter().any(|l| l == "*") && v != "authorization"
        };
        let (m, h) = (
            list("access-control-allow-methods"),
            list("access-control-allow-headers"),
        );
        let ok = (200..300).contains(&r.status)
            && (matches!(method, "GET" | "HEAD" | "POST") || has(&m, method))
            && names.iter().all(|n| has(&h, n));
        if ok {
            Ok(())
        } else {
            Err("The other site does not allow this request.".into())
        }
    }

    fn once(
        &self,
        url: &Url,
        want: &Want,
        w: &Watch,
        ask: &Ask,
        extra: &str,
    ) -> Result<Reply, String> {
        let host = url.host_str().ok_or("The address has no host.")?;
        let port = url.port_or_known_default().unwrap_or(443);
        let key = format!("{}://{host}:{port}", url.scheme());
        let named = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        };
        let mut path = url.path().to_string();
        if let Some(q) = url.query() {
            path = format!("{path}?{q}");
        }
        let method = if ask.method.is_empty() {
            "GET"
        } else {
            &ask.method
        };
        let mut extra = extra.to_string();
        if !extra.to_ascii_lowercase().contains("\r\naccept: ")
            && !extra.to_ascii_lowercase().starts_with("accept: ")
        {
            extra += &format!("Accept: {}\r\n", want.accept);
        }
        if !ask.body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH") {
            extra += &format!("Content-Length: {}\r\n", ask.body.len());
        }
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {named}\r\nUser-Agent: {}\r\n{extra}Accept-Language: en-US,en;q=0.9,id;q=0.8\r\n\
             Accept-Encoding: gzip, deflate\r\nDNT: 1\r\nSec-GPC: 1\r\nConnection: keep-alive\r\n\r\n",
            self.agent
        );
        let request = [request.as_bytes(), &ask.body].concat();
        let reused = self
            .idle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&key)
            .and_then(Vec::pop);
        let head = method == "HEAD";
        // What changes something must not be sent twice.
        let safe = matches!(method, "GET" | "HEAD" | "OPTIONS");
        if let Some(mut c) = reused.filter(|_| safe) {
            // It may have been closed meanwhile; then a new one is opened.
            if c.send(&request).is_ok() {
                if let Ok(first) = c.line(w) {
                    return self.answer(c, first, url, want, w, key, head);
                }
                w.check()?;
            }
        }
        let mut c = self.connect(host, port, url.scheme() == "https", w)?;
        c.send(&request)?;
        let first = c.line(w)?;
        self.answer(c, first, url, want, w, key, head)
    }

    fn connect(&self, host: &str, port: u16, secure: bool, w: &Watch) -> Result<Conn, String> {
        let name = host.trim_start_matches('[').trim_end_matches(']');
        let tcp = match self.proxy {
            Some(p) => {
                let s = TcpStream::connect_timeout(&p, CONNECT).map_err(|e| explain(&e))?;
                socks(s, name, port)?
            }
            None => {
                let all = (name, port)
                    .to_socket_addrs()
                    .map_err(|_| format!("The address of {host} could not be found. Check the spelling, or your connection."))?;
                let mut last = None;
                // The old protocol first: not every network carries the new one.
                let (mut v4, v6): (Vec<_>, Vec<_>) = all.partition(SocketAddr::is_ipv4);
                v4.extend(v6);
                let mut out = None;
                for a in v4.iter().take(6) {
                    w.check()?;
                    match TcpStream::connect_timeout(a, CONNECT) {
                        Ok(s) => {
                            out = Some(s);
                            break;
                        }
                        Err(e) => last = Some(e),
                    }
                }
                out.ok_or_else(|| match last {
                    Some(e) => explain(&e),
                    None => format!("{host} has no address."),
                })?
            }
        };
        // Short, so that Stop is noticed quickly.
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(300)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(20)));
        let _ = tcp.set_nodelay(true);
        let stream = if secure {
            let server = rustls::pki_types::ServerName::try_from(name.to_string())
                .map_err(|_| "The name of this site makes no sense.".to_string())?;
            let tls = rustls::ClientConnection::new(tls()?, server).map_err(|e| e.to_string())?;
            let mut s = rustls::StreamOwned::new(tls, tcp);
            while s.conn.is_handshaking() {
                w.check()?;
                match s.conn.complete_io(&mut s.sock) {
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(e) => return Err(explain(&e)),
                }
            }
            Stream::Tls(Box::new(s))
        } else {
            Stream::Plain(tcp)
        };
        Ok(Conn {
            stream,
            buf: Vec::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn answer(
        &self,
        mut c: Conn,
        first: String,
        url: &Url,
        want: &Want,
        w: &Watch,
        key: String,
        head: bool,
    ) -> Result<Reply, String> {
        let mut first = first;
        let mut r = loop {
            let status = first
                .strip_prefix("HTTP/1.")
                .and_then(|s| s.split(' ').nth(1))
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or("The answer of the site makes no sense.")?;
            let mut headers = Vec::new();
            loop {
                let l = c.line(w)?;
                if l.is_empty() {
                    break;
                }
                if headers.len() > 300 {
                    return Err("The answer of the site makes no sense.".into());
                }
                if let Some((k, v)) = l.split_once(':') {
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
            }
            if status >= 200 {
                break Reply {
                    url: url.clone(),
                    status,
                    headers,
                    body: Vec::new(),
                };
            }
            first = c.line(w)?;
        };
        let moved =
            matches!(r.status, 301 | 302 | 303 | 307 | 308) && r.header("location").is_some();
        if !moved && !(want.go_on)(&r) {
            return Ok(r);
        }
        let too_big = || "This file is too large for the Rust engine.".to_string();
        let chunked = r
            .header("transfer-encoding")
            .is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
        let length = r
            .header("content-length")
            .and_then(|l| l.parse::<usize>().ok());
        let mut body = Vec::new();
        let mut whole = true;
        if head || matches!(r.status, 204 | 304) {
            // No content.
        } else if chunked {
            loop {
                let l = c.line(w)?;
                let n = usize::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16)
                    .map_err(|_| "The answer of the site makes no sense.".to_string())?;
                if n == 0 {
                    while !c.line(w)?.is_empty() {}
                    break;
                }
                if body.len().saturating_add(n) > want.limit {
                    return Err(too_big());
                }
                body.extend(c.take(n, w)?);
                c.line(w)?;
            }
        } else if let Some(n) = length {
            if n > want.limit {
                return Err(too_big());
            }
            body = c.take(n, w)?;
        } else {
            whole = false;
            while c.more(w)? > 0 {
                if c.buf.len() > want.limit {
                    return Err(too_big());
                }
            }
            body = std::mem::take(&mut c.buf);
        }
        let close = r
            .header("connection")
            .is_some_and(|c| c.eq_ignore_ascii_case("close"));
        if whole && !close && c.buf.is_empty() {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            let list = idle.entry(key).or_default();
            if list.len() < 8 {
                list.push(c);
            }
        }
        r.body = match r.header("content-encoding").map(str::to_ascii_lowercase) {
            Some(e) if e.contains("gzip") => {
                unpack(flate2::read::MultiGzDecoder::new(&body[..]), want.limit)?
            }
            Some(e) if e.contains("deflate") => {
                unpack(flate2::read::ZlibDecoder::new(&body[..]), want.limit)
                    .or_else(|_| unpack(flate2::read::DeflateDecoder::new(&body[..]), want.limit))?
            }
            _ => body,
        };
        Ok(r)
    }
}

/// Headers a script may send anywhere without asking first.
fn simple_header((k, v): &(String, String)) -> bool {
    match &*k.to_ascii_lowercase() {
        "accept" | "accept-language" | "content-language" => v.len() <= 128,
        "content-type" => {
            let t = v.split(';').next().unwrap_or("").trim();
            [
                "application/x-www-form-urlencoded",
                "multipart/form-data",
                "text/plain",
            ]
            .iter()
            .any(|s| t.eq_ignore_ascii_case(s))
        }
        _ => false,
    }
}

fn simple(ask: &Ask) -> bool {
    matches!(&*ask.method, "" | "GET" | "HEAD" | "POST") && ask.headers.iter().all(simple_header)
}

/// Does the other site let scripts of `origin` read its answer?
fn allowed(r: &Reply, origin: &str, credentials: bool) -> Result<(), String> {
    let to = r.header("access-control-allow-origin").unwrap_or("");
    let also = r.header("access-control-allow-credentials") == Some("true");
    if to == origin && (also || !credentials) || to == "*" && !credentials {
        Ok(())
    } else {
        Err("The other site does not allow this request.".into())
    }
}

/// A small file can unpack to an enormous one, so the limit counts here too.
/// `gzip`, `deflate` or `deflate-raw`, for scripts.
pub fn zip(b: &[u8], how: &str) -> Option<Vec<u8>> {
    use flate2::{write::*, Compression};
    let level = Compression::default();
    match how {
        "gzip" => {
            let mut z = GzEncoder::new(Vec::new(), level);
            z.write_all(b).ok()?;
            z.finish().ok()
        }
        "deflate" => {
            let mut z = ZlibEncoder::new(Vec::new(), level);
            z.write_all(b).ok()?;
            z.finish().ok()
        }
        _ => {
            let mut z = DeflateEncoder::new(Vec::new(), level);
            z.write_all(b).ok()?;
            z.finish().ok()
        }
    }
}

pub fn unzip(b: &[u8], how: &str) -> Option<Vec<u8>> {
    const MOST: usize = 128 << 20;
    match how {
        "gzip" => unpack(flate2::read::MultiGzDecoder::new(b), MOST),
        "deflate" => unpack(flate2::read::ZlibDecoder::new(b), MOST),
        _ => unpack(flate2::read::DeflateDecoder::new(b), MOST),
    }
    .ok()
}

fn unpack(r: impl Read, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    r.take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("The file is damaged ({e})."))?;
    if out.len() > limit {
        return Err("This file is too large for the Rust engine.".into());
    }
    Ok(out)
}

fn socks(mut s: TcpStream, host: &str, port: u16) -> Result<TcpStream, String> {
    let fail = |_| "The VPN did not answer.".to_string();
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    s.write_all(&[5, 1, 0]).map_err(fail)?;
    let mut hello = [0; 2];
    s.read_exact(&mut hello).map_err(fail)?;
    if hello != [5, 0] || host.len() > 255 {
        return Err("The VPN refused the connection.".into());
    }
    let mut ask = vec![5, 1, 0];
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ask.push(1);
            ask.extend(ip.octets());
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            ask.push(4);
            ask.extend(ip.octets());
        }
        Err(_) => {
            ask.extend([3, host.len() as u8]);
            ask.extend(host.as_bytes());
        }
    }
    ask.extend(port.to_be_bytes());
    s.write_all(&ask).map_err(fail)?;
    let mut head = [0; 4];
    s.read_exact(&mut head).map_err(fail)?;
    if head[1] != 0 {
        return Err(format!("{host} could not be reached through the VPN."));
    }
    let rest = match head[3] {
        1 => 4,
        4 => 16,
        _ => {
            let mut n = [0];
            s.read_exact(&mut n).map_err(fail)?;
            n[0] as usize
        }
    };
    s.read_exact(&mut vec![0; rest + 2]).map_err(fail)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Answers each connection with the next list of replies, and returns the
    /// requests it got.
    fn serve(replies: Vec<Vec<Vec<u8>>>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut got = Vec::new();
            for conn in replies {
                let (mut s, _) = l.accept().unwrap();
                for r in conn {
                    let mut req = Vec::new();
                    let mut b = [0];
                    while !req.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) == 1 {
                        req.push(b[0]);
                    }
                    got.push(String::from_utf8(req).unwrap());
                    s.write_all(&r).unwrap();
                }
            }
            got
        });
        (port, t)
    }

    const WANT: Want = Want {
        accept: "*/*",
        limit: 1000,
        secure: false,
        go_on: &|_| true,
    };

    fn get(port: u16, c: &Client, path: &str) -> Result<Reply, String> {
        let u = Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
        c.get(&u, &WANT, &AtomicBool::new(false))
    }

    #[test]
    fn reads_answers_and_reuses_the_connection() {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(b"packed").unwrap();
        let gz = gz.finish().unwrap();
        let mut packed = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        packed.extend(gz);
        let (port, t) = serve(vec![
            vec![
                b"HTTP/1.1 302 Found\r\nLocation: /b?x=1\r\nContent-Length: 2\r\n\r\nno".to_vec(),
                b"HTTP/1.1 200 OK\r\nContent-Type: Text/HTML; charset=x\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;q\r\nde\r\n0\r\n\r\n".to_vec(),
                packed,
            ],
            vec![b"HTTP/1.0 404 No\r\n\r\nuntil the end".to_vec()],
        ]);
        let c = Client::new(None, "T/1");
        let r = get(port, &c, "/a#frag").unwrap();
        assert_eq!((r.status, &r.body[..]), (200, &b"abcde"[..]));
        assert_eq!(r.mime(), "text/html");
        assert!(r.url.as_str().ends_with("/b?x=1#frag"));
        assert_eq!(get(port, &c, "/c").unwrap().body, b"packed");
        let r = get(port, &c, "/d").unwrap();
        assert_eq!((r.status, &r.body[..]), (404, &b"until the end"[..]));
        let got = t.join().unwrap();
        assert_eq!(got.len(), 4);
        assert!(got[1].starts_with("GET /b?x=1 HTTP/1.1\r\n"));
    }

    #[test]
    fn scripts_need_permission_from_other_sites() {
        let yes =
            |h: &str| format!("HTTP/1.1 200 OK\r\n{h}Content-Length: 2\r\n\r\nhi").into_bytes();
        let star = "Access-Control-Allow-Origin: *\r\n";
        let me = "Access-Control-Allow-Origin: http://127.0.0.2\r\n\
                  Access-Control-Allow-Credentials: true\r\nAccess-Control-Allow-Headers: x-a\r\n";
        let (port, t) = serve(vec![vec![
            yes(""),
            yes(star),
            yes(star),
            yes(me),
            yes(star),
            yes(me),
            yes(me),
        ]]);
        let c = Client::new(None, "");
        let u = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        let go = |credentials, header: bool| {
            let ask = Ask {
                site: Url::parse("http://127.0.0.2/secret?x").ok(),
                cors: true,
                credentials,
                headers: header
                    .then(|| ("X-A".into(), "1".into()))
                    .into_iter()
                    .collect(),
                ..Ask::default()
            };
            c.ask(&u, &WANT, &ask, &AtomicBool::new(false)).is_ok()
        };
        assert!(!go(false, false));
        assert!(go(false, false));
        assert!(!go(true, false));
        assert!(go(true, false));
        // The question is refused, so the request itself is never sent.
        assert!(!go(false, true));
        assert!(go(true, true));
        let got = t.join().unwrap();
        assert!(got[4].starts_with("OPTIONS") && got[5].starts_with("OPTIONS"));
        assert!(got[6].starts_with("GET") && got[6].contains("X-A: 1"));
        assert!(got.iter().all(|g| !g.contains("secret")));
    }

    #[test]
    fn websites_cannot_reach_this_computer() {
        let ask = Ask {
            site: Url::parse("https://a.test/").ok(),
            ..Ask::default()
        };
        let u = Url::parse("http://localhost:1/").unwrap();
        let e = Client::new(None, "").ask(&u, &WANT, &ask, &AtomicBool::new(false));
        assert!(e.err().unwrap().contains("not open to websites"));
    }

    #[test]
    fn refuses_too_much() {
        let big = |n| format!("HTTP/1.1 200 OK\r\nContent-Length: {n}\r\n\r\n").into_bytes();
        let (port, _t) = serve(vec![vec![big(5000)]]);
        assert!(get(port, &Client::new(None, ""), "/").is_err());
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(&[0; 100_000]).unwrap();
        assert!(unpack(
            flate2::read::GzDecoder::new(&gz.finish().unwrap()[..]),
            1000
        )
        .is_err());
    }

    #[test]
    fn names_go_to_the_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0; 3];
            s.read_exact(&mut b).unwrap();
            s.write_all(&[5, 0]).unwrap();
            let mut ask = vec![0; 5 + 9 + 2];
            s.read_exact(&mut ask).unwrap();
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                s.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                .unwrap();
            ask
        });
        let u = Url::parse("http://name.test/").unwrap();
        let c = Client::new(Some(proxy), "");
        assert_eq!(
            c.get(&u, &WANT, &AtomicBool::new(false)).unwrap().body,
            b"hi"
        );
        let ask = t.join().unwrap();
        assert_eq!(&ask[3..14], b"\x03\x09name.test");
    }
}
