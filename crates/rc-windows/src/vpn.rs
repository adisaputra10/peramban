//! VPN profiles and the built-in OpenVPN client.
//!
//! The client ([`rc_ovpn`]) runs inside the browser and is offered to WebView2
//! as a proxy on 127.0.0.1, so it needs no driver and no administrator rights.
//! Only this browser uses the VPN. The proxy is set when the engine starts and
//! connects directly while the VPN is off; people without a profile do not get
//! it at all.

use std::cell::RefCell;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rc_ovpn::{Config, Engine, Phase};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL, HWND, LPARAM, WPARAM};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// A profile file is a few kilobytes of text.
const MAX_FILE: u64 = 3_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Profile {
    id: String,
    name: String,
    /// What the server asks for besides the certificate.
    asks_user: bool,
    asks_password: bool,
}

pub struct Vpn {
    hwnd: isize,
    /// Message the window gets when the connection changes.
    message: u32,
    profiles: Vec<Profile>,
    engine: Option<Engine>,
}

fn dir() -> PathBuf {
    rc_core::data_dir().join("vpn")
}

impl Vpn {
    pub fn load(hwnd: HWND, message: u32) -> Vpn {
        let profiles = std::fs::read_to_string(dir().join("profiles.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut v = Vpn {
            hwnd: hwnd.0 as isize,
            message,
            profiles,
            engine: None,
        };
        if !v.profiles.is_empty() {
            v.start_engine();
        }
        v
    }

    /// The proxy the browser has to use, once there is a profile.
    pub fn port(&self) -> Option<u16> {
        self.engine.as_ref().map(Engine::port)
    }

    fn start_engine(&mut self) {
        let (hwnd, message) = (self.hwnd, self.message);
        let changed = Arc::new(move || unsafe {
            let hwnd = HWND(hwnd as *mut core::ffi::c_void);
            let _ = PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0));
        });
        let known = RefCell::new(HashSet::new());
        let allowed = Box::new(move |from: SocketAddr| is_ours(from, &known));
        self.engine = Engine::start(changed, allowed).ok();
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string(&self.profiles).map_err(|e| e.to_string())?;
        std::fs::write(dir().join("profiles.json"), text)
            .map_err(|e| format!("could not save the profile: {e}"))
    }

    /// Add the profiles in a file. Says whether the browser engine has to
    /// restart to use the VPN, which only the very first profile needs.
    pub fn add(&mut self, path: &str) -> Result<bool, String> {
        let path = Path::new(path.trim().trim_matches('"'));
        if !path.is_absolute() {
            return Err("Choose an .ovpn or .tar file from this computer".into());
        }
        let size = std::fs::metadata(path)
            .map_err(|e| format!("Could not open the file: {e}"))?
            .len();
        if size > MAX_FILE {
            return Err("This file is too large to be a VPN profile".into());
        }
        let data = std::fs::read(path).map_err(|e| format!("Could not read the file: {e}"))?;
        let stem = |p: &Path| {
            p.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let found = if data.get(257..262) == Some(b"ustar") {
            tar_files(&data)
                .into_iter()
                .map(|(n, d)| (stem(Path::new(&n)), d))
                .collect()
        } else {
            vec![(stem(path), data)]
        };
        if found.is_empty() {
            return Err("There is no .ovpn profile in this file".into());
        }
        std::fs::create_dir_all(dir()).map_err(|e| format!("Could not save the profile: {e}"))?;
        for (name, data) in found {
            let text = String::from_utf8_lossy(&data);
            let cfg = Config::parse(&text).map_err(|e| format!("{name}: {e}"))?;
            // The same file again replaces the old one.
            let id = self
                .profiles
                .iter()
                .find(|p| p.name == name)
                .map_or_else(new_id, |p| p.id.clone());
            // It holds the user's private key.
            let secret = protect(&data).ok_or("Windows could not encrypt the profile")?;
            std::fs::write(file(&id), secret)
                .map_err(|e| format!("Could not save the profile: {e}"))?;
            self.profiles.retain(|p| p.id != id);
            self.profiles.push(Profile {
                id,
                name,
                asks_user: cfg.needs_password && !cfg.is_pritunl(),
                asks_password: cfg.needs_password,
            });
        }
        self.save()?;
        if self.engine.is_some() {
            return Ok(false);
        }
        self.start_engine();
        if self.engine.is_none() {
            return Err("The VPN could not be started".into());
        }
        Ok(true)
    }

    pub fn start(&self, id: &str, user: &str, password: &str) -> Result<(), String> {
        let p = self.profiles.iter().find(|p| p.id == id);
        let (Some(p), Some(engine)) = (p, &self.engine) else {
            return Err("This profile does not exist any more".into());
        };
        let text = std::fs::read(file(&p.id))
            .ok()
            .and_then(|d| unprotect(&d))
            .ok_or("The saved profile cannot be read. Remove it and add the file again")?;
        let cfg = Config::parse(&String::from_utf8_lossy(&text))?;
        engine.connect(id, cfg, user.trim(), password.trim());
        Ok(())
    }

    pub fn stop(&self) {
        if let Some(e) = &self.engine {
            e.disconnect();
        }
    }

    pub fn is_on(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|e| e.status().phase != Phase::Off)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        if !self.profiles.iter().any(|p| p.id == id) {
            return Ok(());
        }
        if self.engine.as_ref().is_some_and(|e| e.status().id == id) {
            self.stop();
        }
        self.profiles.retain(|p| p.id != id);
        std::fs::remove_file(file(id)).map_err(|e| format!("Could not delete the profile: {e}"))?;
        self.save()
    }

    /// The state for the panel.
    pub fn snapshot(&self) -> Value {
        let s = self.engine.as_ref().map(Engine::status).unwrap_or_default();
        let list: Vec<Value> = self
            .profiles
            .iter()
            .map(|p| {
                let mine = s.id == p.id;
                json!({
                    "id": p.id, "name": p.name, "user": p.asks_user, "password": p.asks_password,
                    "phase": match s.phase {
                        Phase::Connected if mine => "on",
                        Phase::Connecting if mine => "connecting",
                        _ => "off",
                    },
                    "address": s.address.filter(|_| mine).map(|a| a.to_string()),
                    "error": s.error.as_ref().filter(|_| mine),
                })
            })
            .collect();
        json!(list)
    }
}

