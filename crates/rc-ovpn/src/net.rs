//! TCP connections and name lookups inside the tunnel, on a small TCP/IP stack.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::io;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dns, tcp};
use smoltcp::time::Instant;
use smoltcp::wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr, IpEndpoint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Notify;

use crate::session::Settings;

/// Leaves room for the tunnel's own headers, so packets need no splitting.
const MAX_MTU: u16 = 1360;
/// Only touched memory is really used, so idle connections stay cheap.
const RECV_BUFFER: usize = 512 * 1024;
const SEND_BUFFER: usize = 256 * 1024;

struct Pipe {
    mtu: usize,
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0; len];
        let r = f(&mut b);
        self.0.push_back(b);
        r
    }
}

impl Device for Pipe {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
        Some((Rx(self.rx.pop_front()?), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        // Sending in portions keeps the queue short and the timers honest.
        (self.tx.len() < 128).then_some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = self.mtu;
        c
    }
}

struct Stack {
    iface: Interface,
    sockets: SocketSet<'static>,
    pipe: Pipe,
    dns: Option<SocketHandle>,
    /// Closed by the browser, but the last data may still be on the way.
    leaving: Vec<(SocketHandle, Instant)>,
    next_port: u16,
}

pub struct Net {
    stack: RefCell<Stack>,
    /// Something was written: the engine has packets to send.
    pub wake: Notify,
    pub settings: Settings,
}

impl Net {
    pub fn new(settings: Settings) -> Rc<Net> {
        let address = settings.address.unwrap_or(Ipv4Addr::UNSPECIFIED);
        let mut pipe = Pipe {
            mtu: settings.mtu.min(MAX_MTU) as usize,
            rx: VecDeque::new(),
            tx: VecDeque::new(),
        };
        let mut cfg = Config::new(HardwareAddress::Ip);
        let mut seed = [0; 8];
        let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut seed);
        cfg.random_seed = u64::from_be_bytes(seed);
        let mut iface = Interface::new(cfg, &mut pipe, Instant::now());
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(address), 32));
        });
        // Which addresses go here was decided before; all of them go out.
        let _ = iface.routes_mut().add_default_ipv4_route(address);
        let mut sockets = SocketSet::new(Vec::new());
        // A name server outside the tunnel would be asked in vain.
        let servers: Vec<IpAddress> = settings
            .dns
            .iter()
            .filter(|d| covers(&settings, **d))
            .take(4)
            .map(|d| IpAddress::Ipv4(*d))
            .collect();
        let dns =
            (!servers.is_empty()).then(|| sockets.add(dns::Socket::new(&servers, Vec::new())));
        Rc::new(Net {
            stack: RefCell::new(Stack {
                iface,
                sockets,
                pipe,
                dns,
                leaving: Vec::new(),
                next_port: 49152 + (u16::from_be_bytes([seed[0], seed[1]]) % 16000),
            }),
            wake: Notify::new(),
            settings,
        })
    }

    pub fn covers(&self, ip: Ipv4Addr) -> bool {
        covers(&self.settings, ip)
    }

    pub fn has_dns(&self) -> bool {
        self.stack.borrow().dns.is_some()
    }

    /// Hand over packets from the tunnel, collect those for it.
    pub fn exchange(&self, inbound: &mut VecDeque<Vec<u8>>, mut send: impl FnMut(&[u8])) {
        let s = &mut *self.stack.borrow_mut();
        s.pipe.rx.append(inbound);
        let now = Instant::now();
        loop {
            s.iface.poll(now, &mut s.pipe, &mut s.sockets);
            if s.pipe.tx.is_empty() {
                break;
            }
            for p in s.pipe.tx.drain(..) {
                send(&p);
            }
        }
        let sockets = &mut s.sockets;
        s.leaving.retain(|(h, until)| {
            let t = sockets.get_mut::<tcp::Socket>(*h);
            let done = matches!(t.state(), tcp::State::Closed | tcp::State::TimeWait);
            if !done && now < *until {
                return true;
            }
            sockets.remove(*h);
            false
        });
    }

    /// When the stack next needs [`exchange`](Net::exchange) for its timers.
    pub fn next_timer(&self) -> Duration {
        let s = &mut *self.stack.borrow_mut();
        s.iface
            .poll_delay(Instant::now(), &s.sockets)
            .map_or(Duration::from_secs(1), |d| d.into())
    }

    /// Look a name up with the VPN's own name servers.
    pub async fn lookup(self: &Rc<Self>, name: &str) -> Option<Vec<Ipv4Addr>> {
        struct Query<'a>(&'a Net, SocketHandle, Option<dns::QueryHandle>);
        impl Drop for Query<'_> {
            fn drop(&mut self) {
                if let Some(q) = self.2.take() {
                    let s = &mut *self.0.stack.borrow_mut();
                    s.sockets.get_mut::<dns::Socket>(self.1).cancel_query(q);
                }
            }
        }
        let mut query = {
            let s = &mut *self.stack.borrow_mut();
            let h = s.dns?;
            let d = s.sockets.get_mut::<dns::Socket>(h);
            let q = d
                .start_query(s.iface.context(), name, DnsQueryType::A)
                .ok()?;
            Query(self, h, Some(q))
        };
        self.wake.notify_one();
        let answer = poll_fn(|cx| {
            let s = &mut *self.stack.borrow_mut();
            let d = s.sockets.get_mut::<dns::Socket>(query.1);
            let Some(q) = query.2 else {
                return Poll::Ready(None);
            };
            match d.get_query_result(q) {
                Err(dns::GetQueryResultError::Pending) => {
                    d.register_query_waker(q, cx.waker());
                    Poll::Pending
                }
                // The query is gone once it has given its result.
                r => {
                    query.2 = None;
                    Poll::Ready(r.ok())
                }
            }
        });
        let list = tokio::time::timeout(Duration::from_secs(4), answer)
            .await
            .ok()??;
        Some(
            list.iter()
                .map(|a| match a {
                    IpAddress::Ipv4(a) => *a,
                })
                .collect(),
        )
    }

    pub async fn connect(self: &Rc<Self>, ip: Ipv4Addr, port: u16) -> io::Result<Stream> {
        let stream = {
            let s = &mut *self.stack.borrow_mut();
            let mut t = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; RECV_BUFFER]),
                tcp::SocketBuffer::new(vec![0; SEND_BUFFER]),
            );
            t.set_congestion_control(tcp::CongestionControl::Cubic);
            t.set_nagle_enabled(false);
            // Notices a dead server; idle connections are kept open.
            t.set_keep_alive(Some(smoltcp::time::Duration::from_secs(20)));
            t.set_timeout(Some(smoltcp::time::Duration::from_secs(60)));
            let local = s.next_port;
            s.next_port = if local == u16::MAX { 49152 } else { local + 1 };
            t.connect(
                s.iface.context(),
                IpEndpoint::new(IpAddress::Ipv4(ip), port),
                local,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
            Stream {
                net: self.clone(),
                handle: s.sockets.add(t),
            }
        };
        self.wake.notify_one();
        let wait = poll_fn(|cx| -> Poll<io::Result<()>> {
            stream.with(|t| match t.state() {
                tcp::State::SynSent | tcp::State::SynReceived => {
                    t.register_send_waker(cx.waker());
                    Poll::Pending
                }
                tcp::State::Closed => Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into())),
                _ => Poll::Ready(Ok(())),
            })
        });
        tokio::time::timeout(Duration::from_secs(20), wait)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        Ok(stream)
    }

    /// The tunnel is gone: end every connection in it.
    pub fn abort_all(&self) {
        let s = &mut *self.stack.borrow_mut();
        for (_, socket) in s.sockets.iter_mut() {
            if let smoltcp::socket::Socket::Tcp(t) = socket {
                t.abort();
            }
        }
    }
}

