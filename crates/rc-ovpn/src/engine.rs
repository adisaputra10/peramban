//! Runs the tunnel and the local proxy on a thread of their own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::spawn_local;
use tokio::time::timeout;

use crate::config::{Config, Remote};
use crate::net::Net;
use crate::session::{End, Login, Session};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Off,
    Connecting,
    Connected,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// The profile this is about, as given to [`Engine::connect`].
    pub id: String,
    pub phase: Phase,
    pub address: Option<Ipv4Addr>,
    pub since: Option<Instant>,
    pub error: Option<String>,
}

enum Command {
    Connect(Box<(String, Config, Login)>),
    Disconnect,
}

pub struct Engine {
    port: u16,
    commands: mpsc::UnboundedSender<Command>,
    status: Arc<Mutex<Status>>,
}

type Changed = Arc<dyn Fn() + Send + Sync>;
/// Decides whether the program at this address may use the proxy.
type Allowed = Box<dyn Fn(SocketAddr) -> bool + Send>;

impl Engine {
    /// Open the proxy. Without a VPN it connects directly, so the browser can
    /// keep using it. `changed` is called on the engine's thread.
    pub fn start(changed: Changed, allowed: Allowed) -> io::Result<Engine> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (commands, rx) = mpsc::unbounded_channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        std::thread::Builder::new()
            .name("vpn".into())
            .spawn(move || {
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    let Ok(listener) = TcpListener::from_std(listener) else {
                        return;
                    };
                    let hub = Rc::new(Hub::default());
                    spawn_local(serve(listener, hub.clone(), allowed));
                    control(rx, hub, shared, changed).await;
                });
            })?;
        Ok(Engine {
            port,
            commands,
            status,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn connect(&self, id: &str, cfg: Config, user: &str, password: &str) {
        let login = Login {
            // Some servers refuse an empty name without looking at it.
            user: if user.is_empty() { "user" } else { user }.into(),
            password: password.into(),
        };
        let _ = self
            .commands
            .send(Command::Connect(Box::new((id.into(), cfg, login))));
    }

    pub fn disconnect(&self) {
        let _ = self.commands.send(Command::Disconnect);
    }
}

/// What the proxy connections share with the tunnel.
#[derive(Default)]
struct Hub {
    net: RefCell<Option<Rc<Net>>>,
    names: RefCell<HashMap<String, (Instant, Option<Ipv4Addr>)>>,
}

impl Hub {
    fn set(&self, net: Option<Rc<Net>>) {
        self.names.borrow_mut().clear();
        if let Some(old) = self.net.replace(net) {
            old.abort_all();
        }
    }
}

async fn control(
    mut rx: mpsc::UnboundedReceiver<Command>,
    hub: Rc<Hub>,
    status: Arc<Mutex<Status>>,
    changed: Changed,
) {
    let set = |s: Status| {
        *status.lock().unwrap_or_else(|e| e.into_inner()) = s;
        changed();
    };
    let mut next = None;
    loop {
        let cmd = match next.take() {
            Some(c) => c,
            None => match rx.recv().await {
                Some(c) => c,
                None => return,
            },
        };
        let Command::Connect(job) = cmd else {
            set(Status::default());
            continue;
        };
        let (id, cfg, login) = *job;
        set(Status {
            id: id.clone(),
            phase: Phase::Connecting,
            ..Default::default()
        });
        let connected = |address| {
            set(Status {
                id: id.clone(),
                phase: Phase::Connected,
                address,
                since: Some(Instant::now()),
                error: None,
            })
        };
        // Any new command ends the running connection.
        let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);
        let run = keep_connected(&cfg, login, &hub, &mut stop_rx, connected, || {
            set(Status {
                id: id.clone(),
                phase: Phase::Connecting,
                ..Default::default()
            })
        });
        tokio::pin!(run);
        let end = tokio::select! {
            end = &mut run => Some(end),
            cmd = rx.recv() => {
                next = cmd;
                let _ = stop_tx.try_send(());
                // Lets it say goodbye to the server.
                let _ = timeout(Duration::from_secs(2), run).await;
                None
            }
        };
        hub.set(None);
        match (end, &next) {
            (Some(end), _) => set(Status {
                id: id.clone(),
                error: Some(end.text().to_string()),
                ..Default::default()
            }),
            (None, None) => return,
            _ => {}
        }
    }
}

