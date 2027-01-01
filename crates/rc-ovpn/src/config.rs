//! `.ovpn` profiles.

use crate::crypto::{Cipher, Digest};

#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub host: String,
    pub port: u16,
    pub tcp: bool,
}

/// Extra protection of the control channel with a shared key.
#[derive(Clone, PartialEq)]
pub enum Wrap {
    None,
    /// `tls-auth`, with the key direction if there is one.
    Auth(Box<[u8; 256]>, Option<u8>),
    Crypt(Box<[u8; 256]>),
}

/// How packets are marked when compression is negotiated. Nothing is ever
/// compressed: compression inside a VPN leaks what is being sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Framing {
    None,
    /// `comp-lzo`: one byte in front.
    Lzo,
    /// `compress`: the first byte is swapped to the end.
    Swap,
    /// `compress stub-v2` and `lz4-v2`.
    V2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NameCheck {
    Exact(String),
    Prefix(String),
}

#[derive(Clone)]
pub struct Config {
    pub remotes: Vec<Remote>,
    pub ciphers: Vec<Cipher>,
    pub auth: Digest,
    pub wrap: Wrap,
    pub ca: String,
    pub cert: Option<String>,
    pub key: Option<String>,
    pub needs_password: bool,
    /// `remote-cert-tls server`: the certificate must say it is a server's.
    pub require_server_cert: bool,
    pub name_check: Option<NameCheck>,
    pub framing: Framing,
    pub mtu: u16,
    pub ping: u32,
    pub ping_restart: u32,
    /// `setenv UV_…`, passed on to the server.
    pub env: Vec<(String, String)>,
    pub routes: Vec<(u32, u32)>,
    pub redirect_gateway: bool,
}

