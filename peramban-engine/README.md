# peramban-engine

Engine browser eksperimental untuk Peramban Web. HTML, CSS, layout, dan gambar ditulis dari nol dengan Rust. JavaScript dijalankan dengan V8, mesin JavaScript milik Chrome.

## Cara coba

Di Windows, klik tombol **Existing engine** di toolbar lalu pilih **Rust engine**. Default-nya tetap Existing engine (Chromium).

YouTube, Netflix, Gmail, dan website video atau akun lain tetap dibuka dengan Chromium secara otomatis, di tab yang sama. Daftarnya ada di `needs_chromium` (`crates/rc-windows/src/app.rs`). Video atau audio yang formatnya tidak didukung juga memindahkan halamannya ke Chromium saat diklik. Untuk uji coba tanpa perpindahan ini, jalankan dengan `PERAMBAN_RUST_ALL=1`.

Tanpa browser, simpan halaman sebagai gambar:

```
cargo run --release -p peramban-engine --example render -- https://example.com hasil.png
```

## Yang sudah ada

- HTTP/HTTPS, redirect, gzip, proxy SOCKS5 (dipakai untuk VPN)
- HTML dan CSS: block, inline, float, flexbox, grid, table, position, media query, variable
- Gambar PNG, JPEG, GIF, WebP, BMP, ICO, dan SVG sederhana. Gambar besar baru dibuka saat dekat layar
- Video dan audio (MP4, MP3, M4A, WAV, FLAC, dan streaming MSE) lewat Media Foundation bawaan Windows, dengan tombol play, pause, suara, dan geser waktu
- Link, scroll, zoom, find in page, back/forward
- JavaScript: DOM, event, timer, fetch/XHR, module, form, dan klik
- Cookie, disimpan di memori saja dan hilang saat browser ditutup
- Tiap halaman berjalan di process sendiri. Script yang macet lebih dari 12 detik dihentikan, dan kalau process-nya crash halaman dilanjutkan Chromium

## Yang belum ada

- HLS, video ber-DRM, layar penuh, canvas, WebSocket, service worker, iframe, isi shadow DOM, web font, animasi CSS
- `localStorage` hanya bertahan selama halaman terbuka
- Grid dengan nama garis, jadi sebagian website (contohnya The Guardian) masih berantakan
- Sandbox: process halaman terpisah dari browser, tapi masih punya hak akses yang sama dengan user Windows. Jangan dipakai untuk website yang tidak dipercaya
- Linux: switch-nya baru ada di Windows

## Isi

| File | Isi |
| --- | --- |
| `net.rs` | koneksi HTTP |
| `html.rs`, `dom.rs` | membaca HTML |
| `css.rs`, `style.rs` | membaca CSS dan menentukan style |
| `layout.rs` | posisi dan ukuran |
| `scene.rs`, `paint.rs`, `font.rs`, `svg.rs` | menggambar |
| `js.rs`, `dom.js`, `page/api.rs` | V8 dan fungsi yang dilihat script |
| `media.rs`, `page/film.rs` | video dan audio |
| `page/near.rs` | gambar besar di dekat layar saja |
| `jar.rs` | cookie |
| `page.rs` | memuat halaman, menjalankan script, dan bereaksi ke user |
| `wire.rs` | process terpisah untuk tiap halaman |

Library dari luar: `v8` (JavaScript), `rustls` (TLS), `image` (gambar), `ab_glyph` (font), `encoding_rs`, `flate2`, `url`.
