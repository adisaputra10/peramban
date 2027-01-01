//! The OpenVPN protocol, without sockets: packets go in, packets come out.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection};

use crate::config::{framing, route, Config, Framing, NameCheck};
use crate::crypto::{tls1_prf, Cipher, DataKeys, Wrapper};

const SOFT_RESET: u8 = 3;
const CONTROL: u8 = 4;
const ACK: u8 = 5;
const DATA_V1: u8 = 6;
const HARD_RESET_CLIENT: u8 = 7;
const HARD_RESET_SERVER: u8 = 8;
const DATA_V2: u8 = 9;

/// Control packets on the way at the same time, and TLS bytes in each.
const WINDOW: usize = 4;
const CHUNK: usize = 1100;
const HANDSHAKE: Duration = Duration::from_secs(40);

const PING: [u8; 16] = [
    0x2a, 0x18, 0x7b, 0xf3, 0x64, 0x1e, 0xb4, 0xcb, 0x07, 0xed, 0x2d, 0x0a, 0x98, 0x1f, 0xc7, 0x48,
];
/// The "I am leaving" message, so the server frees the address at once.
const EXIT: [u8; 17] = [
    0x28, 0x7f, 0x34, 0x6b, 0xd4, 0xef, 0x7a, 0x81, 0x2d, 0x56, 0xb8, 0xd3, 0xaf, 0xc5, 0x45, 0x9c,
    6,
];

/// Why the connection ended, in words for the user.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// Wrong password or code: trying again by itself is pointless.
    Auth(String),
    Refused(String),
    /// No answer, or the server asked to start over.
    Lost(String),
}

impl End {
    pub fn text(&self) -> &str {
        match self {
            End::Auth(s) | End::Refused(s) | End::Lost(s) => s,
        }
    }
}

/// What the server assigned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub address: Option<Ipv4Addr>,
    /// (network, mask) pairs that go through the tunnel.
    pub routes: Vec<(u32, u32)>,
    pub everything: bool,
    pub dns: Vec<Ipv4Addr>,
    pub mtu: u16,
    peer_id: Option<u32>,
    cipher: Option<Cipher>,
    framing: Option<Framing>,
    exporter: bool,
    ping: u32,
    ping_restart: u32,
    pub token: Option<String>,
}

#[derive(Clone, Default)]
pub struct Login {
    pub user: String,
    pub password: String,
}

/// One TLS negotiation and the data key it produces.
struct Key {
    id: u8,
    born: Instant,
    remote: Option<[u8; 8]>,
    next_send: u32,
    waiting: VecDeque<(u8, Vec<u8>)>,
    unacked: Vec<Unacked>,
    next_recv: u32,
    early: BTreeMap<u32, Vec<u8>>,
    acks: Vec<u32>,
    tls: Box<ClientConnection>,
    /// The TLS handshake starts once the server has answered the reset.
    started: bool,
    secret: [u8; 112],
    sent_secret: bool,
    server_random: Option<[u8; 64]>,
    plain: Vec<u8>,
    data: Option<DataKeys>,
}

struct Unacked {
    id: u32,
    op: u8,
    body: Vec<u8>,
    sent: Instant,
    wait: Duration,
}

pub struct Session {
    cfg: Config,
    login: Login,
    tls: Arc<ClientConfig>,
    wrap: Wrapper,
    local: [u8; 8],
    /// Newest last. The older key still opens packets on the way.
    keys: Vec<Key>,
    /// Packets for the server.
    pub out: VecDeque<Vec<u8>>,
    /// IP packets from the tunnel.
    pub inbound: VecDeque<Vec<u8>>,
    pub settings: Settings,
    push: Vec<String>,
    ready: bool,
    asked: Option<Instant>,
    last_in: Instant,
    last_out: Instant,
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the system has no random numbers");
    b
}