impl Config {
    /// Pritunl knows the user from the certificate and ignores the name.
    pub fn is_pritunl(&self) -> bool {
        self.env.iter().any(|(k, _)| k == "UV_ID")
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let mut c = Config {
            remotes: Vec::new(),
            ciphers: vec![Cipher::Aes256Gcm, Cipher::Aes128Gcm, Cipher::ChaCha20],
            auth: Digest::Sha1,
            wrap: Wrap::None,
            ca: String::new(),
            cert: None,
            key: None,
            needs_password: false,
            require_server_cert: false,
            name_check: None,
            framing: Framing::None,
            mtu: 1500,
            ping: 0,
            ping_restart: 0,
            env: Vec::new(),
            routes: Vec::new(),
            redirect_gateway: false,
        };
        let (mut port, mut proto_tcp) = (1194u16, false);
        // Port and protocol may come after the `remote` that uses them.
        let mut remotes: Vec<(String, Option<u16>, Option<bool>)> = Vec::new();
        let (mut tls_auth, mut tls_crypt, mut direction) = (None, None, None);
        let text = text.trim_start_matches('\u{feff}');
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(tag) = line.strip_prefix('<').and_then(|l| l.strip_suffix('>')) {
                let end = format!("</{tag}>");
                let mut body = String::new();
                loop {
                    match lines.next() {
                        Some(l) if l.trim() == end => break,
                        Some(l) => {
                            body.push_str(l.trim());
                            body.push('\n');
                        }
                        None => return Err(format!("the <{tag}> section is not closed")),
                    }
                }
                match tag {
                    "ca" => c.ca = body,
                    "cert" => c.cert = Some(body),
                    "key" => c.key = Some(body),
                    "tls-auth" => tls_auth = Some(static_key(&body)?),
                    "tls-crypt" => tls_crypt = Some(static_key(&body)?),
                    "tls-crypt-v2" | "secret" | "pkcs12" | "connection" => {
                        return Err(format!("profiles with <{tag}> are not supported yet"))
                    }
                    _ => {}
                }
                continue;
            }
            let w = words(line);
            let arg = |i: usize| w.get(i).map(String::as_str);
            let num = |i: usize| arg(i).and_then(|v| v.parse::<u32>().ok());
            match w.first().map(String::as_str).unwrap_or("") {
                "remote" => {
                    let host = arg(1).ok_or("a `remote` line has no address")?.to_string();
                    remotes.push((
                        host,
                        arg(2).and_then(|p| p.parse().ok()),
                        arg(3).map(|p| p.starts_with("tcp")),
                    ));
                }
                "port" | "rport" => port = arg(1).and_then(|p| p.parse().ok()).unwrap_or(port),
                "proto" => proto_tcp = arg(1).is_some_and(|p| p.starts_with("tcp")),
                "dev" | "dev-type" if arg(1).is_some_and(|d| d.starts_with("tap")) => {
                    return Err("TAP (network bridge) profiles are not supported".into());
                }
                "data-ciphers" | "ncp-ciphers" => {
                    let list: Vec<Cipher> = arg(1)
                        .unwrap_or("")
                        .split(':')
                        .filter_map(Cipher::from_name)
                        .collect();
                    if list.is_empty() {
                        return Err("this profile only allows old ciphers that are not \
                                    supported (AES-GCM or ChaCha20 is needed)"
                            .into());
                    }
                    c.ciphers = list;
                }
                "cipher" => {
                    if let Some(x) = arg(1).and_then(Cipher::from_name) {
                        if !c.ciphers.contains(&x) {
                            c.ciphers.push(x);
                        }
                    }
                }
                "auth" => {
                    c.auth = arg(1).and_then(Digest::from_name).ok_or_else(|| {
                        format!("the digest {} is not supported", arg(1).unwrap_or("?"))
                    })?
                }
                "auth-user-pass" => c.needs_password = true,
                "remote-cert-tls" => c.require_server_cert = arg(1) == Some("server"),
                "verify-x509-name" => {
                    let name = arg(1).unwrap_or("").to_string();
                    c.name_check = Some(match arg(2) {
                        Some("name") => NameCheck::Exact(name),
                        Some("name-prefix") => NameCheck::Prefix(name),
                        // The check must not be skipped silently.
                        _ => return Err("verify-x509-name needs `name` or `name-prefix`".into()),
                    });
                }
                "key-direction" => direction = num(1).map(|d| d as u8),
                "comp-lzo" | "compress" => c.framing = framing(&w),
                "tun-mtu" => c.mtu = num(1).unwrap_or(1500).clamp(576, 1500) as u16,
                "ping" => c.ping = num(1).unwrap_or(0),
                "ping-restart" => c.ping_restart = num(1).unwrap_or(0),
                "keepalive" => {
                    c.ping = num(1).unwrap_or(0);
                    c.ping_restart = num(2).unwrap_or(0);
                }
                "setenv" => {
                    if let (Some(k), Some(v)) = (arg(1), arg(2)) {
                        if k.starts_with("UV_") {
                            c.env.push((k.into(), v.into()));
                        }
                    }
                }
                "route" => {
                    if let Some(r) = route(&w) {
                        c.routes.push(r);
                    }
                }
                "redirect-gateway" => c.redirect_gateway = true,
                f @ ("ca" | "cert" | "key" | "tls-auth" | "tls-crypt" | "pkcs12"
                | "tls-crypt-v2")
                    if arg(1).is_some() && arg(1) != Some("[inline]") =>
                {
                    return Err(format!(
                        "this profile needs the separate file {} ({f}); ask for a profile \
                         with everything in one file",
                        arg(1).unwrap_or("")
                    ));
                }
                "secret" | "http-proxy" | "socks-proxy" | "static-challenge" => {
                    return Err(format!("`{}` is not supported yet", w[0]));
                }
                _ => {}
            }
        }
        c.remotes = remotes
            .into_iter()
            .map(|(host, p, tcp)| Remote {
                host,
                port: p.unwrap_or(port),
                tcp: tcp.unwrap_or(proto_tcp),
            })
            .collect();
        c.wrap = match (tls_crypt, tls_auth) {
            (Some(k), _) => Wrap::Crypt(k),
            (_, Some(k)) => Wrap::Auth(k, direction),
            _ => Wrap::None,
        };
        if c.remotes.is_empty() {
            return Err("this is not an OpenVPN profile: it names no server".into());
        }
        if c.ca.is_empty() {
            return Err("the profile has no <ca> certificate".into());
        }
        if c.cert.is_some() != c.key.is_some() {
            return Err("the profile has a certificate without its key".into());
        }
        Ok(c)
    }
}

