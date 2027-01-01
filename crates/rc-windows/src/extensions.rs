//! Chrome extensions: fetching, unpacking and describing them.
//!
//! WebView2 loads an extension from an unpacked folder, so a package is checked
//! and unpacked into `extensions\<id>` first. Nothing here touches the engine;
//! `app.rs` loads the folder after the user has agreed to the permissions.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Upper bound for an unpacked extension, so a hostile archive cannot fill the
/// disk. The largest popular ones are around 100 MB.
const MAX_BYTES: u64 = 400 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Extension {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Pages inside the extension, relative to its root.
    pub popup: Option<String>,
    pub options: Option<String>,
    pub permissions: Vec<String>,
    pub enabled: bool,
    pub dir: PathBuf,
}

/// Where a new extension comes from.
#[derive(Debug, PartialEq)]
pub enum Source {
    Store(String),
    Path(PathBuf),
}

pub fn root() -> PathBuf {
    let d = rc_core::data_dir().join("extensions");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Extension ids are 32 letters from a to p.
pub fn is_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// The id in a Chrome Web Store address.
pub fn store_id(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let path = rest
        .strip_prefix("chromewebstore.google.com/")
        .or_else(|| rest.strip_prefix("chrome.google.com/webstore/"))?;
    path.split(['/', '?', '#'])
        .find(|part| is_id(part))
        .map(str::to_string)
}

pub fn parse_source(input: &str) -> Option<Source> {
    let t = input.trim().trim_matches('"');
    if is_id(t) {
        return Some(Source::Store(t.to_string()));
    }
    if let Some(id) = store_id(t) {
        return Some(Source::Store(id));
    }
    let p = Path::new(t);
    (p.is_absolute() && p.exists()).then(|| Source::Path(p.to_path_buf()))
}

/// Everything installed, sorted by name.
pub fn installed() -> Vec<Extension> {
    let Ok(rd) = std::fs::read_dir(root()) else {
        return Vec::new();
    };
    let mut out: Vec<Extension> = rd
        .flatten()
        .filter(|e| is_id(&e.file_name().to_string_lossy()))
        .filter_map(|e| describe(&e.path()).ok())
        .collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

fn off_marker(id: &str) -> PathBuf {
    root().join(format!("{id}.off"))
}

pub fn set_enabled(id: &str, on: bool) {
    if on {
        let _ = std::fs::remove_file(off_marker(id));
    } else {
        let _ = std::fs::write(off_marker(id), "");
    }
}

pub fn delete(id: &str) {
    let dir = root().join(id);
    // Without its manifest the folder is no extension any more, even if the
    // engine still holds another file open.
    let _ = std::fs::remove_file(dir.join("manifest.json"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(off_marker(id));
}

fn staging() -> PathBuf {
    root().join("staging")
}

pub fn discard_staged() {
    let _ = std::fs::remove_dir_all(staging());
}

/// Move the prepared extension to its final place, replacing an older version.
pub fn commit_staged(id: &str) -> Result<PathBuf, String> {
    let dir = root().join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("the old version is in use: {e}"))?;
    }
    std::fs::rename(staging(), &dir).map_err(|e| format!("could not store it: {e}"))?;
    set_enabled(id, true);
    Ok(dir)
}

/// Fetch and unpack into the staging folder. Slow: runs on its own thread.
pub fn prepare(source: &Source) -> Result<Extension, String> {
    discard_staged();
    let dir = staging();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let r = fill(source, &dir);
    if r.is_err() {
        discard_staged();
    }
    r
}

fn fill(source: &Source, dir: &Path) -> Result<Extension, String> {
    // The public key that gives the extension its official id.
    let mut key = None;
    match source {
        Source::Store(id) => {
            let data = download(id)?;
            let (k, zip) = split_crx(&data).ok_or("the store sent an unreadable package")?;
            if id_of_key(&k) != *id {
                return Err("the package does not belong to this extension".into());
            }
            unzip(zip, dir)?;
            key = Some(k);
        }
        Source::Path(p) if p.is_dir() => copy_tree(p, dir, &mut 0)?,
        Source::Path(p) => {
            let data = std::fs::read(p).map_err(|e| e.to_string())?;
            match split_crx(&data) {
                Some((k, zip)) => {
                    unzip(zip, dir)?;
                    key = Some(k);
                }
                None => unzip(&data, dir)?,
            }
        }
    }
    // Store signatures; Chromium refuses unknown names with an underscore.
    let _ = std::fs::remove_dir_all(dir.join("_metadata"));

    let mut m = read_json(&dir.join("manifest.json"))
        .ok_or("this is not a Chrome extension (no readable manifest.json)")?;
    if m["manifest_version"].as_u64() != Some(3) {
        return Err(
            "this extension uses the old Manifest V2 format, which Chromium no longer runs".into(),
        );
    }
    if key.is_some() || m["key"].as_str().is_none() {
        // No key at all: derive a stable one from where the folder came from.
        let k = key.unwrap_or_else(|| Sha256::digest(format!("{source:?}")).to_vec());
        m["key"] = json!(base64(&k));
        std::fs::write(dir.join("manifest.json"), m.to_string()).map_err(|e| e.to_string())?;
    }
    describe(dir)
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
}

/// Read what the UI needs to know out of an unpacked extension.
fn describe(dir: &Path) -> Result<Extension, String> {
    let m = read_json(&dir.join("manifest.json")).ok_or("unreadable manifest.json")?;
    let id = m["key"]
        .as_str()
        .and_then(unbase64)
        .map(|k| id_of_key(&k))
        .ok_or("the extension has an unreadable key")?;
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    Ok(Extension {
        name: localized(dir, &m, m["name"].as_str().unwrap_or("Extension")),
        version: text(&m["version"]).unwrap_or_default(),
        popup: text(&m["action"]["default_popup"]),
        options: text(&m["options_ui"]["page"]).or_else(|| text(&m["options_page"])),
        permissions: permissions(&m),
        enabled: !off_marker(&id).exists(),
        dir: dir.to_path_buf(),
        id,
    })
}

/// Names may be `__MSG_key__`, looked up in the default language.
fn localized(dir: &Path, m: &Value, raw: &str) -> String {
    let Some(key) = raw
        .strip_prefix("__MSG_")
        .and_then(|r| r.strip_suffix("__"))
    else {
        return raw.to_string();
    };
    let locale = m["default_locale"].as_str().unwrap_or("en");
    ["en", locale]
        .iter()
        .filter_map(|l| read_json(&dir.join("_locales").join(l).join("messages.json")))
        .find_map(|msgs| {
            let (_, v) = msgs
                .as_object()?
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))?;
            v["message"].as_str().map(str::to_string)
        })
        .unwrap_or_else(|| key.to_string())
}