impl Session {
    pub fn new(cfg: Config, login: Login, now: Instant) -> Result<Session, String> {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as u32);
        let mut s = Session {
            tls: tls_config(&cfg)?,
            wrap: Wrapper::new(&cfg.wrap, cfg.auth, unix),
            login,
            local: random(),
            keys: Vec::new(),
            out: VecDeque::new(),
            inbound: VecDeque::new(),
            settings: Settings::default(),
            push: Vec::new(),
            ready: false,
            asked: None,
            last_in: now,
            last_out: now,
            cfg,
        };
        let key = s.new_key(0, None, HARD_RESET_CLIENT, now)?;
        s.keys.push(key);
        s.flush(now);
        Ok(s)
    }

    /// Whether the tunnel can carry traffic.
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    fn new_key(
        &self,
        id: u8,
        remote: Option<[u8; 8]>,
        reset: u8,
        now: Instant,
    ) -> Result<Key, String> {
        // The name is not used: OpenVPN trusts the CA of the profile.
        let name = ServerName::try_from("openvpn").expect("valid name");
        let mut tls = ClientConnection::new(self.tls.clone(), name)
            .map_err(|e| format!("could not start TLS: {e}"))?;
        tls.set_buffer_limit(None);
        Ok(Key {
            id,
            born: now,
            remote,
            next_send: 0,
            waiting: VecDeque::from([(reset, Vec::new())]),
            unacked: Vec::new(),
            next_recv: 0,
            early: BTreeMap::new(),
            acks: Vec::new(),
            tls: Box::new(tls),
            started: false,
            secret: random(),
            sent_secret: false,
            server_random: None,
            plain: Vec::new(),
            data: None,
        })
    }

    /// Handle one packet from the server.
    pub fn receive(&mut self, packet: &[u8], now: Instant) -> Result<(), End> {
        let Some(&first) = packet.first() else {
            return Ok(());
        };
        let (op, key_id) = (first >> 3, first & 7);
        if op == DATA_V1 || op == DATA_V2 {
            let head = if op == DATA_V2 { 4 } else { 1 };
            let open = self
                .keys
                .iter_mut()
                .rev()
                .filter(|k| k.id == key_id)
                .find_map(|k| k.data.as_mut()?.open(packet, head));
            if let Some(ip) = open.and_then(|d| unframe(d, self.framing())) {
                self.last_in = now;
                if ip != PING {
                    self.inbound.push_back(ip);
                }
            }
            return Ok(());
        }
        if !matches!(op, SOFT_RESET | CONTROL | ACK | HARD_RESET_SERVER) {
            return Ok(());
        }
        // Forged or damaged packets are ignored, they must not end the session.
        let Some(plain) = self.wrap.unwrap(packet) else {
            return Ok(());
        };
        let Some(c) = Control::parse(op, &plain) else {
            return Ok(());
        };
        if c.for_session.is_some_and(|s| s != self.local) {
            return Ok(());
        }
        if op == SOFT_RESET && self.keys.last().is_some_and(|k| k.id != key_id) {
            let k = self.keys.last().expect("checked");
            // Only from our server, and only once the current key works.
            if k.remote != Some(c.session) || k.data.is_none() {
                return Ok(());
            }
            let key = self
                .new_key(key_id, Some(c.session), SOFT_RESET, now)
                .map_err(End::Refused)?;
            if self.keys.len() > 1 {
                self.keys.remove(0);
            }
            self.keys.push(key);
        }
        let Some(k) = self.keys.iter_mut().rev().find(|k| k.id == key_id) else {
            return Ok(());
        };
        match k.remote {
            Some(r) if r != c.session => return Ok(()),
            None if op != HARD_RESET_SERVER => return Ok(()),
            _ => k.remote = Some(c.session),
        }
        self.last_in = now;
        k.unacked.retain(|u| !c.acks.contains(&u.id));
        if let Some(id) = c.packet_id {
            // Acknowledge repeats too: our first answer may have been lost.
            if id < k.next_recv + 64 && !k.acks.contains(&id) {
                k.acks.push(id);
            }
            if id >= k.next_recv && id < k.next_recv + 64 {
                k.early.insert(id, c.body);
            }
        }
        while let Some(body) = k.early.remove(&k.next_recv) {
            k.next_recv += 1;
            k.started = true;
            let mut rest = &body[..];
            while !rest.is_empty() {
                let read = k.tls.read_tls(&mut rest);
                let state = read
                    .map_err(|e| e.to_string())
                    .and_then(|_| k.tls.process_new_packets().map_err(|e| tls_error(&e)));
                match state {
                    Ok(s) => {
                        let at = k.plain.len();
                        k.plain.resize(at + s.plaintext_bytes_to_read(), 0);
                        let _ = k.tls.reader().read_exact(&mut k.plain[at..]);
                    }
                    Err(e) => return Err(End::Refused(e)),
                }
            }
        }
        let at = self
            .keys
            .iter()
            .position(|k| k.id == key_id)
            .expect("found");
        self.advance(at, now)?;
        self.flush(now);
        Ok(())
    }

    /// Move a negotiation forward as far as the received data allows.
    fn advance(&mut self, at: usize, now: Instant) -> Result<(), End> {
        let first = !self.ready;
        let k = &mut self.keys[at];
        if !k.started {
            return Ok(());
        }
        if !k.tls.is_handshaking() && !k.sent_secret {
            k.sent_secret = true;
            let msg = hello(&self.cfg, &self.login, &self.settings, &k.secret);
            let _ = k.tls.writer().write_all(&msg);
        }
        if k.sent_secret && k.server_random.is_none() {
            // 0u32, method 2, 64 random bytes, then the options as text.
            if k.plain.len() >= 71 {
                let len = u16::from_be_bytes([k.plain[69], k.plain[70]]) as usize;
                if k.plain[..5] != [0, 0, 0, 0, 2] {
                    return Err(End::Refused(
                        "the server uses an unknown key exchange".into(),
                    ));
                }
                if k.plain.len() >= 71 + len {
                    let mut r = [0; 64];
                    r.copy_from_slice(&k.plain[5..69]);
                    k.server_random = Some(r);
                    k.plain.drain(..71 + len);
                }
            }
        }
        if k.server_random.is_some() {
            // The server may send empty user and password fields here.
            while let Some(end) = self.keys[at].plain.iter().position(|b| *b == 0) {
                let msg: Vec<u8> = self.keys[at].plain.drain(..=end).collect();
                let msg = String::from_utf8_lossy(&msg[..end]).into_owned();
                let msg = msg.trim_start_matches(|c: char| c.is_control()).to_string();
                self.message(&msg)?;
                if self.ready && first {
                    break;
                }
            }
        }
        if self.ready {
            self.derive(at)?;
        } else if self.keys[at].server_random.is_some()
            && self.asked.is_none_or(|t| now - t > Duration::from_secs(5))
        {
            self.asked = Some(now);
            let _ = self.keys[at].tls.writer().write_all(b"PUSH_REQUEST\0");
        }
        Ok(())
    }

    /// A control message from the server.
    fn message(&mut self, msg: &str) -> Result<(), End> {
        let (name, rest) = msg.split_once(',').unwrap_or((msg, ""));
        match name {
            "PUSH_REPLY" if !self.ready => {
                let mut more = false;
                for o in rest.split(',').filter(|o| !o.is_empty()) {
                    match o {
                        "push-continuation 2" => more = true,
                        "push-continuation 1" => {}
                        _ => self.push.push(o.to_string()),
                    }
                }
                if !more {
                    let push = std::mem::take(&mut self.push);
                    self.settings = settings(&self.cfg, &push).map_err(End::Refused)?;
                    self.ready = true;
                }
            }
            // Later replies only bring a new token.
            "PUSH_REPLY" => {
                for o in rest.split(',') {
                    if let Some(t) = o.strip_prefix("auth-token ") {
                        self.settings.token = Some(t.to_string());
                    }
                }
            }
            "AUTH_FAILED" => {
                // The reason can be a machine-readable challenge.
                let why = if rest.is_empty() || rest.starts_with("CRV1:") {
                    String::new()
                } else {
                    format!(" ({rest})")
                };
                return Err(End::Auth(format!(
                    "The server refused the password or OTP code{why}"
                )));
            }
            "AUTH_PENDING" => {
                return Err(End::Refused(
                    "This server wants a sign-in in a web page, which is not supported yet".into(),
                ))
            }
            "RESTART" => return Err(End::Lost("The server restarted the connection".into())),
            "HALT" => return Err(End::Refused("The server closed the connection".into())),
            _ => {}
        }
        Ok(())
    }

    fn derive(&mut self, at: usize) -> Result<(), End> {
        let (local, s) = (self.local, &self.settings);
        let cipher = s.cipher.unwrap_or(self.cfg.ciphers[0]);
        let k = &mut self.keys[at];
        let (Some(server), Some(remote), None) = (k.server_random, k.remote, &k.data) else {
            return Ok(());
        };
        let mut block = [0u8; 256];
        if s.exporter {
            k.tls
                .export_keying_material(&mut block, b"EXPORTER-OpenVPN-datakeys", None)
                .map_err(|e| End::Refused(format!("could not derive the keys: {e}")))?;
        } else {
            let (pre, rnd) = k.secret.split_at(48);
            let mut master = [0u8; 48];
            tls1_prf(
                pre,
                &[b"OpenVPN master secret", &rnd[..32], &server[..32]],
                &mut master,
            );
            tls1_prf(
                &master,
                &[
                    b"OpenVPN key expansion",
                    &rnd[32..],
                    &server[32..],
                    &local,
                    &remote,
                ],
                &mut block,
            );
        }
        k.secret.fill(0);
        k.data = Some(DataKeys::new(cipher, &block));
        Ok(())
    }

    fn framing(&self) -> Framing {
        self.settings.framing.unwrap_or(self.cfg.framing)
    }

    /// Queue control packets that may go now.
    fn flush(&mut self, now: Instant) {
        for k in &mut self.keys {
            if k.started {
                let mut buf = Vec::new();
                while k.tls.wants_write() && k.tls.write_tls(&mut buf).is_ok_and(|n| n > 0) {}
                for c in buf.chunks(CHUNK) {
                    k.waiting.push_back((CONTROL, c.to_vec()));
                }
            }
            while k.unacked.len() < WINDOW {
                let Some((op, body)) = k.waiting.pop_front() else {
                    break;
                };
                let u = Unacked {
                    id: k.next_send,
                    op,
                    body,
                    sent: now,
                    wait: Duration::from_secs(1),
                };
                k.next_send += 1;
                let acks: Vec<u32> = k.acks.drain(..k.acks.len().min(4)).collect();
                let p = control(
                    u.op,
                    k.id,
                    &self.local,
                    &acks,
                    k.remote,
                    Some(u.id),
                    &u.body,
                );
                self.out.push_back(self.wrap.wrap(&p));
                k.unacked.push(u);
            }
            while !k.acks.is_empty() && k.remote.is_some() {
                let acks: Vec<u32> = k.acks.drain(..k.acks.len().min(8)).collect();
                let p = control(ACK, k.id, &self.local, &acks, k.remote, None, &[]);
                self.out.push_back(self.wrap.wrap(&p));
            }
        }
    }

    /// Timers: repeat lost packets, keep the connection open, notice its end.
    pub fn tick(&mut self, now: Instant) -> Result<(), End> {
        for k in &mut self.keys {
            for u in &mut k.unacked {
                if now - u.sent >= u.wait {
                    u.sent = now;
                    u.wait = (u.wait * 2).min(Duration::from_secs(8));
                    let p = control(u.op, k.id, &self.local, &[], k.remote, Some(u.id), &u.body);
                    self.out.push_back(self.wrap.wrap(&p));
                }
            }
        }
        let newest = self.keys.len() - 1;
        let k = &self.keys[newest];
        if k.data.is_none() && now - k.born > HANDSHAKE {
            let why = match (self.ready, k.remote) {
                (true, _) => "The connection could not be renewed",
                (_, None) => "The VPN server did not answer",
                _ => "The VPN server stopped answering while connecting",
            };
            return Err(End::Lost(why.into()));
        }
        if k.data.as_ref().is_some_and(DataKeys::nearly_used_up) {
            return Err(End::Lost("The connection has to be renewed".into()));
        }
        if !self.ready {
            self.advance(newest, now)?;
            self.flush(now);
            return Ok(());
        }
        let every = |s: u32| Duration::from_secs(s as u64);
        if self.settings.ping_restart > 0 && now - self.last_in > every(self.settings.ping_restart)
        {
            return Err(End::Lost("The VPN server stopped answering".into()));
        }
        if self.settings.ping > 0 && now - self.last_out >= every(self.settings.ping) {
            self.send(&PING, now);
        }
        self.flush(now);
        Ok(())
    }

    /// Send an IP packet through the tunnel.
    pub fn send(&mut self, ip: &[u8], now: Instant) {
        let framed = frame(ip, self.framing());
        let Some(k) = self.keys.iter_mut().rev().find(|k| k.data.is_some()) else {
            return;
        };
        let mut head = [0u8; 4];
        let head = match self.settings.peer_id {
            Some(p) => {
                head = p.to_be_bytes();
                head[0] = DATA_V2 << 3 | k.id;
                &head[..]
            }
            None => {
                head[0] = DATA_V1 << 3 | k.id;
                &head[..1]
            }
        };
        if let Some(p) = k.data.as_mut().and_then(|d| d.seal(head, &framed)) {
            self.out.push_back(p);
            self.last_out = now;
        }
    }

    pub fn say_goodbye(&mut self, now: Instant) {
        if self.ready {
            self.send(&EXIT, now);
        }
    }
}

