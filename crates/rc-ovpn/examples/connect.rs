//! Connect with a profile and leave the proxy open:
//! `cargo run -p rc-ovpn --example connect -- profile.ovpn [code]`

use std::sync::Arc;
use std::time::Duration;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let text = std::fs::read_to_string(&a[1]).expect("profile");
    let cfg = match rc_ovpn::Config::parse(&text) {
        Ok(c) => c,
        Err(e) => return println!("profile: {e}"),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let e = rc_ovpn::Engine::start(
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Box::new(|_| true),
    )
    .expect("engine");
    println!("port {}", e.port());
    e.connect("1", cfg, "", a.get(2).map_or("", String::as_str));
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            let s = e.status();
            println!("{:?} {:?} {:?}", s.phase, s.address, s.error);
        }
    });
    // Ends with its input, so a test cannot leave it behind.
    let mut line = String::new();
    while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {}
    std::thread::sleep(Duration::from_millis(10));
}