/// What the extension may do, in words, for the question before installing.
fn permissions(m: &Value) -> Vec<String> {
    let list = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str()).map(str::to_string))
            .into_iter()
            .flatten()
            .collect()
    };
    let mut hosts = list(&m["host_permissions"]);
    for cs in m["content_scripts"].as_array().into_iter().flatten() {
        hosts.extend(list(&cs["matches"]));
    }
    let mut out = Vec::new();
    let host = |p: &String| -> String {
        let rest = p.split_once("://").map_or(p.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or("").to_string()
    };
    if hosts.iter().any(|p| p == "<all_urls>" || host(p) == "*") {
        out.push("Read and change all your data on all websites".to_string());
    } else if !hosts.is_empty() {
        let mut names: Vec<String> = hosts.iter().map(host).collect();
        names.sort();
        names.dedup();
        let more = names.len().saturating_sub(5);
        names.truncate(5);
        let tail = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        out.push(format!(
            "Read and change your data on {}{tail}",
            names.join(", ")
        ));
    }
    for p in list(&m["permissions"]) {
        let text = match p.as_str() {
            "tabs" | "webNavigation" => "See the addresses of the pages you open",
            "history" => "Read and change your browsing history",
            "bookmarks" => "Read and change your bookmarks",
            "cookies" => "Read and change cookies",
            "downloads" => "Manage your downloads",
            "clipboardRead" => "Read what you copy and paste",
            "geolocation" => "Know your location",
            "nativeMessaging" => "Talk to other programs on this computer",
            "proxy" => "Change how you connect to the internet",
            "privacy" => "Change privacy settings",
            "management" => "Manage your other extensions",
            "debugger" => "Full control over pages through the debugger",
            "desktopCapture" | "tabCapture" => "Capture your screen or tabs",
            "declarativeNetRequest" | "declarativeNetRequestWithHostAccess" => {
                "Block content on pages"
            }
            _ => continue,
        };
        if !out.iter().any(|o| o == text) {
            out.push(text.to_string());
        }
    }
    out
}