struct Control {
    session: [u8; 8],
    acks: Vec<u32>,
    for_session: Option<[u8; 8]>,
    packet_id: Option<u32>,
    body: Vec<u8>,
}

impl Control {
    fn parse(op: u8, p: &[u8]) -> Option<Control> {
        let word = |b: &[u8]| Some(u32::from_be_bytes(b.try_into().ok()?));
        let session = p.get(1..9)?.try_into().ok()?;
        let n = *p.get(9)? as usize;
        let mut at = 10 + n * 4;
        let acks = p
            .get(10..at)?
            .chunks(4)
            .map(word)
            .collect::<Option<Vec<u32>>>()?;
        let mut for_session = None;
        if n > 0 {
            for_session = Some(p.get(at..at + 8)?.try_into().ok()?);
            at += 8;
        }
        let mut packet_id = None;
        if op != ACK {
            packet_id = Some(word(p.get(at..at + 4)?)?);
            at += 4;
        }
        Some(Control {
            session,
            acks,
            for_session,
            packet_id,
            body: p.get(at..)?.to_vec(),
        })
    }
}

fn control(
    op: u8,
    key: u8,
    local: &[u8; 8],
    acks: &[u32],
    remote: Option<[u8; 8]>,
    id: Option<u32>,
    body: &[u8],
) -> Vec<u8> {
    let mut p = vec![op << 3 | key];
    p.extend_from_slice(local);
    p.push(acks.len() as u8);
    acks.iter().for_each(|a| p.extend(a.to_be_bytes()));
    if let (false, Some(r)) = (acks.is_empty(), remote) {
        p.extend_from_slice(&r);
    }
    p.extend(id.iter().flat_map(|i| i.to_be_bytes()));
    p.extend_from_slice(body);
    p
}