/// Connect, and again after a loss as long as that needs nothing from the user.
async fn keep_connected(
    cfg: &Config,
    mut login: Login,
    hub: &Hub,
    stop: &mut mpsc::Receiver<()>,
    connected: impl Fn(Option<Ipv4Addr>),
    lost: impl Fn(),
) -> End {
    let mut can_retry = false;
    let mut failures = 0;
    loop {
        let mut last = End::Lost("The VPN server did not answer".into());
        for remote in &cfg.remotes {
            let mut was_up = None;
            let up = |net: Rc<Net>| {
                was_up = Some(net.settings.token.clone());
                let address = net.settings.address;
                hub.set(Some(net));
                connected(address);
            };
            last = match run(cfg, &login, remote, stop, up).await {
                Ok(()) => return End::Lost(String::new()),
                Err(e) => e,
            };
            hub.set(None);
            if let Some(token) = was_up {
                failures = 0;
                // A one-time code works once; the server's token replaces it.
                can_retry = !cfg.needs_password || token.is_some();
                if let Some(t) = token {
                    login.password = t;
                }
                break;
            }
            if !matches!(last, End::Lost(_)) {
                break;
            }
        }
        failures += 1;
        if !can_retry || failures > 6 || !matches!(last, End::Lost(_)) {
            return last;
        }
        lost();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1 << failures)) => {}
            _ = stop.recv() => return End::Lost(String::new()),
        }
    }
}

enum Transport {
    Udp(UdpSocket),
    Tcp(TcpStream, Vec<u8>),
}

impl Transport {
    async fn open(r: &Remote) -> io::Result<Transport> {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((r.host.as_str(), r.port))
            .await?
            .collect();
        let none = || io::Error::from(io::ErrorKind::NotFound);
        if r.tcp {
            let s = timeout(Duration::from_secs(10), TcpStream::connect(&addrs[..])).await??;
            s.set_nodelay(true)?;
            return Ok(Transport::Tcp(s, Vec::new()));
        }
        let addr = *addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or(addrs.first())
            .ok_or_else(none)?;
        let s = socket2::Socket::new(
            socket2::Domain::for_address(addr),
            socket2::Type::DGRAM,
            None,
        )?;
        // Downloads arrive in bursts.
        let _ = s.set_recv_buffer_size(2 << 20);
        let _ = s.set_send_buffer_size(1 << 20);
        s.set_nonblocking(true)?;
        s.connect(&addr.into())?;
        Ok(Transport::Udp(UdpSocket::from_std(s.into())?))
    }

