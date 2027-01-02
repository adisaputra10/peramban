//! The password manager: an encrypted list of logins and the link to pages.
//!
//! The list is one file that only the signed-in Windows user can decrypt. Pages
//! are watched by `assets/passwords.js` in an isolated world, which page scripts
//! cannot reach. A login goes only to the exact origin it was saved for, and
//! only after the user clicked a login field or picked the login in our own UI.

use std::path::PathBuf;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{h, w, HSTRING};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};

use crate::vpn;

const SCRIPT: &str = include_str!("../assets/passwords.js");

#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    /// Only for this run of the browser.
    #[serde(skip)]
    pub id: u64,
    /// `https://example.com`, with the port unless it is the usual one.
    pub origin: String,
    pub user: String,
    pub pass: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    logins: Vec<Login>,
    /// Origins the user never wants to be asked about.
    never: Vec<String>,
}

pub struct Vault {
    path: PathBuf,
    data: Stored,
    next_id: u64,
    /// There is a file, but it cannot be decrypted. It is set aside, not
    /// overwritten, when something new is saved.
    unreadable: bool,
}

/// What saving a login would do.
#[derive(Debug, PartialEq)]
pub enum Offer {
    Nothing,
    Add,
    /// Replace the password of this user.
    Update(String),
}

impl Vault {
    pub fn load() -> Vault {
        Self::open(rc_core::data_dir().join("passwords.dat"))
    }

    fn open(path: PathBuf) -> Vault {
        let read = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Stored::default()),
            Err(_) => None,
            Ok(d) => vpn::unprotect(&d).and_then(|d| serde_json::from_slice(&d).ok()),
        };
        let mut v = Vault {
            path,
            unreadable: read.is_none(),
            data: read.unwrap_or_default(),
            next_id: 1,
        };
        for l in &mut v.data.logins {
            l.id = v.next_id;
            v.next_id += 1;
        }
        v
    }

    fn save(&mut self) -> Result<(), String> {
        let err = |e: std::io::Error| format!("The password could not be saved: {e}");
        if self.unreadable {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let aside = self
                .path
                .with_file_name(format!("passwords-unreadable-{t}.dat"));
            std::fs::rename(&self.path, aside).map_err(err)?;
            self.unreadable = false;
        }
        let text = serde_json::to_vec(&self.data).map_err(|e| e.to_string())?;
        let secret = vpn::protect(&text).ok_or("Windows could not encrypt the password")?;
        rc_core::store::write_atomic(&self.path, &secret).map_err(err)
    }

    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    pub fn for_origin(&self, origin: &str) -> Vec<&Login> {
        let all = self.data.logins.iter();
        all.filter(|l| l.origin == origin).collect()
    }

    pub fn get(&self, id: u64) -> Option<&Login> {
        self.data.logins.iter().find(|l| l.id == id)
    }

    pub fn offer(&self, origin: &str, user: &str, pass: &str) -> Offer {
        if self.data.never.iter().any(|o| o == origin) {
            return Offer::Nothing;
        }
        let known = self.for_origin(origin);
        // Forms that change a password often do not name the user.
        let same = match (user, known.as_slice()) {
            ("", [only]) => Some(*only),
            ("", many) => many.iter().copied().find(|l| l.pass == pass),
            _ => known.iter().copied().find(|l| l.user == user),
        };
        match same {
            Some(l) if l.pass == pass => Offer::Nothing,
            Some(l) => Offer::Update(l.user.clone()),
            None => Offer::Add,
        }
    }

    fn put(&mut self, origin: &str, user: &str, pass: &str) {
        let known = &mut self.data.logins;
        match known
            .iter_mut()
            .find(|l| l.origin == origin && l.user == user)
        {
            Some(l) => l.pass = pass.into(),
            None => {
                known.push(Login {
                    id: self.next_id,
                    origin: origin.into(),
                    user: user.into(),
                    pass: pass.into(),
                });
                self.next_id += 1;
            }
        }
    }

    pub fn set(&mut self, origin: &str, user: &str, pass: &str) -> Result<(), String> {
        self.put(origin, user, pass);
        self.data.never.retain(|o| o != origin);
        self.save()
    }

    pub fn never(&mut self, origin: &str) -> Result<(), String> {
        if !self.data.never.iter().any(|o| o == origin) {
            self.data.never.push(origin.into());
        }
        self.save()
    }

    /// Ask about this site again.
    pub fn ask_again(&mut self, origin: &str) -> Result<(), String> {
        self.data.never.retain(|o| o != origin);
        self.save()
    }

    pub fn remove(&mut self, id: u64) -> Result<(), String> {
        self.data.logins.retain(|l| l.id != id);
        self.save()
    }

    /// Add the logins of an exported file. Logins that are already here stay as
    /// they are. Answers how many were added and how many were known.
    pub fn import(&mut self, text: &str) -> Result<(usize, usize), String> {
        let found = read_export(text)?;
        let (mut added, mut known) = (0, 0);
        for (origin, user, pass) in found {
            if self.for_origin(&origin).iter().any(|l| l.user == user) {
                known += 1;
            } else {
                self.put(&origin, &user, &pass);
                added += 1;
            }
        }
        if added > 0 {
            self.save()?;
        }
        Ok((added, known))
    }

    /// For the panel. Passwords are never part of it.
    pub fn list(&self) -> Value {
        let mut all: Vec<&Login> = self.data.logins.iter().collect();
        all.sort_by_key(|l| (site(&l.origin).to_string(), l.user.to_lowercase()));
        json!({
            "logins": all.iter().map(|l| json!({
                "id": l.id, "site": site(&l.origin), "user": l.user,
            })).collect::<Vec<_>>(),
            "never": self.data.never,
        })
    }
}