/// Our half of the key exchange, with the login and what we support.
fn hello(cfg: &Config, login: &Login, s: &Settings, secret: &[u8; 112]) -> Vec<u8> {
    let mut m = vec![0, 0, 0, 0, 2];
    m.extend_from_slice(secret);
    let mut text = |t: &str| {
        m.extend(((t.len() + 1) as u16).to_be_bytes());
        m.extend_from_slice(t.as_bytes());
        m.push(0);
    };
    let cipher = cfg.ciphers[0].name();
    text(&format!(
        "V4,dev-type tun,tun-mtu {},proto UDPv4,cipher {cipher},auth [null-digest],key-method 2,tls-client",
        cfg.mtu
    ));
    if cfg.needs_password || s.token.is_some() {
        text(&login.user);
        // On a renewal the code is long used up; the server gave a token for it.
        text(s.token.as_deref().unwrap_or(&login.password));
    } else {
        text("");
        text("");
    }
    let ciphers: Vec<&str> = cfg.ciphers.iter().map(|c| c.name()).collect();
    let mut info = format!(
        "IV_VER=2.6.0\nIV_PLAT=win\nIV_TCPNL=1\nIV_NCP=2\nIV_CIPHERS={}\nIV_PROTO=10\n\
         IV_LZO_STUB=1\nIV_COMP_STUB=1\nIV_COMP_STUBv2=1\nIV_GUI_VER=PerambanWeb\n",
        ciphers.join(":")
    );
    for (k, v) in &cfg.env {
        info.push_str(&format!("{k}={v}\n"));
    }
    text(&info);
    m
}

