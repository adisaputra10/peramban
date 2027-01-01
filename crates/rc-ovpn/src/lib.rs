//! An OpenVPN client without a network driver.
//!
//! A normal VPN client adds a network adapter, which needs a driver, a service
//! and administrator rights. This one keeps the tunnel inside the process:
//!
//! * [`config`] reads a `.ovpn` profile,
//! * [`session`] speaks the OpenVPN protocol (no sockets, no clock of its own),
//! * [`net`] is a small TCP/IP stack on top of the tunnel,
//! * [`engine`] runs both on one thread and offers them as a SOCKS5 proxy on
//!   127.0.0.1, which the browser uses for all its connections.
//!
//! Only programs that use the proxy go through the VPN, not the whole computer.

pub mod config;
mod crypto;
pub mod engine;
mod net;
pub mod session;

pub use config::Config;
pub use engine::{Engine, Phase, Status};