// ------------------------------------------------------------------- packages

/// Download the package the Chrome Web Store serves for `id`.
fn download(id: &str) -> Result<Vec<u8>, String> {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::Urlmon::URLDownloadToFileW;
    let version = crate::webview::runtime_version().unwrap_or_default();
    let version = version.split(' ').next().unwrap_or("");
    let url = format!(
        "https://clients2.google.com/service/update2/crx?response=redirect\
         &acceptformat=crx3&prodversion={version}&x=id%3D{id}%26installsource%3Dondemand%26uc"
    );
    let file = root().join("download.crx");
    let _ = std::fs::remove_file(&file);
    let ok = unsafe {
        URLDownloadToFileW(
            None,
            &HSTRING::from(url),
            &HSTRING::from(file.as_os_str()),
            0,
            None,
        )
    };
    let data = std::fs::read(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    match ok {
        Ok(()) if !data.is_empty() => Ok(data),
        Ok(()) => Err("the Chrome Web Store has no version of it for this browser".into()),
        Err(e) => Err(format!("the download failed: {}", e.message())),
    }
}

/// Split a CRX3 file into the public key of its id and the zip archive.
fn split_crx(data: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let word = |at: usize| -> Option<usize> {
        let b = data.get(at..at + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    if data.get(..4)? != b"Cr24" || word(4)? != 3 {
        return None;
    }
    let end = 12usize.checked_add(word(8)?)?;
    let header = data.get(12..end)?;
    let signed = fields(header).find(|(n, _)| *n == 10000)?.1;
    let id = fields(signed).find(|(n, _)| *n == 1)?.1;
    // Several proofs: the developer's key, whose hash is the id, and Google's.
    let key = fields(header)
        .filter(|(n, _)| *n == 2 || *n == 3)
        .filter_map(|(_, proof)| fields(proof).find(|(n, _)| *n == 1))
        .map(|(_, key)| key)
        .find(|key| Sha256::digest(key)[..16] == *id)?;
    Some((key.to_vec(), &data[end..]))
}

/// The length-delimited fields of a protobuf message, which is all CRX uses.
fn fields(mut b: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    std::iter::from_fn(move || {
        let tag = varint(&mut b)?;
        if tag & 7 != 2 {
            return None;
        }
        let len = usize::try_from(varint(&mut b)?).ok()?;
        let value = b.get(..len)?;
        b = &b[len..];
        Some((tag >> 3, value))
    })
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// The first 16 bytes of the key's SHA-256, written with the letters a to p.
fn id_of_key(key: &[u8]) -> String {
    Sha256::digest(key)[..16]
        .iter()
        .flat_map(|b| [b >> 4, b & 15])
        .map(|n| (b'a' + n) as char)
        .collect()
}

fn unzip(data: &[u8], dir: &Path) -> Result<(), String> {
    let bad = |e: zip::result::ZipError| format!("the package is damaged: {e}");
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(bad)?;
    let mut left = MAX_BYTES;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(bad)?;
        // `None` for names that would escape the folder.
        let Some(name) = f.enclosed_name() else {
            return Err("the package contains an unsafe file name".into());
        };
        let to = dir.join(name);
        if f.is_dir() {
            std::fs::create_dir_all(&to).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = std::fs::File::create(&to).map_err(|e| e.to_string())?;
        // Counted while writing: the sizes in the archive may lie.
        let n = std::io::copy(&mut (&mut f).take(left + 1), &mut out).map_err(|e| e.to_string())?;
        left = left.checked_sub(n).ok_or("the extension is too large")?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, total: &mut u64) -> Result<(), String> {
    for e in std::fs::read_dir(from)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let Ok(kind) = e.file_type() else { continue };
        let dest = to.join(e.file_name());
        if kind.is_dir() {
            std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            copy_tree(&e.path(), &dest, total)?;
        } else if kind.is_file() {
            *total += e.metadata().map_or(0, |m| m.len());
            if *total > MAX_BYTES {
                return Err("the extension is too large".into());
            }
            std::fs::copy(e.path(), &dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// --------------------------------------------------------------------- base64

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .chain([0, 0].iter())
            .take(3)
            .fold(0u32, |n, b| n << 8 | u32::from(*b));
        for i in 0..4 {
            out.push(if i <= c.len() {
                B64[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for b in s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=') {
        acc = acc << 6 | B64.iter().position(|x| *x == b)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "nngceckbapebfimnlniiiahkandclblb";

    #[test]
    fn finds_the_id_in_store_links() {
        for url in [
            format!("https://chromewebstore.google.com/detail/bitwarden/{ID}?hl=id"),
            format!("https://chromewebstore.google.com/detail/{ID}"),
            format!("https://chrome.google.com/webstore/detail/x/{ID}"),
        ] {
            assert_eq!(store_id(&url).as_deref(), Some(ID), "{url}");
        }
        assert_eq!(store_id(&format!("https://evil.test/detail/x/{ID}")), None);
        assert_eq!(parse_source(ID), Some(Source::Store(ID.into())));
        assert_eq!(parse_source("hello"), None);
    }

    #[test]
    fn base64_round_trips() {
        for s in [&b""[..], b"a", b"ab", b"abc", b"abcd"] {
            assert_eq!(unbase64(&base64(s)).unwrap(), s);
        }
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(unbase64("*"), None);
    }

    fn field(n: u64, v: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for mut x in [n << 3 | 2, v.len() as u64] {
            while x > 127 {
                out.push(x as u8 | 128);
                x >>= 7;
            }
            out.push(x as u8);
        }
        out.extend_from_slice(v);
        out
    }

    #[test]
    fn crx_yields_the_key_that_matches_its_id() {
        let (mine, other) = (vec![7u8; 200], vec![9u8; 200]);
        let mut h = field(2, &field(1, &other));
        h.extend(field(2, &field(1, &mine)));
        h.extend(field(10000, &field(1, &Sha256::digest(&mine)[..16])));
        let mut crx = b"Cr24\x03\0\0\0".to_vec();
        crx.extend((h.len() as u32).to_le_bytes());
        crx.extend(&h);
        crx.extend(b"PK");
        assert_eq!(split_crx(&crx), Some((mine, &b"PK"[..])));
        for cut in 0..crx.len() - 2 {
            assert_eq!(split_crx(&crx[..cut]), None, "cut at {cut}");
        }
    }

    #[test]
    fn permissions_are_described_in_words() {
        let all = json!({"content_scripts":[{"matches":["*://*/*"]}],"permissions":["storage","tabs","cookies"]});
        assert_eq!(
            permissions(&all),
            [
                "Read and change all your data on all websites",
                "See the addresses of the pages you open",
                "Read and change cookies"
            ]
        );
        let one = json!({"host_permissions":["https://web.whatsapp.com/*"]});
        assert_eq!(
            permissions(&one),
            ["Read and change your data on web.whatsapp.com"]
        );
    }

    #[test]
    fn unsafe_names_are_refused() {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file("../evil.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"x").unwrap();
        let data = w.finish().unwrap().into_inner();
        let dir = std::env::temp_dir().join(format!("pw-zip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(unzip(&data, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