fn settings(cfg: &Config, push: &[String]) -> Result<Settings, String> {
    let mut s = Settings {
        mtu: cfg.mtu,
        routes: cfg.routes.clone(),
        everything: cfg.redirect_gateway,
        ping: cfg.ping,
        ping_restart: cfg.ping_restart,
        ..Default::default()
    };
    for o in push {
        let w: Vec<String> = o.split_whitespace().map(str::to_string).collect();
        let arg = |i: usize| w.get(i).map(String::as_str);
        let num = |i: usize| arg(i).and_then(|v| v.parse::<u32>().ok());
        match arg(0).unwrap_or("") {
            "ifconfig" => {
                s.address = arg(1).and_then(|a| a.parse().ok());
                // With a netmask the whole subnet is reachable.
                if let Some(r) = route(&w).filter(|r| r.1 >= 0xff00_0000) {
                    s.routes.push(r);
                }
            }
            "route" => s.routes.extend(route(&w)),
            "redirect-gateway" | "redirect-private" => s.everything |= o.starts_with("redirect-g"),
            "dhcp-option" if arg(1) == Some("DNS") => s
                .dns
                .extend(arg(2).and_then(|a| a.parse::<Ipv4Addr>().ok())),
            "peer-id" => s.peer_id = num(1).map(|p| p & 0xff_ffff),
            "cipher" => {
                let name = arg(1).unwrap_or("");
                s.cipher = Some(Cipher::from_name(name).ok_or_else(|| {
                    format!("The server chose the old cipher {name}, which is not supported")
                })?);
            }
            "auth-token" => s.token = arg(1).map(str::to_string),
            "ping" => s.ping = num(1).unwrap_or(s.ping),
            "ping-restart" => s.ping_restart = num(1).unwrap_or(s.ping_restart),
            "tun-mtu" => s.mtu = num(1).unwrap_or(1500).clamp(576, 1500) as u16,
            "comp-lzo" | "compress" => s.framing = Some(framing(&w)),
            "key-derivation" => s.exporter |= arg(1) == Some("tls-ekm"),
            "protocol-flags" => s.exporter |= w.iter().any(|f| f == "tls-ekm"),
            _ => {}
        }
    }
    if s.address.is_none() {
        return Err("The server assigned no IPv4 address".into());
    }
    Ok(s)
}