/// How a site is shown: `https` goes without saying, `http` does not.
pub fn site(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

/// The origin of a web address, written the way `location.origin` does.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let usual = match scheme.as_str() {
        "https" => ":443",
        "http" => ":80",
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    let host = host.strip_suffix(usual).unwrap_or(&host);
    if host.is_empty() || host.starts_with(':') || host.contains(char::is_whitespace) {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// The origin for a site the user typed, with or without `https://`.
pub fn typed_origin(text: &str) -> Option<String> {
    let text = text.trim();
    if text.contains("://") {
        origin_of(text)
    } else {
        origin_of(&format!("https://{text}"))
    }
}

/// Origin, user and password of every web login in a CSV export of Chrome,
/// Edge, Firefox or Bitwarden.
fn read_export(text: &str) -> Result<Vec<(String, String, String)>, String> {
    let mut rows = csv(text.trim_start_matches('\u{feff}')).into_iter();
    let head = rows.next().unwrap_or_default();
    let column = |names: &[&str]| {
        head.iter()
            .position(|c| names.contains(&c.trim().to_ascii_lowercase().as_str()))
    };
    let (Some(url), Some(user), Some(pass)) = (
        column(&["url", "login_uri"]),
        column(&["username", "login_username"]),
        column(&["password", "login_password"]),
    ) else {
        return Err("This is not a password file. Export your passwords as CSV first".into());
    };
    Ok(rows
        .filter_map(|r| {
            let pass = r.get(pass).filter(|p| !p.is_empty())?;
            Some((origin_of(r.get(url)?)?, r.get(user)?.clone(), pass.clone()))
        })
        .collect())
}

fn csv(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut cell)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

// ---------------------------------------------------------------------- pages

/// What the script in a page reports.
#[derive(Deserialize)]
pub struct Report {
    /// `page`, `name`, `want`, `try` or `gone`.
    pub t: String,
    /// Tells one document from the next.
    pub doc: String,
    pub origin: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub pass: String,
    /// The page has a password field.
    #[serde(default)]
    pub form: bool,
}

/// Watch the page a tab is showing until it is replaced. Called more than once
/// for a page, the latest call gets the reports.
pub fn watch(wv: &ICoreWebView2, on_report: impl Fn(Report, i64) + 'static) {
    let on_report = Rc::new(on_report);
    let tab = wv.clone();
    call(wv, "Page.getFrameTree", &json!({}), move |r| {
        let frame = &r["frameTree"]["frame"]["id"];
        let (wv, on_report) = (tab.clone(), on_report.clone());
        // Answers with the same world when the page already has it.
        call(
            &tab,
            "Page.createIsolatedWorld",
            &json!({ "frameId": frame, "worldName": "Passwords" }),
            move |r| {
                if let Some(context) = r["executionContextId"].as_i64() {
                    listen(&wv, context, SCRIPT, on_report.clone());
                }
            },
        );
    });
}

/// Wait for reports, over and over. Ends with the page: the engine then answers
/// with an error.
fn listen(
    wv: &ICoreWebView2,
    context: i64,
    first: &str,
    on_report: Rc<impl Fn(Report, i64) + 'static>,
) {
    let tab = wv.clone();
    call(
        wv,
        "Runtime.evaluate",
        &json!({
            "expression": format!("{first}\nglobalThis.rcNext?.()"),
            "contextId": context, "awaitPromise": true, "returnByValue": true,
        }),
        move |r| {
            let reports = r["result"]["value"].as_str();
            let reports = reports.and_then(|t| serde_json::from_str::<Vec<Report>>(t).ok());
            let Some(reports) = reports else { return };
            listen(&tab, context, "", on_report.clone());
            for r in reports {
                on_report(r, context);
            }
        },
    );
}

/// Put a login into the page whose script reported from `context`. The page is
/// checked once more there, as it may have been replaced meanwhile.
pub fn fill(wv: &ICoreWebView2, context: i64, l: &Login, done: impl Fn(bool) + 'static) {
    let expression = format!(
        "location.origin==={}&&typeof rcFill==='function'&&rcFill({},{})",
        json!(l.origin),
        json!(l.user),
        json!(l.pass)
    );
    call(
        wv,
        "Runtime.evaluate",
        &json!({ "expression": expression, "contextId": context, "returnByValue": true }),
        move |r| done(r["result"]["value"] == true),
    );
}

pub fn call(wv: &ICoreWebView2, method: &str, params: &Value, done: impl Fn(Value) + 'static) {
    let h = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_hr, r: String| {
        done(serde_json::from_str(&r).unwrap_or_default());
        Ok(())
    }));
    unsafe {
        let _ = wv.CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(params.to_string()),
            &h,
        );
    }
}