/// Words of a line: quotes group, `#` and `;` start a comment.
fn words(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote, mut started) = (Vec::new(), String::new(), None, false);
    let mut it = line.chars();
    while let Some(ch) = it.next() {
        match (quote, ch) {
            (Some(q), _) if q == ch => quote = None,
            (Some('"') | None, '\\') => cur.extend(it.next()),
            (Some(_), _) => cur.push(ch),
            (None, '"' | '\'') => {
                quote = Some(ch);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                started = false;
            }
            (None, '#' | ';') if cur.is_empty() => break,
            _ => cur.push(ch),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(crate) fn framing(w: &[String]) -> Framing {
    match (w[0].as_str(), w.get(1).map(String::as_str)) {
        ("comp-lzo", _) | ("compress", Some("lzo")) => Framing::Lzo,
        ("compress", Some("stub-v2" | "lz4-v2")) => Framing::V2,
        ("compress", Some("migrate")) => Framing::None,
        _ => Framing::Swap,
    }
}

/// `route network [mask]` as (network, mask).
pub(crate) fn route(w: &[String]) -> Option<(u32, u32)> {
    let ip = |s: &String| s.parse::<std::net::Ipv4Addr>().ok().map(u32::from);
    let net = ip(w.get(1)?)?;
    let mask = w.get(2).map_or(Some(u32::MAX), ip)?;
    Some((net & mask, mask))
}

fn static_key(body: &str) -> Result<Box<[u8; 256]>, String> {
    let hex: String = body
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    let bytes: Option<Vec<u8>> = (hex.len() == 512 && hex.is_ascii())
        .then(|| {
            (0..256)
                .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
                .collect()
        })
        .flatten();
    bytes
        .and_then(|b| b.try_into().ok())
        .map(Box::new)
        .ok_or_else(|| "the shared key in the profile is damaged".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "client\ndev tun\nremote vpn.example 443 tcp\n<ca>\nX\n</ca>\n";

    fn key() -> String {
        let hex = "0123456789abcdef".repeat(2);
        let body = format!("{hex}\n").repeat(16);
        format!("# comment\n-----BEGIN OpenVPN Static key V1-----\n{body}-----END OpenVPN Static key V1-----\n")
    }

    #[test]
    fn reads_a_pritunl_like_profile() {
        let t = format!(
            "#{{\n#}}\nsetenv UV_ID abc\nclient\ndev tun\nremote 192.0.2.1 1194 udp\n\
             remote vpn.example\nport 1195\ncipher AES-128-CBC\n\
             data-ciphers AES-128-GCM:AES-128-CBC\nauth SHA1\nping 10\nping-restart 60\n\
             remote-cert-tls server\ncomp-lzo no\nauth-user-pass\nkey-direction 1\n\
             <ca>\nX\n</ca>\n<tls-auth>\n{}</tls-auth>\n",
            key()
        );
        let c = Config::parse(&t).unwrap();
        assert_eq!(
            c.remotes[0],
            Remote {
                host: "192.0.2.1".into(),
                port: 1194,
                tcp: false
            }
        );
        assert_eq!(c.remotes[1].port, 1195);
        assert_eq!(c.ciphers, [Cipher::Aes128Gcm]);
        assert!(c.needs_password && c.require_server_cert && c.is_pritunl());
        assert_eq!(c.framing, Framing::Lzo);
        assert!(matches!(c.wrap, Wrap::Auth(ref k, Some(1)) if k[1] == 0x23));
    }

    #[test]
    fn refuses_what_it_cannot_do_safely() {
        for extra in [
            "dev tap",
            "ca ca.crt",
            "data-ciphers AES-256-CBC",
            "verify-x509-name CN=x",
            "<tls-crypt-v2>\nx\n</tls-crypt-v2>",
            "<cert>\nx\n</cert>",
            "<key>\nnot closed",
            "<tls-auth>\nabc\n</tls-auth>",
        ] {
            assert!(
                Config::parse(&format!("{BASE}{extra}\n")).is_err(),
                "{extra}"
            );
        }
        assert!(Config::parse("hello").is_err());
        assert!(Config::parse(BASE).unwrap().remotes[0].tcp);
    }

    #[test]
    fn splits_words_like_openvpn() {
        assert_eq!(
            words(r#"a "b c" 'd "e' f\ g # no"#),
            ["a", "b c", "d \"e", "f g"]
        );
        assert_eq!(words(r#"setenv X """#), ["setenv", "X", ""]);
    }
}
