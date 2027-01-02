//! Generated content pages: new tab, error, bookmarks and extensions.
//!
//! The new-tab page is a direct port of the GTK shell's `NEW_TAB_HTML`
//! (src/main.rs) including its dark-mode colour substitutions, so the two
//! builds open on the same page.

use rc_core::store::Bookmark;
use std::path::PathBuf;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The Google wordmark, letter by letter, exactly as the Linux build draws it.
fn wordmark() -> &'static str {
    r#"<div class="logo"><span style="color:#4285f4">G</span><span style="color:#ea4335">o</span><span style="color:#fbbc05">o</span><span style="color:#4285f4">g</span><span style="color:#34a853">l</span><span style="color:#ea4335">e</span></div>"#
}

/// JSON for an inline script; `<` is escaped so no value can end the script.
fn js(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".into())
        .replace('<', "\\u003c")
}

/// Where the switch on the front page "navigates" to. `.invalid` never exists,
/// and only a tab that shows the front page is listened to.
pub const SWITCH: &str = "https://peramban.invalid/engine/";

pub fn new_tab_html(
    rust: bool,
    engine: &str,
    label: &str,
    template: &str,
    palette: &rc_core::themes::Palette,
) -> String {
    // Google keeps its wordmark; any other engine gets its name in the same slot.
    let logo = if engine == "google" {
        wordmark().to_string()
    } else {
        format!(r#"<div class="logo">&#8203;{}</div>"#, esc(label))
    };
    let search_label = if engine == "google" {
        "Google Search".to_string()
    } else {
        format!("{} Search", esc(label))
    };

    // The theme palette, expanded into the dimensions the page template takes:
    // (bg, fg, field, field_border, btn_bg, btn_fg, foot).
    let (bg, fg, field, field_border, btn_bg, btn_fg, foot) = palette.new_tab_colors();

    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>New Tab</title><style>
*{{box-sizing:border-box}}
body{{margin:0;height:100vh;display:flex;flex-direction:column;align-items:center;justify-content:center;
font-family:arial,sans-serif;background:{bg};color:{fg}}}
.logo{{font-size:72px;letter-spacing:-4px;font-weight:500;margin-bottom:26px;user-select:none}}
form{{width:min(584px,86vw)}}
input{{width:100%;height:46px;background:{field};color:{fg};border:1px solid {field_border};border-radius:24px;padding:0 20px;font-size:16px;outline:none}}
input:hover,input:focus{{box-shadow:0 1px 6px rgba(32,33,36,.28);border-color:rgba(223,225,229,0)}}
.btns{{margin-top:28px;display:flex;gap:12px;justify-content:center}}
button{{background:{btn_bg};border:1px solid {btn_bg};border-radius:4px;color:{btn_fg};font-size:14px;
padding:10px 18px;cursor:pointer}}
button:hover{{box-shadow:0 1px 1px rgba(0,0,0,.1);border-color:{field_border}}}
.engine{{margin-top:44px;display:flex;border:1px solid {field_border};border-radius:20px;overflow:hidden}}
.engine button{{border:0;border-radius:0;background:transparent;color:{fg};padding:9px 18px;font-size:13px}}
.engine button[aria-pressed=true]{{background:#0b4f57;color:#fff;font-weight:700}}
.engine button:focus-visible{{outline:2px solid #1a73e8;outline-offset:-3px}}
.note{{min-height:34px;margin:12px 20px 0;font-size:12px;line-height:1.5;color:{foot};text-align:center;max-width:460px}}
.foot{{position:fixed;bottom:20px;font-size:12px;color:{foot}}}
a{{color:#1a73e8;text-decoration:none}}
</style></head><body>
{logo}
<form id="f"><input id="q" autofocus placeholder="Search {label}" autocomplete="off"></form>
<div class="btns"><button id="sb">{search_label}</button>{lucky}</div>
<div class="engine" role="group" aria-label="Engine">
<button data-engine="webview" aria-pressed="{webview_on}">Existing engine</button><button data-engine="rust" aria-pressed="{rust_on}">Rust engine (experimental)</button></div>
<p class="note">{note}</p>
<div class="foot">Peramban Web v{version} &middot; <a href="https://github.com/adisaputra10/peramban">github</a></div>
<script>
const TEMPLATE = {template_json};
const ROOT = {root_json};
const q = document.getElementById('q');
function go(to){{ location.href = to; }}
document.getElementById('f').addEventListener('submit', (e) => {{
  e.preventDefault();
  const v = q.value.trim();
  if (!v) return;
  go(TEMPLATE.replace('{{q}}', encodeURIComponent(v)));
}});
document.getElementById('sb').addEventListener('click', () => {{
  const v = q.value.trim();
  if (!v) return;
  go(TEMPLATE.replace('{{q}}', encodeURIComponent(v)));
}});
for (const b of document.querySelectorAll('[data-engine]')) b.addEventListener('click', () => {{
  if (b.getAttribute('aria-pressed') !== 'true') go({switch_json} + b.dataset.engine);
}});
document.getElementById('lucky')?.addEventListener('click', () => {{
  const v = q.value.trim();
  go(v ? ROOT + '/search?q=' + encodeURIComponent(v) : ROOT);
}});
</script>
</body></html>"#,
        version = env!("CARGO_PKG_VERSION"),
        webview_on = !rust,
        rust_on = rust,
        switch_json = js(SWITCH),
        note = if rust {
            "For testing with news and simple websites. YouTube, Netflix, Gmail and the like open with the existing engine. Searches use DuckDuckGo."
        } else {
            ""
        },
        label = esc(label),
        lucky = if engine == "google" {
            r#"<button id="lucky">I'm Feeling Lucky</button>"#
        } else {
            ""
        },
        template_json = js(template),
        root_json = js(&template.split('/').take(3).collect::<Vec<_>>().join("/")),
    )
}

pub fn error_html(
    heading: &str,
    url: &str,
    message: &str,
    palette: &rc_core::themes::Palette,
) -> String {
    let (bg, fg, sub, code_bg) = (
        palette.bg,
        palette.fg,
        palette.tab,
        palette.nt_btn, // sub=dim, code=btn surface
    );
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>{heading}</title>
<style>
body{{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
background:{bg};color:{fg};font-family:arial,sans-serif}}
div{{max-width:560px;padding:0 24px}}h2{{font-weight:400;margin:0 0 16px;font-size:22px}}
p{{color:{sub};line-height:1.6;font-size:14px}}
code{{background:{code_bg};padding:3px 6px;border-radius:4px;font-size:13px;word-break:break-all}}
</style></head><body><div>
<h2>{heading}</h2>
<p><b>{url}</b> could not be loaded.</p>
<p><code>{url}</code></p>
<p>{message}</p>
</div></body></html>"#,
        heading = esc(heading),
        url = esc(url),
        message = esc(message),
    )
}

/// Mirrors the GTK shell's `bookmarks_html` page.
pub fn bookmarks_html(items: &[Bookmark]) -> String {
    let mut rows = String::new();
    for b in items {
        let (url, title) = (esc(&b.url), esc(&b.title));
        // An imported file can contain anything; only link what is a web page.
        let name = if b.url.starts_with("https://") || b.url.starts_with("http://") {
            format!("<a href=\"{url}\">{title}</a>")
        } else {
            title
        };
        rows.push_str(&format!("<tr><td>{name}</td><td class=u>{url}</td></tr>"));
    }
    if items.is_empty() {
        rows.push_str(
            "<tr><td colspan=2 class=empty>No bookmarks yet &mdash; hit the star in the toolbar.</td></tr>",
        );
    }
    format!(
        r#"<!doctype html><html><head><meta charset='utf-8'><title>Bookmarks</title><style>
body{{font-family:system-ui,sans-serif;margin:40px;max-width:880px;background:#fff;color:#202124}}
h1{{font-weight:400;font-size:24px;margin:0 0 20px}}table{{border-collapse:collapse;width:100%;font-size:14px}}
td,th{{text-align:left;padding:10px 8px;border-bottom:1px solid #e8eaed}}
a{{color:#1a73e8;text-decoration:none}}a:hover{{text-decoration:underline}}
.u{{color:#5f6368;font-size:12px;font-family:monospace}}.empty{{color:#80868b}}
</style></head><body><h1>Bookmarks</h1>
<table><tr><th>Name</th><th>URL</th></tr>{rows}</table></body></html>"#
    )
}

/// Mirrors the GTK shell's `extensions_html` page.
pub fn extensions_html(files: &[PathBuf], dir: &str) -> String {
    let mut rows = String::new();
    for f in files {
        rows.push_str(&format!(
            "<tr><td class=n>{}</td><td class=u>{}</td></tr>",
            esc(&f
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()),
            esc(&f.display().to_string()),
        ));
    }
    if files.is_empty() {
        rows.push_str("<tr><td colspan=2 class=empty>No userscripts installed yet.</td></tr>");
    }
    format!(
        r#"<!doctype html><html><head><meta charset='utf-8'><title>Userscripts</title><style>
body{{font-family:system-ui,sans-serif;margin:40px;max-width:820px;background:#fff;color:#202124}}
h1{{font-weight:400;font-size:24px;margin:0 0 4px}}p.sub{{color:#5f6368;margin:0 0 24px;font-size:14px}}
table{{border-collapse:collapse;width:100%;font-size:14px}}
td,th{{text-align:left;padding:10px 8px;border-bottom:1px solid #e8eaed}}
.u{{color:#5f6368;font-family:monospace;font-size:12px}}
.empty{{color:#80868b}}code{{background:#f1f3f4;padding:2px 5px;border-radius:4px}}
.box{{border:1px solid #e8eaed;border-radius:10px;padding:16px 18px;margin-top:26px;font-size:14px;color:#3c4043}}
</style></head><body><h1>Userscripts</h1>
<p class=sub>Small scripts of your own. For Chrome extensions, open the &#8942; menu &rarr; Extensions.</p>
<table><tr><th>Script</th><th>Path</th></tr>{rows}</table>
<div class=box><b>Add one:</b> drop a <code>.js</code> file into<br><code>{dir}</code>, then use Settings &rarr; Userscripts &rarr; Reload.</div></body></html>"#,
        dir = esc(dir),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_tab_page_uses_a_custom_engine_safely() {
        let palette = rc_core::themes::resolve("light").palette;
        let html = new_tab_html(
            false,
            "custom-x",
            "<b>Mine",
            "https://s.test/</script>?q={q}",
            &palette,
        );
        assert!(html.contains("Search &lt;b&gt;Mine"));
        assert!(html.contains("https://s.test/\\u003c/script>?q={q}"));
        assert!(!html.contains("Feeling Lucky"));
    }

    #[test]
    fn bookmarks_only_link_web_pages() {
        let html = bookmarks_html(&[Bookmark {
            title: "x".into(),
            url: "javascript:alert(1)".into(),
        }]);
        assert!(!html.contains("href"));
    }
}