fn covers(s: &Settings, ip: Ipv4Addr) -> bool {
    let ip = u32::from(ip);
    s.everything || s.routes.iter().any(|(net, mask)| ip & mask == *net)
}

/// A TCP connection through the tunnel.
pub struct Stream {
    net: Rc<Net>,
    handle: SocketHandle,
}

impl Stream {
    fn with<R>(&self, f: impl FnOnce(&mut tcp::Socket<'static>) -> R) -> R {
        let s = &mut *self.net.stack.borrow_mut();
        f(s.sockets.get_mut::<tcp::Socket>(self.handle))
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let r = self.with(|t| {
            if t.can_recv() {
                let n = t
                    .recv_slice(buf.initialize_unfilled())
                    .map_err(|e| io::Error::other(e.to_string()))?;
                buf.advance(n);
                return Poll::Ready(Ok(n));
            }
            if t.may_recv() {
                t.register_recv_waker(cx.waker());
                return Poll::Pending;
            }
            // Ended by the other side, or broken off.
            match t.recv(|_| (0, ())) {
                Err(tcp::RecvError::InvalidState) if t.state() == tcp::State::Closed => {
                    Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
                }
                _ => Poll::Ready(Ok(0)),
            }
        });
        // Reading makes room, which the sender should hear about.
        if matches!(r, Poll::Ready(Ok(n)) if n > 0) {
            self.net.wake.notify_one();
        }
        r.map_ok(|_| ())
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let r = self.with(|t| {
            if !t.may_send() {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            if !t.can_send() {
                t.register_send_waker(cx.waker());
                return Poll::Pending;
            }
            Poll::Ready(
                t.send_slice(data)
                    .map_err(|e| io::Error::other(e.to_string())),
            )
        });
        if r.is_ready() {
            self.net.wake.notify_one();
        }
        r
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.with(|t| t.close());
        self.net.wake.notify_one();
        Poll::Ready(Ok(()))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let s = &mut *self.net.stack.borrow_mut();
        s.sockets.get_mut::<tcp::Socket>(self.handle).close();
        let until = Instant::now() + smoltcp::time::Duration::from_secs(30);
        s.leaving.push((self.handle, until));
        self.net.wake.notify_one();
    }
}