fn frame(ip: &[u8], f: Framing) -> Vec<u8> {
    let mut v = Vec::with_capacity(ip.len() + 2);
    match f {
        Framing::None => v.extend_from_slice(ip),
        Framing::Lzo => {
            v.push(0xfa);
            v.extend_from_slice(ip);
        }
        Framing::Swap => {
            v.extend_from_slice(ip);
            if let Some(first) = ip.first() {
                v.push(*first);
                v[0] = 0xfb;
            }
        }
        Framing::V2 => {
            if ip.first() == Some(&0x50) {
                v.extend([0x50, 0]);
            }
            v.extend_from_slice(ip);
        }
    }
    v
}

/// Undo [`frame`]. Really compressed packets are dropped.
fn unframe(mut d: Vec<u8>, f: Framing) -> Option<Vec<u8>> {
    match (f, *d.first()?) {
        (Framing::None, _) => {}
        (Framing::V2, 0x50) => {
            if d.get(1) != Some(&0) {
                return None;
            }
            d.drain(..2);
        }
        (Framing::V2, _) => {}
        (_, 0xfa) => {
            d.remove(0);
        }
        (_, 0xfb) => {
            let last = d.pop()?;
            *d.first_mut()? = last;
        }
        _ => return None,
    }
    Some(d)
}