// -------------------------------------------------------------------- windows

/// Ask for the PIN, fingerprint or face of the signed-in user before a password
/// is shown. Computers without Windows Hello have nothing to ask with; there it
/// is always true. Blocks: call it from its own thread.
pub fn confirm_user(owner: HWND) -> bool {
    use windows::Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability as Has,
    };
    use windows::Win32::System::WinRT::{
        IUserConsentVerifierInterop, RoInitialize, RO_INIT_MULTITHREADED,
    };
    let ask = || -> windows::core::Result<bool> {
        match UserConsentVerifier::CheckAvailabilityAsync()?.join()? {
            Has::Available => {}
            Has::DeviceBusy => return Ok(false),
            _ => return Ok(true),
        }
        let verifier =
            windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        let answer: windows_future::IAsyncOperation<UserConsentVerificationResult> = unsafe {
            verifier.RequestVerificationForWindowAsync(
                owner,
                h!("Peramban Web wants to show a saved password"),
            )?
        };
        Ok(answer.join()? == UserConsentVerificationResult::Verified)
    };
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    ask().unwrap_or(false)
}

/// Copy a password, and keep it out of the clipboard history and its sync.
pub fn copy(owner: HWND, text: &str) -> bool {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    unsafe fn put(format: u32, data: &[u16]) -> windows::core::Result<()> {
        let mem = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2)?;
        let to = GlobalLock(mem) as *mut u16;
        if to.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
        let _ = GlobalUnlock(mem);
        // From here on the memory belongs to the clipboard.
        if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(e);
        }
        Ok(())
    }
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let private = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let ok = EmptyClipboard()
            .and_then(|()| put(private, &[0, 0]))
            .and_then(|()| put(CF_UNICODETEXT, &text))
            .is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// The text that was copied last.