    /// Wait for packets, then take everything that is already there.
    async fn recv(&mut self, out: &mut Vec<Vec<u8>>) -> io::Result<()> {
        let mut buf = [0u8; 65536];
        match self {
            Transport::Udp(s) => {
                // Windows reports "nobody listens there" as an error on a later
                // read. The timeouts of the session decide, not that.
                match s.recv(&mut buf).await {
                    Ok(n) => out.push(buf[..n].to_vec()),
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
                while out.len() < 256 {
                    match s.try_recv(&mut buf) {
                        Ok(n) => out.push(buf[..n].to_vec()),
                        Err(_) => break,
                    }
                }
            }
            Transport::Tcp(s, rest) => {
                let n = s.read(&mut buf).await?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                rest.extend_from_slice(&buf[..n]);
                let mut at = 0;
                while let Some(len) = rest.get(at..at + 2) {
                    let len = u16::from_be_bytes([len[0], len[1]]) as usize;
                    let Some(p) = rest.get(at + 2..at + 2 + len) else {
                        break;
                    };
                    out.push(p.to_vec());
                    at += 2 + len;
                }
                rest.drain(..at);
            }
        }
        Ok(())
    }

    async fn send(&mut self, packets: impl Iterator<Item = Vec<u8>>) -> io::Result<()> {
        match self {
            Transport::Udp(s) => {
                for p in packets {
                    let _ = s.send(&p).await;
                }
                Ok(())
            }
            Transport::Tcp(s, _) => {
                let mut all = Vec::new();
                for p in packets {
                    all.extend((p.len() as u16).to_be_bytes());
                    all.extend_from_slice(&p);
                }
                s.write_all(&all).await
            }
        }
    }
}

/// One connection, from the first packet to its end. `Ok` when told to stop.
async fn run(
    cfg: &Config,
    login: &Login,
    remote: &Remote,
    stop: &mut mpsc::Receiver<()>,
    up: impl FnOnce(Rc<Net>),
) -> Result<(), End> {
    let mut link = tokio::select! {
        l = Transport::open(remote) => l.map_err(|e| {
            End::Lost(format!("Could not reach the VPN server {}: {e}", remote.host))
        })?,
        _ = stop.recv() => return Ok(()),
    };
    let mut s = Session::new(cfg.clone(), login.clone(), Instant::now()).map_err(End::Refused)?;
    let mut up = Some(up);
    let mut net: Option<Rc<Net>> = None;
    let mut packets = Vec::new();
    let broken = |e: io::Error| End::Lost(format!("The connection to the VPN server broke: {e}"));
    loop {
        link.send(s.out.drain(..)).await.map_err(broken)?;
        let wait = net
            .as_ref()
            .map_or(Duration::from_secs(1), |n| n.next_timer())
            .min(Duration::from_secs(1));
        let written = async {
            match &net {
                Some(n) => n.wake.notified().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = link.recv(&mut packets) => r.map_err(broken)?,
            _ = written => {}
            _ = tokio::time::sleep(wait) => {}
            _ = stop.recv() => {
                s.say_goodbye(Instant::now());
                let _ = link.send(s.out.drain(..)).await;
                return Ok(());
            }
        }
        let now = Instant::now();
        for p in packets.drain(..) {
            s.receive(&p, now)?;
        }
        s.tick(now)?;
        if s.is_ready() {
            if let Some(up) = up.take() {
                let n = Net::new(s.settings.clone());
                net = Some(n.clone());
                up(n);
            }
        }
        if let Some(n) = &net {
            let mut inbound = std::mem::take(&mut s.inbound);
            n.exchange(&mut inbound, |p| s.send(p, now));
        }
    }
}

// --------------------------------------------------------------------- proxy

async fn serve(listener: TcpListener, hub: Rc<Hub>, allowed: Allowed) {
    loop {
        match listener.accept().await {
            Ok((s, from)) if allowed(from) => {
                let hub = hub.clone();
                spawn_local(async move {
                    let _ = s.set_nodelay(true);
                    let _ = proxy(s, &hub).await;
                });
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

enum Host {
    Ip(IpAddr),
    Name(String),
}

/// One SOCKS5 connection.
async fn proxy(mut s: TcpStream, hub: &Hub) -> io::Result<()> {
    let (host, port) = timeout(Duration::from_secs(10), request(&mut s)).await??;
    match open(hub, &host, port).await {
        Ok(mut to) => {
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
            match &mut to {
                Target::Tunnel(t) => relay(&mut s, t).await,
                Target::Direct(t) => relay(&mut s, t).await,
            }
        }
        Err(e) => {
            let code = match e.kind() {
                io::ErrorKind::ConnectionRefused => 5,
                io::ErrorKind::TimedOut => 3,
                _ => 4,
            };
            s.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
        }
    }
}

async fn relay<T>(a: &mut TcpStream, b: &mut T) -> io::Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    tokio::io::copy_bidirectional_with_sizes(a, b, 64 * 1024, 64 * 1024)
        .await
        .map(|_| ())
}

async fn request(s: &mut TcpStream) -> io::Result<(Host, u16)> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await?;
    // A web page can make the browser talk HTTP to this port, but not SOCKS.
    if head[0] != 5 {
        return Err(bad());
    }
    let mut methods = vec![0; head[1] as usize];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        s.write_all(&[5, 0xff]).await?;
        return Err(bad());
    }
    s.write_all(&[5, 0]).await?;
    let mut r = [0u8; 4];
    s.read_exact(&mut r).await?;
    if r[0] != 5 || r[1] != 1 {
        s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err(bad());
    }
    let host = match r[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await?;
            Host::Ip(IpAddr::from(a))
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await?;
            Host::Ip(IpAddr::from(a).to_canonical())
        }
        3 => {
            let len = s.read_u8().await? as usize;
            let mut name = vec![0; len];
            s.read_exact(&mut name).await?;
            let name = String::from_utf8(name).map_err(|_| bad())?;
            match name.parse() {
                Ok(ip) => Host::Ip(ip),
                Err(_) => Host::Name(name.to_ascii_lowercase()),
            }
        }
        _ => return Err(bad()),
    };
    Ok((host, s.read_u16().await?))
}

enum Target {
    Tunnel(crate::net::Stream),
    Direct(TcpStream),
}

/// Through the tunnel if the VPN is responsible for the address, else directly.
async fn open(hub: &Hub, host: &Host, port: u16) -> io::Result<Target> {
    let net = hub.net.borrow().clone();
    if let Some(net) = net {
        let ip = match host {
            Host::Ip(IpAddr::V4(ip)) => Some(*ip),
            // The tunnel carries IPv4 only. With everything going through it,
            // an IPv6 address must not slip past.
            Host::Ip(_) if net.settings.everything => {
                return Err(io::ErrorKind::HostUnreachable.into())
            }
            Host::Ip(_) => None,
            Host::Name(n) => resolve(hub, &net, n).await,
        };
        match ip {
            Some(ip) if net.covers(ip) => return net.connect(ip, port).await.map(Target::Tunnel),
            None if net.settings.everything => return Err(io::ErrorKind::NotFound.into()),
            _ => {}
        }
    }
    let addrs: Vec<SocketAddr> = match host {
        Host::Ip(ip) => vec![(*ip, port).into()],
        Host::Name(n) => tokio::net::lookup_host((n.as_str(), port)).await?.collect(),
    };
    let s = timeout(Duration::from_secs(30), connect_first(addrs)).await??;
    let _ = s.set_nodelay(true);
    Ok(Target::Direct(s))
}

/// Connect to whichever address answers first, as browsers do: a broken IPv6
/// route must not hold up every page.
async fn connect_first(addrs: Vec<SocketAddr>) -> io::Result<TcpStream> {
    let (v6, v4): (Vec<SocketAddr>, Vec<SocketAddr>) = addrs.into_iter().partition(|a| a.is_ipv6());
    let mut order: Vec<SocketAddr> = Vec::new();
    for i in 0..v6.len().max(v4.len()) {
        order.extend(v6.get(i));
        order.extend(v4.get(i));
    }
    let mut order = order.into_iter();
    let mut tries = tokio::task::JoinSet::new();
    let mut error = io::Error::from(io::ErrorKind::NotFound);
    loop {
        if let Some(a) = order.next() {
            tries.spawn(TcpStream::connect(a));
        } else if tries.is_empty() {
            return Err(error);
        }
        let more = order.len() > 0;
        tokio::select! {
            r = tries.join_next() => match r {
                Some(Ok(Ok(s))) => return Ok(s),
                Some(Ok(Err(e))) => error = e,
                _ => {}
            },
            _ = tokio::time::sleep(Duration::from_millis(250)), if more => {}
        }
    }
}

async fn resolve(hub: &Hub, net: &Rc<Net>, name: &str) -> Option<Ipv4Addr> {
    const KEEP: Duration = Duration::from_secs(60);
    let now = Instant::now();
    if let Some((at, ip)) = hub.names.borrow().get(name) {
        if now - *at < KEEP {
            return *ip;
        }
    }
    let mut ip = None;
    if net.has_dns() {
        ip = net.lookup(name).await.and_then(|l| l.first().copied());
    }
    if ip.is_none() {
        // Public names the VPN's name server does not know.
        ip = tokio::net::lookup_host((name, 0))
            .await
            .ok()
            .and_then(|mut l| {
                l.find_map(|a| match a.ip() {
                    IpAddr::V4(ip) => Some(ip),
                    IpAddr::V6(_) => None,
                })
            });
    }
    let mut names = hub.names.borrow_mut();
    if names.len() > 2000 {
        names.retain(|_, (at, _)| now - *at < KEEP);
    }
    names.insert(name.to_string(), (now, ip));
    ip
}