fn file(id: &str) -> PathBuf {
    dir().join(format!("{id}.dat"))
}

fn new_id() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{t:x}")
}

/// The profiles in an uncompressed tar archive, as Pritunl hands them out.
fn tar_files(mut d: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    while let Some((head, rest)) = d.split_at_checked(512) {
        let text = |r: std::ops::Range<usize>| {
            let f = &head[r];
            let end = f.iter().position(|b| *b == 0).unwrap_or(f.len());
            String::from_utf8_lossy(&f[..end]).trim().to_string()
        };
        let name = text(0..100);
        let Ok(size) = usize::from_str_radix(&text(124..136), 8) else {
            break;
        };
        let Some(body) = rest.get(..size) else {
            break;
        };
        let lower = name.to_ascii_lowercase();
        if matches!(head[156], 0 | b'0') && (lower.ends_with(".ovpn") || lower.ends_with(".conf")) {
            out.push((name, body.to_vec()));
        }
        d = rest.get(size.next_multiple_of(512)..).unwrap_or(&[]);
    }
    out
}

/// Encrypt for the current Windows user.
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, |i, o| unsafe {
        CryptProtectData(i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o)
    })
}

pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, |i, o| unsafe {
        CryptUnprotectData(i, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, o)
    })
}

fn crypt(
    data: &[u8],
    f: impl Fn(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> windows::core::Result<()>,
) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    f(&input, &mut out).ok()?;
    // Windows allocated the answer and leaves freeing it to us.
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut core::ffi::c_void)));
        Some(v)
    }
}

/// Only our own web engine may use the proxy: other programs, and other people
/// signed in on this computer, must not get into the VPN through it.
fn is_ours(from: SocketAddr, known: &RefCell<HashSet<u32>>) -> bool {
    let Some(pid) = owner(from) else {
        return false;
    };
    known.borrow().contains(&pid) || {
        let ours = descends_from_us(pid);
        if ours {
            known.borrow_mut().insert(pid);
        }
        ours
    }
}