fn tls_error(e: &rustls::Error) -> String {
    match e {
        rustls::Error::InvalidCertificate(c) => {
            format!("The server's certificate does not match this profile ({c:?})")
        }
        rustls::Error::AlertReceived(a) => {
            format!("The server refused this profile's certificate ({a:?})")
        }
        e => format!("The secure connection failed: {e}"),
    }
}

fn tls_config(cfg: &Config) -> Result<Arc<ClientConfig>, String> {
    let certs = |pem: &str| -> Result<Vec<CertificateDer<'static>>, String> {
        let list: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(pem.as_bytes()).collect();
        list.ok()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| "a certificate in the profile is damaged".to_string())
    };
    // Deprecated for lacking post-quantum key exchange. The alternative needs CMake
    // and NASM to build, and OpenVPN servers rarely offer it.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Verifier {
        roots: certs(&cfg.ca)?,
        require_server: cfg.require_server_cert,
        name: cfg.name_check.clone(),
        algs: provider.signature_verification_algorithms,
    };
    let b = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier));
    let mut c = match (&cfg.cert, &cfg.key) {
        (Some(cert), Some(key)) => {
            if key.contains("ENCRYPTED") {
                return Err("profiles whose key has its own password are not supported yet".into());
            }
            let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
                .map_err(|_| "the key in the profile is damaged".to_string())?;
            b.with_client_auth_cert(certs(cert)?, key)
                .map_err(|e| format!("the certificate in the profile cannot be used: {e}"))?
        }
        _ => b.with_no_client_auth(),
    };
    // Every negotiation is a full one: a resumed session would skip the check.
    c.resumption = rustls::client::Resumption::disabled();
    c.enable_sni = false;
    Ok(Arc::new(c))
}

