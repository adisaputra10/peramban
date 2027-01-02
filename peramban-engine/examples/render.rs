//! Opens a page, does what it is told and draws it into a PNG:
//! `cargo run --example render -- <url> <file> [width] [scale] [height] [steps]...`
//!
//! Steps: `wait:<ms>`, `click:<x>,<y>`, `scroll:<y>`, `text:<text>`, `key:<name>`,
//! `js:<script>`.
use peramban_engine::{jar::Jar, page, paint, scene::Scene};
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let num = |i: usize, or: f32| a.get(i).and_then(|v| v.parse().ok()).unwrap_or(or);
    let (width, scale) = (num(3, 1280.0), num(4, 1.0));
    let view = page::View {
        width,
        height: 800.0,
        dark: false,
    };
    let o = page::Options {
        proxy: None,
        agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36".into(),
        block: Box::new(|_, _| false),
        cookies: Arc::new(Jar::default()),
        lazy: false,
    };
    let (tx, rx) = mpsc::channel();
    let (done_tx, done) = mpsc::channel();
    let last: Arc<Mutex<Option<Arc<Scene>>>> = Arc::default();
    let films: Arc<Mutex<HashMap<u64, paint::Film>>> = Arc::default();
    let f = films.clone();
    let (start, l) = (Instant::now(), last.clone());
    let tell = move |e| {
        let ms = start.elapsed().as_millis();
        match e {
            page::Event::Scene(s, all) => {
                println!(
                    "{ms:>6} ms  {} things, {}x{} {}",
                    s.draws.len(),
                    s.width,
                    s.height,
                    s.title
                );
                *l.lock().unwrap() = Some(s);
                if all {
                    let _ = done_tx.send(());
                }
            }
            page::Event::Address(u) => println!("address {u}"),
            page::Event::Other(u) => println!("not a page: {u}"),
            page::Event::Failed(u, e) => println!("failed: {u}: {e}"),
            page::Event::Go(s, new) => println!("go {s:?} new tab: {new}"),
            page::Event::Scroll(_, y) => println!("scroll to {y}"),
            page::Event::Choose(_, _, _, l, _) => println!("choose from {l:?}"),
            page::Event::Typing(on) => println!("typing {on}"),
            page::Event::History(n) => println!("history {n}"),
            page::Event::Copy(t) => println!("copy {t}"),
            page::Event::Frame(n, p) => {
                peramban_engine::media::shown(n);
                let mut f = f.lock().unwrap();
                let f = f.entry(n).or_default();
                if f.frame.is_none() {
                    println!("{ms:>6} ms  first frame of {n}, {:?}", p.size);
                }
                f.frame = Some(p);
            }
            page::Event::Picture(..) => {}
            page::Event::Bar(n, b) => f.lock().unwrap().entry(n).or_default().bar = b,
            page::Event::Sound(on) => println!("{ms:>6} ms  sound {on}"),
            page::Event::Better => println!("needs the other engine"),
        }
    };
    let from = page::Start {
        url: a[1].clone(),
        ..Default::default()
    };
    let keep = tx.clone();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            page::run(
                &from,
                view,
                Arc::new(o),
                Arc::default(),
                &tx,
                &rx,
                Arc::new(tell),
            )
        })
        .unwrap();
    println!(
        "all loaded: {}",
        done.recv_timeout(Duration::from_secs(20)).is_ok()
    );
    for s in a.iter().skip(6) {
        let (what, v) = s.split_once(':').unwrap_or((s, ""));
        let send = |m| keep.send(m).unwrap();
        match what {
            "click" => {
                let (x, y) = v.split_once(',').unwrap();
                let (x, y) = (x.parse().unwrap(), y.parse().unwrap());
                for w in ["move", "down", "up"] {
                    send(page::Msg::Mouse(w, x, y, 0, 0));
                }
            }
            "scroll" => send(page::Msg::Scroll(0.0, v.parse().unwrap())),
            "text" => send(page::Msg::Text(v.into())),
            "key" => send(page::Msg::Key(true, v.into(), 0)),
            "js" => send(page::Msg::Eval(v.into())),
            _ => std::thread::sleep(Duration::from_millis(v.parse().unwrap_or(500))),
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    let Some(s) = last.lock().unwrap().take() else {
        std::process::exit(1)
    };
    let h = (s.height.min(num(5, 2000.0)) * scale) as usize;
    let w = (width * scale) as usize;
    let mut pixels = vec![0u32; w * h];
    let start = Instant::now();
    let mut t = paint::Target {
        pixels: &mut pixels,
        w,
        h,
    };
    let mut painter = paint::Painter::default();
    painter.films = std::mem::take(&mut films.lock().unwrap());
    painter.paint(&s, &mut t, (0.0, 0.0), scale);
    println!("painted in {} ms", start.elapsed().as_millis());
    let rgb: Vec<u8> = pixels
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
        .collect();
    image::save_buffer(&a[2], &rgb, w as u32, h as u32, image::ColorType::Rgb8).unwrap();
    std::process::exit(0);
}