pub fn paste(owner: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    unsafe {
        OpenClipboard(Some(owner)).ok()?;
        let text = GetClipboardData(13).ok().and_then(|h| {
            let mem = windows::Win32::Foundation::HGLOBAL(h.0);
            let at = GlobalLock(mem) as *const u16;
            if at.is_null() {
                return None;
            }
            // SAFETY: the clipboard holds this many bytes while it is open.
            let all = std::slice::from_raw_parts(at, GlobalSize(mem) / 2);
            let text = all.split(|u| *u == 0).next().map(String::from_utf16_lossy);
            let _ = GlobalUnlock(mem);
            text
        });
        let _ = CloseClipboard();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault(name: &str) -> Vault {
        let dir = std::env::temp_dir().join(format!("rc-pw-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Vault::open(dir.join("passwords.dat"))
    }

    #[test]
    fn origins_are_exact() {
        let same = |u: &str| origin_of(u).unwrap();
        assert_eq!(same("https://A.test:443/login?x#y"), "https://a.test");
        assert_eq!(same("http://a.test:8080"), "http://a.test:8080");
        assert_eq!(same("https://good.test@evil.test/"), "https://evil.test");
        assert_eq!(same("https://evil.test\\@good.test/"), "https://evil.test");
        assert_eq!(typed_origin(" a.test/x ").unwrap(), "https://a.test");
        for bad in [
            "data:text/html,x",
            "about:blank",
            "https://",
            "file:///c:/x",
            "a b",
        ] {
            assert!(origin_of(bad).is_none(), "{bad}");
        }
        assert!(typed_origin("a b").is_none());
    }

    #[test]
    fn saved_logins_come_back_and_are_encrypted() {
        let mut v = vault("save");
        v.set("https://a.test", "ann", "s3cret-pass").unwrap();
        v.never("https://b.test").unwrap();
        let raw = std::fs::read(&v.path).unwrap();
        let raw = String::from_utf8_lossy(&raw);
        assert!(!raw.contains("s3cret") && !raw.contains("a.test"));
        let v = Vault::open(v.path);
        assert_eq!(v.for_origin("https://a.test")[0].pass, "s3cret-pass");
        assert!(v.for_origin("http://a.test").is_empty());
        assert!(v.for_origin("https://sub.a.test").is_empty());
        assert_eq!(v.offer("https://b.test", "x", "y"), Offer::Nothing);
        assert!(!v.list().to_string().contains("s3cret"));
    }

    #[test]
    fn offers_only_what_is_new() {
        let mut v = vault("offer");
        let o = "https://a.test";
        assert_eq!(v.offer(o, "ann", "1"), Offer::Add);
        v.set(o, "ann", "1").unwrap();
        assert_eq!(v.offer(o, "ann", "1"), Offer::Nothing);
        assert_eq!(v.offer(o, "ann", "2"), Offer::Update("ann".into()));
        assert_eq!(v.offer(o, "", "2"), Offer::Update("ann".into()));
        assert_eq!(v.offer(o, "bob", "1"), Offer::Add);
        v.set(o, "ann", "2").unwrap();
        assert_eq!(v.for_origin(o).len(), 1);
    }

    #[test]
    fn an_unreadable_file_is_kept() {
        let v = vault("bad");
        std::fs::write(&v.path, b"not ours").unwrap();
        let mut v = Vault::open(v.path);
        assert!(v.unreadable());
        v.set("https://a.test", "ann", "1").unwrap();
        let files = std::fs::read_dir(v.path.parent().unwrap()).unwrap();
        let kept = files
            .flatten()
            .filter(|f| std::fs::read(f.path()).unwrap() == b"not ours");
        assert_eq!(kept.count(), 1);
        assert_eq!(Vault::open(v.path).data.logins.len(), 1);
    }

    #[test]
    fn imports_exports_of_other_browsers() {
        let chrome = "\u{feff}name,url,username,password,note\r\n\
            a,https://a.test/login,ann,\"x,\"\"y\"\"\nz\",\r\n\
            app,android://k@com.app/,ann,1,\r\n\
            none,https://b.test/,bob,,\r\n";
        let mut v = vault("import");
        assert_eq!(v.import(chrome).unwrap(), (1, 0));
        assert_eq!(v.import(chrome).unwrap(), (0, 1));
        assert_eq!(v.for_origin("https://a.test")[0].pass, "x,\"y\"\nz");
        let bitwarden =
            "folder,name,login_uri,login_username,login_password\n,n,http://c.test:81,c,p";
        assert_eq!(v.import(bitwarden).unwrap(), (1, 0));
        assert!(v.import("hello").is_err() && v.import("").is_err());
    }
}