/// Accepts a server whose certificate comes from the profile's own CA.
/// The host name is not compared: OpenVPN certificates do not carry it.
#[derive(Debug)]
struct Verifier {
    roots: Vec<CertificateDer<'static>>,
    require_server: bool,
    name: Option<NameCheck>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        use rustls::CertificateError::*;
        // id-kp-serverAuth
        const SERVER: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 1];
        let bad = |e: webpki::Error| {
            rustls::Error::InvalidCertificate(match e {
                webpki::Error::CertExpired { .. } => Expired,
                webpki::Error::CertNotValidYet { .. } => NotValidYet,
                webpki::Error::UnknownIssuer => UnknownIssuer,
                webpki::Error::RequiredEkuNotFoundContext(_) => InvalidPurpose,
                e => Other(rustls::OtherError(Arc::new(e))),
            })
        };
        let anchors = self
            .roots
            .iter()
            .map(webpki::anchor_from_trusted_cert)
            .collect::<Result<Vec<_>, _>>()
            .map_err(bad)?;
        let usage = if self.require_server {
            webpki::KeyUsage::required(SERVER)
        } else {
            webpki::KeyUsage::server_auth()
        };
        let cert = webpki::EndEntityCert::try_from(end_entity).map_err(bad)?;
        cert.verify_for_usage(
            self.algs.all,
            &anchors,
            intermediates,
            now,
            usage,
            None,
            None,
        )
        .map_err(bad)?;
        if let Some(want) = &self.name {
            let cn = common_name(cert.subject());
            let ok = match (want, &cn) {
                (NameCheck::Exact(n), Some(cn)) => cn == n,
                (NameCheck::Prefix(p), Some(cn)) => cn.starts_with(p.as_str()),
                _ => false,
            };
            if !ok {
                return Err(rustls::Error::InvalidCertificate(NotValidForName));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// The common name in a DER subject. The bytes were already checked by webpki.
fn common_name(subject: &[u8]) -> Option<String> {
    const OID: &[u8] = &[6, 3, 0x55, 4, 3];
    let at = subject.windows(OID.len()).position(|w| w == OID)? + OID.len();
    let len = *subject.get(at + 1)? as usize;
    // 64 characters are the limit, so the length is always one byte.
    (len < 128)
        .then(|| subject.get(at + 2..at + 2 + len))
        .flatten()
        .and_then(|b| String::from_utf8(b.to_vec()).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_round_trips() {
        for f in [Framing::None, Framing::Lzo, Framing::Swap, Framing::V2] {
            for p in [&b"E"[..], b"Epacket", &[0x50, 1, 2]] {
                assert_eq!(unframe(frame(p, f), f).as_deref(), Some(p), "{f:?}");
            }
            assert_eq!(unframe(Vec::new(), f), None);
        }
        assert_eq!(unframe(vec![0x66, 1, 2], Framing::Lzo), None);
        assert_eq!(unframe(vec![0xfb], Framing::Swap), None);
    }

    #[test]
    fn control_packets_parse_back() {
        let p = control(CONTROL, 2, &[1; 8], &[3, 4], Some([2; 8]), Some(9), b"x");
        let c = Control::parse(CONTROL, &p).unwrap();
        assert_eq!(
            (c.session, c.acks, c.packet_id),
            ([1; 8], vec![3, 4], Some(9))
        );
        assert_eq!((c.for_session, &c.body[..]), (Some([2; 8]), &b"x"[..]));
        for n in 0..p.len() - 1 {
            assert!(Control::parse(CONTROL, &p[..n]).is_none());
        }
    }

    #[test]
    fn reads_what_the_server_pushes() {
        let cfg = Config::parse("remote a 1 udp\n<ca>\nx\n</ca>\n").unwrap();
        let push = |t: &str| -> Vec<String> { t.split(',').map(str::to_string).collect() };
        let s = settings(
            &cfg,
            &push(
                "comp-lzo no,route 10.50.0.0 255.255.0.0,dhcp-option DNS 10.50.2.1,\
                 ifconfig 10.8.0.7 255.255.255.0,peer-id 2,cipher AES-128-GCM,ping 10",
            ),
        )
        .unwrap();
        assert_eq!(s.address, Some(Ipv4Addr::new(10, 8, 0, 7)));
        assert_eq!(
            s.routes,
            [(0x0a32_0000, 0xffff_0000), (0x0a08_0000, 0xffff_ff00)]
        );
        assert_eq!((s.peer_id, s.cipher), (Some(2), Some(Cipher::Aes128Gcm)));
        assert!(!s.everything && !s.exporter);
        assert!(settings(&cfg, &push("ping 1")).is_err());
        assert!(settings(&cfg, &push("ifconfig 1.2.3.4 1.2.3.5,cipher BF-CBC")).is_err());
    }

    #[test]
    fn finds_the_common_name() {
        let der = [&[0x30, 9, 6, 3, 0x55, 4, 3, 0x0c, 2][..], b"ab"].concat();
        assert_eq!(common_name(&der).as_deref(), Some("ab"));
        assert_eq!(common_name(&der[..8]), None);
    }
}
