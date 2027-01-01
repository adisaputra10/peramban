// Finds sign-in forms for the password manager. Runs in its own isolated world
// of the top page only, which the page's scripts cannot see. The browser waits on
// `rcNext()` for reports: unlike a DevTools binding, that leaves no trace a site
// could mistake for an automated browser.
(() => {
  "use strict";
  if (globalThis.rcNext || window.top !== window || !/^https?:$/.test(location.protocol)) return;
  const doc = Math.random().toString(36).slice(2);
  const queue = [];
  let wake = null;
  const send = (o) => {
    queue.push({ ...o, doc, origin: location.origin });
    if (wake) wake();
  };
  globalThis.rcNext = () => new Promise((answer) => {
    wake = () => { wake = null; answer(JSON.stringify(queue.splice(0))); };
    if (queue.length) wake();
  });

  // Fields that were passwords once: "show password" turns them into text.
  const secret = new WeakSet(), offered = new WeakSet();
  let lastName = "", wanted = null, watching = 0;

  const isInput = (el) => el instanceof HTMLInputElement;
  const visible = (el) =>
    el.isConnected && el.getClientRects().length > 0 && getComputedStyle(el).visibility !== "hidden";
  const hints = (el) => (el.name + " " + el.id).toLowerCase();
  const auto = (el) => (el.getAttribute("autocomplete") || "").toLowerCase();
  const isPassword = (el) =>
    isInput(el) && !el.disabled && (el.type === "password" || secret.has(el)) &&
    !/one-time-code|cc-/.test(auto(el)) && !/cvv|cvc|otp/.test(hints(el));
  const isText = (el) => isInput(el) && !el.disabled && /^(text|email|tel)$/.test(el.type) && !secret.has(el);
  const isName = (el) =>
    isText(el) && (/username/.test(auto(el)) || /user|login|identifier|account/.test(hints(el)));
  const inputs = (el) => [...(el.form || el.getRootNode()).querySelectorAll("input")];
  const passwords = (list) => list.filter((i) => isPassword(i) && visible(i));
  const target = (e) => e.composedPath()[0];

  function nameField(password) {
    const list = inputs(password).filter((i) => isText(i) && visible(i));
    return list.find((i) => /username/.test(auto(i))) ||
      list.filter((i) => i.compareDocumentPosition(password) & Node.DOCUMENT_POSITION_FOLLOWING).pop() || null;
  }

  // What was typed. With several passwords the new one counts: sign-up forms
  // repeat it, forms that change it ask for the old one first.
  function read(password) {
    const typed = passwords(inputs(password)).filter((i) => i.value);
    if (!typed.length) return null;
    const values = typed.map((i) => i.value);
    const twice = values.find((v, i) => values.indexOf(v) !== i);
    const pass = twice || values[Math.min(1, values.length - 1)];
    const name = nameField(password);
    return { user: (name && name.value.trim()) || lastName, pass };
  }

  function attempt(password) {
    const r = read(password);
    if (!r) return;
    send({ t: "try", ...r });
    // A page that signs in without loading another one drops its form.
    clearInterval(watching);
    let gone = 0, left = 60;
    watching = setInterval(() => {
      gone = visible(password) ? 0 : gone + 1;
      if (gone === 3) send({ t: "gone" });
      if (gone === 3 || --left === 0) clearInterval(watching);
    }, 400);
  }

  const filled = (list) => passwords(list).find((i) => i.value);

  addEventListener("input", (e) => {
    const el = target(e);
    if (!isInput(el)) return;
    if (el.type === "password") secret.add(el);
    else if (isName(el)) lastName = el.value.trim();
  }, true);
  // Some sites ask for the name on one page and the password on the next.
  addEventListener("change", (e) => {
    const el = target(e);
    if (isName(el) && el.value) send({ t: "name", user: el.value.trim() });
  }, true);
  addEventListener("submit", (e) => {
    const p = filled([...e.target.querySelectorAll("input")]);
    if (p) attempt(p);
  }, true);
  addEventListener("keydown", (e) => {
    const el = target(e);
    if (e.isTrusted && e.key === "Enter" && isPassword(el) && el.value) attempt(el);
  }, true);
  addEventListener("click", (e) => {
    if (!e.isTrusted) return;
    const el = target(e);
    if (isInput(el) && (isPassword(el) || isName(el))) {
      if (el.value || offered.has(el) || /new-password/.test(auto(el)) || !visible(el)) return;
      offered.add(el);
      wanted = el;
      const name = isPassword(el) ? nameField(el) : null;
      send({ t: "want", user: (name && name.value.trim()) || "" });
      return;
    }
    const button = e.composedPath().find((n) => n instanceof Element &&
      n.matches("button,input[type=submit],input[type=button],input[type=image],[role=button],a"));
    if (!button) return;
    const p = filled([...(button.form || button.getRootNode()).querySelectorAll("input")]);
    if (p) attempt(p);
  }, true);

  const set = (el, value) => {
    if (el.value === value) return;
    el.focus();
    el.value = value;
    el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  globalThis.rcFill = (user, pass) => {
    const all = [...document.querySelectorAll("input")];
    const near = wanted && visible(wanted) ? inputs(wanted) : all;
    const p = (wanted && isPassword(wanted) && visible(wanted) && wanted) ||
      passwords(near).find((i) => !/new-password/.test(auto(i)));
    const name = p ? nameField(p) : all.find((i) => isName(i) && visible(i));
    if (!p && !name) return false;
    if (name && user && !name.readOnly) set(name, user);
    if (p) { secret.add(p); set(p, pass); }
    return true;
  };

  // Tell the browser about each page once it has settled: after a sign-in, a
  // page without a password field means that it worked.
  let told = false;
  const page = () => {
    told = true;
    send({ t: "page", form: passwords([...document.querySelectorAll("input")]).length > 0 });
  };
  if (document.readyState === "complete") setTimeout(page, 500);
  else addEventListener("load", () => setTimeout(page, 500));
  addEventListener("DOMContentLoaded", () => setTimeout(() => { if (!told) page(); }, 3000));
  addEventListener("pageshow", (e) => { if (e.persisted) page(); });
})();