/// The process that opened a local connection.
fn owner(from: SocketAddr) -> Option<u32> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows::Win32::Networking::WinSock::AF_INET;
    let SocketAddr::V4(from) = from else {
        return None;
    };
    let mut size = 64 * 1024u32;
    for _ in 0..4 {
        // Room for connections that open between the two calls.
        size += 4096;
        let mut buf = vec![0u32; size as usize / 4];
        let r = unsafe {
            GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match r {
            0 => {
                const ROW: usize = std::mem::size_of::<MIB_TCPROW_OWNER_PID>() / 4;
                let count = buf[0] as usize;
                // Addresses are in network order, ports too in the low half.
                let ip = u32::from_ne_bytes(from.ip().octets());
                let port = from.port().to_be() as u32;
                return buf[1..]
                    .as_chunks::<ROW>()
                    .0
                    .iter()
                    .take(count)
                    // state, local address, local port, remote address, remote port, pid
                    .find(|r| r[1] == ip && r[2] & 0xffff == port)
                    .map(|r| r[5]);
            }
            // ERROR_INSUFFICIENT_BUFFER: `size` now says how much is needed.
            122 => continue,
            _ => return None,
        }
    }
    None
}

fn descends_from_us(mut pid: u32) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut parents = std::collections::HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            parents.insert(e.th32ProcessID, e.th32ParentProcessID);
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let us = std::process::id();
    for _ in 0..8 {
        if pid == us {
            return true;
        }
        match parents.get(&pid) {
            Some(p) if *p != pid => pid = *p,
            _ => return false,
        }
    }
    false
}

/// Let the user pick a file of one kind, like `*.ovpn;*.tar`. `None` when they cancel.
/// Blocks until then: call it from its own thread.
pub fn choose_file(
    owner: HWND,
    title: &HSTRING,
    kind: &HSTRING,
    files: &HSTRING,
) -> Option<String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH,
    };
    let pick = || -> windows::core::Result<String> {
        unsafe {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetTitle(title)?;
            d.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: PCWSTR(kind.as_ptr()),
                pszSpec: PCWSTR(files.as_ptr()),
            }])?;
            d.SetOptions(d.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
            d.Show(Some(owner))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            Ok(path)
        }
    };
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return None;
        }
        let path = pick().ok().filter(|p| !p.is_empty());
        CoUninitialize();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            let mut head = [0u8; 512];
            head[..name.len()].copy_from_slice(name.as_bytes());
            head[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            head[156] = b'0';
            head[257..262].copy_from_slice(b"ustar");
            out.extend_from_slice(&head);
            out.extend_from_slice(data);
            out.resize(out.len().next_multiple_of(512), 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    #[test]
    fn finds_profiles_in_a_tar() {
        let big = [7u8; 700];
        let t = tar(&[
            ("a b.ovpn", &big),
            ("readme.txt", b"no"),
            ("x/c.OVPN", b"c"),
        ]);
        let f = tar_files(&t);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].0.as_str(), f[0].1.as_slice()), ("a b.ovpn", &big[..]));
        assert_eq!(f[1].1, b"c");
        // Cut off or senseless files end the search, nothing worse.
        for n in [0, 5, 300, 512, 900] {
            assert!(tar_files(&t[..n]).is_empty());
        }
    }

    #[test]
    fn saved_profiles_are_encrypted() {
        let secret = protect(b"private key").unwrap();
        assert!(!secret.windows(7).any(|w| w == b"private"));
        assert_eq!(unprotect(&secret).unwrap(), b"private key");
        assert!(unprotect(b"nonsense").is_none());
    }

    #[test]
    fn knows_its_own_connections() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (_s, from) = l.accept().unwrap();
        assert_eq!(from, c.local_addr().unwrap());
        assert_eq!(owner(from), Some(std::process::id()));
        assert!(is_ours(from, &RefCell::default()));
        // The system process is nobody's child.
        assert!(!descends_from_us(4));
    }
}
