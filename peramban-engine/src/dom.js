// What scripts of a page see: window, document, elements, events and requests.
// `$` has the functions of `js.rs`; nodes are numbers there and objects here.
// Gives back the functions that the engine calls.
(function ($, global) {
"use strict";

const I = Symbol("node");        // number of the node behind an object
const L = Symbol("listeners");
const ON = Symbol("on");         // handlers set as properties
const STARTED = Symbol("started");
const SEL = Symbol("selection");
const CE = Symbol("custom");

const def = (o, props) => { for (const k of Reflect.ownKeys(props)) { const d = Object.getOwnPropertyDescriptor(props, k); d.enumerable = false; Object.defineProperty(o, k, d); } return o; };
const expose = o => { for (const k in o) Object.defineProperty(global, k, { value: o[k], writable: true, configurable: true, enumerable: false }); };
const str = v => String(v);
const noop = () => {};

class DOMException extends Error {
  constructor(message = "", name = "Error") { super(message); Object.defineProperty(this, "name", { value: name, configurable: true }); }
  get code() { return { NotFoundError: 8, NotSupportedError: 9, SyntaxError: 12, AbortError: 20, InvalidStateError: 11, HierarchyRequestError: 3 }[this.name] || 0; }
}

function report(e) {
  let text; try { text = e && e.stack ? str(e.stack) : str(e); } catch { text = "error"; }
  $.log("error", text);
  try {
    const ev = new ErrorEvent("error", { message: e && e.message ? str(e.message) : text, error: e, cancelable: true });
    const h = global[ON] && global[ON].error;
    if (h) h.call(global, ev.message, "", 0, 0, e);
    fire(global, ev, true);
  } catch {}
}
const call = (f, self, ...a) => { try { return f.apply(self, a); } catch (e) { report(e); } };

// ------------------------------------------------------------------ events

class Event {
  constructor(type, o = {}) {
    this.type = str(type); o = o || {};
    this.bubbles = !!o.bubbles; this.cancelable = !!o.cancelable; this.composed = !!o.composed;
    this.target = null; this.currentTarget = null; this.eventPhase = 0;
    this.defaultPrevented = false; this.isTrusted = false; this.timeStamp = now();
    this._stop = 0; this._path = [];
  }
  preventDefault() { if (this.cancelable && !this._passive) this.defaultPrevented = true; }
  stopPropagation() { this._stop = Math.max(this._stop, 1); }
  stopImmediatePropagation() { this._stop = 2; }
  composedPath() { return this._path.slice(); }
  initEvent(t, b, c) { this.type = str(t); this.bubbles = !!b; this.cancelable = !!c; }
  get returnValue() { return !this.defaultPrevented; }
  set returnValue(v) { if (v === false) this.preventDefault(); }
  get cancelBubble() { return this._stop > 0; }
  set cancelBubble(v) { if (v) this.stopPropagation(); }
  get srcElement() { return this.target; }
}
def(Event, { NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 });
def(Event.prototype, { NONE: 0, CAPTURING_PHASE: 1, AT_TARGET: 2, BUBBLING_PHASE: 3 });

const eventClass = (Base, fields) => class extends Base {
  constructor(t, o = {}) { super(t, o); o = o || {}; for (const k in fields) this[k] = k in o ? o[k] : fields[k]; }
};
const CustomEvent = class CustomEvent extends Event {
  constructor(t, o) { super(t, o); this.detail = o && "detail" in o ? o.detail : null; }
  initCustomEvent(t, b, c, d) { this.initEvent(t, b, c); this.detail = d; }
};
const UIEvent = eventClass(Event, { view: null, detail: 0 });
const mods = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
const MouseBase = eventClass(UIEvent, { ...mods, clientX: 0, clientY: 0, screenX: 0, screenY: 0, button: 0, buttons: 0, relatedTarget: null, movementX: 0, movementY: 0 });
class MouseEvent extends MouseBase {
  get x() { return this.clientX; } get y() { return this.clientY; }
  get pageX() { return this.clientX + scrollPos()[0]; } get pageY() { return this.clientY + scrollPos()[1]; }
  get offsetX() { return this.target && this.target.getBoundingClientRect ? this.clientX - this.target.getBoundingClientRect().left : this.clientX; }
  get offsetY() { return this.target && this.target.getBoundingClientRect ? this.clientY - this.target.getBoundingClientRect().top : this.clientY; }
  get which() { return this.button + 1; }
  getModifierState() { return false; }
}
const PointerEvent = eventClass(MouseEvent, { pointerId: 1, pointerType: "mouse", isPrimary: true, width: 1, height: 1, pressure: 0 });
const WheelEvent = eventClass(MouseEvent, { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 });
const KeyboardBase = eventClass(UIEvent, { ...mods, key: "", code: "", location: 0, repeat: false, isComposing: false, keyCode: 0, charCode: 0 });
class KeyboardEvent extends KeyboardBase { get which() { return this.keyCode; } getModifierState() { return false; } }
const InputEvent = eventClass(UIEvent, { data: null, inputType: "", isComposing: false });
const FocusEvent = eventClass(UIEvent, { relatedTarget: null });
const ErrorEvent = eventClass(Event, { message: "", filename: "", lineno: 0, colno: 0, error: null });
const ProgressEvent = eventClass(Event, { lengthComputable: false, loaded: 0, total: 0 });
const MessageEvent = eventClass(Event, { data: null, origin: "", lastEventId: "", source: null, ports: [] });
const PopStateEvent = eventClass(Event, { state: null });
const HashChangeEvent = eventClass(Event, { oldURL: "", newURL: "" });
const PageTransitionEvent = eventClass(Event, { persisted: false });
const PromiseRejectionEvent = eventClass(Event, { promise: null, reason: undefined });
const StorageEvent = eventClass(Event, { key: null, oldValue: null, newValue: null, url: "", storageArea: null });
const SubmitEvent = eventClass(Event, { submitter: null });
const TransitionEvent = eventClass(Event, { propertyName: "", elapsedTime: 0 });
const AnimationEvent = eventClass(Event, { animationName: "", elapsedTime: 0 });
const TouchEvent = eventClass(UIEvent, { ...mods, touches: [], targetTouches: [], changedTouches: [] });
const MediaQueryListEvent = eventClass(Event, { media: "", matches: false });

class EventTarget {
  addEventListener(type, f, o) {
    if (!f) return;
    const self = this || global;
    const capture = typeof o === "boolean" ? o : !!(o && o.capture);
    const all = self[L] || (Object.defineProperty(self, L, { value: new Map(), configurable: true }), self[L]);
    type = str(type);
    let list = all.get(type);
    if (!list) all.set(type, list = []);
    if (list.some(l => l.f === f && l.capture === capture)) return;
    if (o && o.signal) { if (o.signal.aborted) return; o.signal.addEventListener("abort", () => self.removeEventListener(type, f, capture)); }
    list.push({ f, capture, once: !!(o && o.once), passive: !!(o && o.passive) });
  }
  removeEventListener(type, f, o) {
    const self = this || global;
    const capture = typeof o === "boolean" ? o : !!(o && o.capture);
    const list = self[L] && self[L].get(str(type));
    const i = list ? list.findIndex(l => l.f === f && l.capture === capture) : -1;
    if (i >= 0) { list[i].gone = true; list.splice(i, 1); }
  }
  dispatchEvent(ev) { if (!(ev instanceof Event)) throw new TypeError("parameter 1 is not of type 'Event'"); return fire(this || global, ev); }
}

function handler(t, type) {
  const own = t[ON] && t[ON][type];
  if (own !== undefined) return own;
  if (t[I] === undefined || !(t instanceof Element)) return null;
  const code = $.attr(t[I], "on" + type);
  if (code === null) return null;
  let f = null;
  try { f = new Function("event", code); } catch (e) { report(e); }
  (t[ON] || (t[ON] = Object.create(null)))[type] = f;
  return f;
}

function invoke(t, ev, phase) {
  ev.currentTarget = t;
  ev.eventPhase = phase;
  const list = t[L] && t[L].get(ev.type);
  if (phase !== 1) {
    const h = handler(t, ev.type);
    if (typeof h === "function" && !(t === global && ev.type === "error") && call(h, t, ev) === false) ev.preventDefault();
  }
  if (!list) return;
  for (const l of list.slice()) {
    if (ev._stop === 2) return;
    if (l.gone || (phase === 1 && !l.capture) || (phase === 3 && l.capture)) continue;
    if (l.once) t.removeEventListener(ev.type, l.f, l.capture);
    ev._passive = l.passive;
    if (typeof l.f === "function") call(l.f, t, ev); else if (l.f && typeof l.f.handleEvent === "function") call(l.f.handleEvent, l.f, ev);
    ev._passive = false;
  }
}

function fire(target, ev, plain) {
  ev.target = ev.target && ev._path.length ? ev.target : target;
  const path = [target];
  if (target[I] !== undefined && !plain) {
    for (let n = target.parentNode; n; n = n.parentNode) path.push(n);
    if (path[path.length - 1] === document && ev.type !== "load") path.push(global);
  }
  ev._path = path; ev._stop = 0; ev.target = target;
  for (let i = path.length - 1; i > 0 && !ev._stop; i--) invoke(path[i], ev, 1);
  if (!ev._stop) invoke(target, ev, 2);
  if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) invoke(path[i], ev, 3);
  ev.eventPhase = 0; ev.currentTarget = null;
  return !ev.defaultPrevented;
}
/// Whole numbers, as everywhere else, though a dense screen has parts of pixels.
const windowSize = () => [...$.view()].map(Math.round);
const send = (t, type, o, C = Event) => { const e = new C(type, o); e.isTrusted = true; return fire(t, e); };

const handlers = names => { const o = {}; for (const n of names) Object.defineProperty(o, "on" + n, { configurable: true, enumerable: true,
  get() { const h = handler(this || global, n); return h === undefined ? null : h; },
  set(f) { const t = this || global; if (!t[ON]) Object.defineProperty(t, ON, { value: Object.create(null), configurable: true, writable: true }); t[ON][n] = typeof f === "function" ? f : null; } }); return o; };
const COMMON = "abort blur cancel canplay canplaythrough change click close contextmenu cuechange dblclick drag dragend dragenter dragleave dragover dragstart drop durationchange emptied ended error focus focusin focusout input invalid keydown keypress keyup load loadeddata loadedmetadata loadstart mousedown mouseenter mouseleave mousemove mouseout mouseover mouseup pause play playing pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover pointerup progress ratechange reset resize scroll seeked seeking select stalled submit suspend timeupdate toggle touchcancel touchend touchmove touchstart transitionend transitionstart transitioncancel animationend animationstart animationiteration volumechange waiting wheel".split(" ");

// ------------------------------------------------------------------ timers

const now = () => $.now();
const timers = new Map();
let timerId = 0;
let frames = new Map();
let idle = false;
function timer(f, ms, args, every) {
  const id = ++timerId;
  ms = Math.max(0, Number(ms) || 0);
  if (every) ms = Math.max(ms, 4);
  timers.set(id, { at: now() + ms, f, args, every: every ? ms : -1, n: id });
  return id;
}
const setTimeout = (f, ms, ...a) => timer(f, ms, a, false);
const setInterval = (f, ms, ...a) => timer(f, ms, a, true);
const clearTimeout = id => { timers.delete(Number(id)); };
const requestAnimationFrame = f => { const id = ++timerId; frames.set(id, f); return id; };
const cancelAnimationFrame = id => { frames.delete(id); };
const requestIdleCallback = f => setTimeout(() => f({ didTimeout: false, timeRemaining: () => 10 }), 20);
const queueMicrotask = f => { Promise.resolve().then(() => call(f)); };

/// Run what is due. Gives the time until the next one, or -1.
function tick(frame) {
  const t = now();
  const due = [...timers].filter(([, v]) => v.at <= t).sort((a, b) => a[1].at - b[1].at || a[1].n - b[1].n);
  for (const [id, v] of due) {
    if (!timers.has(id)) continue;
    if (v.every >= 0) v.at = Math.max(v.at + v.every, t); else timers.delete(id);
    if (typeof v.f === "function") call(v.f, global, ...v.args); else call(() => $.eval(str(v.f), ""));
    $.microtasks();
    if (now() - t > 60) break;
  }
  if (frame && frames.size) {
    const all = frames; frames = new Map();
    for (const f of all.values()) { call(f, global, t); $.microtasks(); }
  }
  if (frame) watchLayout();
  let next = -1;
  for (const v of timers.values()) { const d = Math.max(0, v.at - now()); if (next < 0 || d < next) next = d; }
  return [next, frames.size > 0 || watching()];
}

// ------------------------------------------------------------------- nodes

const objects = new Map();
let registry = new Map();          // custom elements by name
const byClass = new Map();
let building = [];

class NodeList extends Array {
  static get [Symbol.species]() { return Array; }
  item(i) { return this[i] === undefined ? null : this[i]; }
}
class HTMLCollection extends NodeList {
  namedItem(n) { return this.find(e => e.id === n || e.getAttribute("name") === n) || null; }
}
const listOf = (ids, C = NodeList) => { const l = new C(); for (const i of ids) l.push(wrap(i)); return l; };

function wrap(id) {
  if (id === null || id === undefined || id < 0) return null;
  let o = objects.get(id);
  if (o) return o;
  const kind = $.kind(id);
  let C;
  if (kind === 1) {
    const tag = $.tag(id);
    C = classOf(tag);
  } else C = { 3: Text, 8: Comment, 9: Document, 11: DocumentFragment }[kind];
  o = Object.create(C.prototype);
  Object.defineProperty(o, I, { value: id });
  objects.set(id, o);
  return o;
}
const idOf = n => { if (n === null || n === undefined || n[I] === undefined) throw new TypeError("parameter is not of type 'Node'"); return n[I]; };
const nodeOf = v => v instanceof Node ? v : document.createTextNode(str(v));
function together(list) {
  if (list.length === 1) return nodeOf(list[0]);
  const f = document.createDocumentFragment();
  for (const n of list) f.appendChild(nodeOf(n));
  return f;
}

class Node extends EventTarget {
  get nodeType() { return $.kind(this[I]); }
  get nodeName() { const k = this.nodeType; return k === 1 ? this.tagName : { 3: "#text", 8: "#comment", 9: "#document", 11: "#document-fragment" }[k]; }
  get ownerDocument() { return this === document ? null : document; }
  get isConnected() { return $.connected(this[I]); }
  get parentNode() { return wrap($.parent(this[I])); }
  get parentElement() { const p = this.parentNode; return p instanceof Element ? p : null; }
  get childNodes() { return listOf($.kids(this[I])); }
  get firstChild() { return wrap($.child(this[I], 0)); }
  get lastChild() { return wrap($.child(this[I], -1)); }
  get nextSibling() { return wrap($.sibling(this[I], 1)); }
  get previousSibling() { return wrap($.sibling(this[I], -1)); }
  hasChildNodes() { return $.child(this[I], 0) >= 0; }
  get nodeValue() { return null; } set nodeValue(v) {}
  get baseURI() { return $.base(); }
  get textContent() { return this === document ? null : $.text(this[I]); }
  set textContent(v) {
    const t = v === null || v === undefined ? "" : str(v);
    clear(this);
    if (t) place(this, document.createTextNode(t), null);
    else if (this.tagName === "STYLE") $.touch();
  }
  appendChild(n) { idOf(n); place(this, n, null); return n; }
  insertBefore(n, b) { idOf(n); if (b && b.parentNode !== this) throw new DOMException("The node before which the new node is to be inserted is not a child of this node.", "NotFoundError"); place(this, n, b || null); return n; }
  removeChild(n) { if (!n || n.parentNode !== this) throw new DOMException("The node to be removed is not a child of this node.", "NotFoundError"); take(n); return n; }
  replaceChild(n, old) { if (!old || old.parentNode !== this) throw new DOMException("The node to be replaced is not a child of this node.", "NotFoundError"); if (n === old) return old; let b = old.nextSibling; if (b === n) b = n.nextSibling; take(old); place(this, n, b); return old; }
  cloneNode(deep) {
    const c = wrap($.copy(this[I], !!deep));
    upgradeAll(c);
    return c;
  }
  contains(n) { return !!n && n[I] !== undefined && $.contains(this[I], n[I]); }
  getRootNode() { let n = this; for (let p = n.parentNode; p; p = p.parentNode) n = p; return n; }
  isSameNode(n) { return this === n; }
  isEqualNode(n) { return !!n && (this === n || $.html(this[I], true) === $.html(n[I], true) && this.nodeValue === n.nodeValue); }
  compareDocumentPosition(n) {
    if (this === n) return 0;
    if (this.contains(n)) return 20;
    if (n.contains(this)) return 10;
    return $.before(this[I], n[I]) ? 4 : 2;
  }
  normalize() {}
  lookupNamespaceURI() { return null; }
}
const KINDS = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
  DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16 };
def(Node, KINDS); def(Node.prototype, KINDS);

function take(n) {
  const p = n.parentNode;
  if (!p) return;
  const was = n.isConnected;
  const next = observers.size ? n.nextSibling : null, prev = observers.size ? n.previousSibling : null;
  $.detach(n[I]);
  if (observers.size) record({ type: "childList", target: p, addedNodes: [], removedNodes: [n], previousSibling: prev, nextSibling: next });
  if (was && registry.size) for (const i of $.special(n[I], "custom")) { const e = objects.get(i); if (e && e[CE] && e.disconnectedCallback) call(e.disconnectedCallback, e); }
  if (was && active && !active.isConnected) { active = null; $.caret(-1, 0); }
  if (was && FILMS.size) for (const e of FILMS) if (!e[MEDIA].paused && n.contains(e)) setTimeout(() => { if (!e.isConnected) e.pause(); }, 0);
}
function clear(p) {
  if (observers.size || registry.size) for (const c of p.childNodes) take(c); else $.clear(p[I]);
}
function place(p, n, before) {
  if (n.nodeType === 11) { for (const c of n.childNodes) place(p, c, before); return; }
  if (n === before) return;
  if (n.parentNode && (observers.size || registry.size)) take(n);
  if (!$.insert(p[I], n[I], before ? before[I] : -1)) throw new DOMException("The new child element contains the parent.", "HierarchyRequestError");
  if (observers.size) record({ type: "childList", target: p, addedNodes: [n], removedNodes: [], previousSibling: n.previousSibling, nextSibling: n.nextSibling });
  if (p.isConnected) arrived(n);
}
/// New elements in the page: scripts run, custom elements wake up.
function arrived(n) {
  if (n.nodeType !== 1) { const p = n.parentNode; if (n.nodeType === 3 && p instanceof HTMLScriptElement) startScript(p); return; }
  if (registry.size) for (const i of $.special(n[I], "custom")) { const e = wrap(i); upgrade(e); if (e[CE] && e.isConnected && e.connectedCallback) call(e.connectedCallback, e); }
  for (const i of $.special(n[I], "script")) startScript(wrap(i));
  for (const i of $.special(n[I], "link")) { const e = wrap(i); if (/\bstylesheet\b/i.test(e.rel) && e.href) linkSheet(e); else if (/preload|prefetch/i.test(e.rel)) setTimeout(() => send(e, "load"), 0); }
}

class CharacterData extends Node {
  get data() { return $.data(this[I]); }
  set data(v) {
    const old = observers.size ? this.data : null;
    $.setData(this[I], v === null ? "" : str(v));
    if (observers.size) record({ type: "characterData", target: this, oldValue: old, addedNodes: [], removedNodes: [] });
  }
  get nodeValue() { return this.data; } set nodeValue(v) { this.data = v; }
  get textContent() { return this.data; } set textContent(v) { this.data = v; }
  get length() { return this.data.length; }
  substringData(a, n) { return this.data.substr(a, n); }
  appendData(s) { this.data += s; }
  insertData(a, s) { const d = this.data; this.data = d.slice(0, a) + s + d.slice(a); }
  deleteData(a, n) { const d = this.data; this.data = d.slice(0, a) + d.slice(a + n); }
  replaceData(a, n, s) { const d = this.data; this.data = d.slice(0, a) + s + d.slice(a + n); }
}
class Text extends CharacterData {
  constructor(t = "") { super(); return wrap($.create("#text", str(t))); }
  get wholeText() { return this.data; }
  splitText(a) { const d = this.data, n = document.createTextNode(d.slice(a)); this.data = d.slice(0, a); if (this.parentNode) this.parentNode.insertBefore(n, this.nextSibling); return n; }
}
class Comment extends CharacterData { constructor(t = "") { super(); return wrap($.create("#comment", str(t))); } }
class CDATASection extends Text { constructor() { throw new TypeError("Illegal constructor"); } }
class ProcessingInstruction extends CharacterData { constructor() { throw new TypeError("Illegal constructor"); } }

const childMethods = {
  append(...n) { place(this, together(n), null); },
  prepend(...n) { const f = this.firstChild; place(this, together(n), f); },
  replaceChildren(...n) { clear(this); if (n.length) place(this, together(n), null); },
  querySelector(s) { return wrap(query(this, s, false)[0]); },
  querySelectorAll(s) { return listOf(query(this, s, true)); },
  get children() { return listOf($.elements(this[I]), HTMLCollection); },
  get childElementCount() { return $.elements(this[I]).length; },
  get firstElementChild() { const l = $.elements(this[I]); return l.length ? wrap(l[0]) : null; },
  get lastElementChild() { const l = $.elements(this[I]); return l.length ? wrap(l[l.length - 1]) : null; },
  getElementsByTagNameNS(_, t) { return this.getElementsByTagName(t); },
  getElementsByTagName(t) { return listOf(query(this, t === "*" ? "*" : CSS.escape(str(t).toLowerCase()), true), HTMLCollection); },
  getElementsByClassName(c) { const l = str(c).trim().split(/\s+/); return l[0] ? listOf(query(this, l.map(c => "." + CSS.escape(c)).join(""), true), HTMLCollection) : new HTMLCollection(); },
};
const besides = {
  remove() { take(this); },
  before(...n) { const p = this.parentNode; if (p) place(p, together(n), this); },
  after(...n) { const p = this.parentNode, b = this.nextSibling; if (p) place(p, together(n), b); },
  replaceWith(...n) { const p = this.parentNode, b = this.nextSibling; if (!p) return; take(this); place(p, together(n), b); },
  get nextElementSibling() { return wrap($.sibling(this[I], 2)); },
  get previousElementSibling() { return wrap($.sibling(this[I], -2)); },
};
def(CharacterData.prototype, besides);
function query(n, s, all) {
  const r = $.query(n[I], str(s), all);
  if (r === null) throw new DOMException(`'${s}' is not a valid selector.`, "SyntaxError");
  return r;
}
class DocumentFragment extends Node { constructor() { super(); return wrap($.create("#fragment", "")); } getElementById(i) { return this.querySelector("#" + CSS.escape(i)); } }
def(DocumentFragment.prototype, childMethods);
class ShadowRoot extends DocumentFragment { get adoptedStyleSheets() { return this[SHEETS] || []; } set adoptedStyleSheets(l) { def(this, { [SHEETS]: l }); } get activeElement() { return null; } get styleSheets() { return []; } }
const SHEETS = Symbol("sheets"), SHADOW = Symbol("shadow");
class DocumentType extends Node { get nodeType() { return 10; } get nodeName() { return "html"; } get name() { return "html"; } get publicId() { return ""; } get systemId() { return ""; } }

// ---------------------------------------------------------------- elements

class DOMTokenList {
  constructor(e, a) { def(this, { e, a }); return new Proxy(this, { get: (t, k) => typeof k === "string" && /^\d+$/.test(k) ? t.list[k] : typeof t[k] === "function" ? t[k].bind(t) : t[k] }); }
  get list() { return [...new Set((this.e.getAttribute(this.a) || "").split(/\s+/).filter(Boolean))]; }
  put(l) { this.e.setAttribute(this.a, l.join(" ")); }
  get length() { return this.list.length; } get value() { return this.e.getAttribute(this.a) || ""; } set value(v) { this.e.setAttribute(this.a, v); }
  item(i) { return this.list[i] || null; }
  contains(c) { return this.list.includes(str(c)); }
  add(...c) { const l = this.list, n = l.length; for (const x of c) for (const y of str(x).split(/\s+/)) if (y && !l.includes(y)) l.push(y); if (l.length !== n) this.put(l); }
  remove(...c) { const l = this.list, r = l.filter(x => !c.map(str).includes(x)); if (r.length !== l.length) this.put(r); }
  toggle(c, on) { const has = this.contains(c); if (on === undefined) on = !has; if (on && !has) this.add(c); if (!on && has) this.remove(c); return !!on; }
  replace(a, b) { const l = this.list, i = l.indexOf(a); if (i < 0) return false; l[i] = b; this.put([...new Set(l)]); return true; }
  forEach(f, t) { this.list.forEach((v, i) => f.call(t, v, i, this)); }
  keys() { return this.list.keys(); } values() { return this.list.values(); } entries() { return this.list.entries(); }
  [Symbol.iterator]() { return this.list[Symbol.iterator](); }
  supports() { return false; }
  toString() { return this.value; }
}
const dash = k => k === "cssFloat" ? "float" : k.startsWith("--") ? k : k.replace(/[A-Z]/g, c => "-" + c.toLowerCase()).replace(/^(webkit|moz|ms)-/, "-$1-");
class CSSStyleDeclaration {}
def(CSSStyleDeclaration.prototype, { getPropertyPriority() { return ""; }, item() { return ""; } });
function styleOf(e) {
  const t = Object.create(CSSStyleDeclaration.prototype);
  const set = (k, v, i) => { const old = before(e, "style"); $.styleSet(e[I], k, v === null || v === undefined ? "" : str(v), !!i); changedAttr(e, "style", old); };
  const own = {
    setProperty: (k, v, i) => set(k.startsWith("--") ? k : k.toLowerCase(), v, i === "important"),
    removeProperty: k => { const v = $.styleGet(e[I], k); set(k, ""); return v; },
    getPropertyValue: k => $.styleGet(e[I], k),
  };
  return new Proxy(t, {
    get(t, k) {
      if (typeof k !== "string") return t[k];
      if (k in own) return own[k];
      if (k === "cssText") return e.getAttribute("style") || "";
      if (k === "length") return $.styleGet(e[I], "").split(" ").filter(Boolean).length;
      if (/^\d+$/.test(k)) return $.styleGet(e[I], "").split(" ")[k];
      if (k in t) return t[k];
      return $.styleGet(e[I], dash(k));
    },
    set(t, k, v) { if (k === "cssText") e.setAttribute("style", v); else if (typeof k === "string") set(dash(k), v); return true; },
    has: (t, k) => typeof k === "string" && /^[a-z-]/i.test(k),
  });
}
const mark = Symbol("parts");
const part = (e, k, f) => { const p = e[mark] || (Object.defineProperty(e, mark, { value: {} }), e[mark]); return p[k] || (p[k] = f()); };

const before = (e, n) => observers.size || e[CE] ? $.attr(e[I], n) : null;
function changedAttr(e, n, old) {
  if (observers.size) record({ type: "attributes", target: e, attributeName: n, oldValue: old, addedNodes: [], removedNodes: [] });
  if (e[CE] && e.attributeChangedCallback && e[CE].watch.includes(n)) call(e.attributeChangedCallback, e, n, old, $.attr(e[I], n), null);
}
class Attr { constructor(e, name) { this.ownerElement = e; this.name = this.nodeName = this.localName = name; this.specified = true; this.nodeType = 2; } get value() { return this.ownerElement.getAttribute(this.name); } set value(v) { this.ownerElement.setAttribute(this.name, v); } get nodeValue() { return this.value; } get textContent() { return this.value; } }
class DOMRect {
  constructor(x = 0, y = 0, w = 0, h = 0) { this.x = x; this.y = y; this.width = w; this.height = h; }
  get left() { return this.x; } get top() { return this.y; } get right() { return this.x + this.width; } get bottom() { return this.y + this.height; }
  toJSON() { return { x: this.x, y: this.y, width: this.width, height: this.height, left: this.left, top: this.top, right: this.right, bottom: this.bottom }; }
}
const scrollPos = () => $.scrolled();
const size = e => { const r = $.rect(e[I]); return r || [0, 0, 0, 0]; };
const SVG = "http://www.w3.org/2000/svg", XHTML = "http://www.w3.org/1999/xhtml";

class Element extends Node {
  constructor() {
    super();
    const top = building[building.length - 1];
    if (top && !top.made && (new.target.prototype === top.proto || new.target.prototype.isPrototypeOf(top.proto))) { top.made = true; return top.e; }
    const name = byClass.get(new.target);
    if (!name) throw new TypeError("Illegal constructor");
    const e = wrap($.create(name, ""));
    Object.setPrototypeOf(e, new.target.prototype);
    def(e, { [CE]: registry.get(name) });
    return e;
  }
  get localName() { return $.tag(this[I]); }
  get tagName() { const t = $.tag(this[I]); return this instanceof SVGElement ? t : t.toUpperCase(); }
  get namespaceURI() { return this instanceof SVGElement ? SVG : XHTML; }
  get prefix() { return null; }
  getAttribute(n) { return $.attr(this[I], str(n).toLowerCase()); }
  setAttribute(n, v) { n = str(n).toLowerCase(); const old = before(this, n); $.setAttr(this[I], n, str(v)); if (n.startsWith("on") && this[ON]) delete this[ON][n.slice(2)]; changedAttr(this, n, old); if (this[REACT]) this[REACT](n); }
  removeAttribute(n) { n = str(n).toLowerCase(); const old = before(this, n); if ($.attr(this[I], n) === null) return; $.removeAttr(this[I], n); changedAttr(this, n, old); }
  hasAttribute(n) { return $.attr(this[I], str(n).toLowerCase()) !== null; }
  toggleAttribute(n, on) { const has = this.hasAttribute(n); if (on === undefined) on = !has; if (on && !has) this.setAttribute(n, ""); if (!on && has) this.removeAttribute(n); return on; }
  getAttributeNS(_, n) { return this.getAttribute(str(n).replace(/^.*:/, "")) ?? this.getAttribute(n); }
  setAttributeNS(_, n, v) { this.setAttribute(n, v); }
  removeAttributeNS(_, n) { this.removeAttribute(n); }
  hasAttributeNS(_, n) { return this.hasAttribute(n); }
  getAttributeNames() { return $.attrs(this[I]); }
  hasAttributes() { return $.attrs(this[I]).length > 0; }
  getAttributeNode(n) { return this.hasAttribute(n) ? new Attr(this, str(n).toLowerCase()) : null; }
  get attributes() { const l = this.getAttributeNames().map(n => new Attr(this, n)); for (const a of l.slice()) if (!(a.name in l)) l[a.name] = a; l.item = i => l[i] || null; l.getNamedItem = n => l.find(a => a.name === n) || null; l.setNamedItem = a => this.setAttribute(a.name, a.value); l.removeNamedItem = n => this.removeAttribute(n); return l; }
  get classList() { return part(this, "classes", () => new DOMTokenList(this, "class")); } set classList(v) { this.className = v; }
  get innerHTML() { return $.html(this[I], false); }
  set innerHTML(v) {
    const to = this instanceof HTMLTemplateElement ? this.content : this;
    clear(to);
    const f = wrap($.parse(v === null ? "" : str(v), $.tag(this[I])));
    for (const i of $.special(f[I], "script")) def(wrap(i), { [STARTED]: true });
    place(to, f, null);
    if (this.tagName === "STYLE") $.touch();
  }
  get outerHTML() { return $.html(this[I], true); }
  set outerHTML(v) { const p = this.parentNode; if (!p) return; const f = wrap($.parse(str(v), p instanceof Element ? $.tag(p[I]) : "body")); place(p, f, this); take(this); }
  insertAdjacentHTML(where, html) {
    where = str(where).toLowerCase();
    const inside = where === "afterbegin" || where === "beforeend";
    const p = inside ? this : this.parentNode;
    if (!p) return;
    const f = wrap($.parse(str(html), p instanceof Element ? $.tag(p[I]) : "body"));
    for (const i of $.special(f[I], "script")) def(wrap(i), { [STARTED]: true });
    this.insertAdjacentElement(where, f);
  }
  insertAdjacentElement(where, n) {
    switch (str(where).toLowerCase()) {
      case "beforebegin": if (this.parentNode) place(this.parentNode, n, this); break;
      case "afterbegin": place(this, n, this.firstChild); break;
      case "beforeend": place(this, n, null); break;
      case "afterend": if (this.parentNode) place(this.parentNode, n, this.nextSibling); break;
      default: throw new DOMException("bad position", "SyntaxError");
    }
    return n;
  }
  insertAdjacentText(w, t) { this.insertAdjacentElement(w, document.createTextNode(t)); }
  matches(s) { const r = $.matches(this[I], str(s)); if (r === null) throw new DOMException(`'${s}' is not a valid selector.`, "SyntaxError"); return r; }
  webkitMatchesSelector(s) { return this.matches(s); }
  closest(s) { for (let e = this; e; e = e.parentElement) if (e.matches(s)) return e; return null; }
  getBoundingClientRect() {
    const r = size(this), s = r[4] ? [0, 0] : scrollPos();
    return new DOMRect(r[0] - s[0], r[1] - s[1], r[2], r[3]);
  }
  getClientRects() { const r = $.rect(this[I]); return r ? [this.getBoundingClientRect()] : []; }
  get clientWidth() { return this === document.documentElement ? windowSize()[0] : Math.round(size(this)[2] - edges(this, "left") - edges(this, "right")); }
  get clientHeight() { return this === document.documentElement ? windowSize()[1] : Math.round(size(this)[3] - edges(this, "top") - edges(this, "bottom")); }
  get clientTop() { return edges(this, "top"); } get clientLeft() { return edges(this, "left"); }
  get scrollWidth() { return this === document.documentElement || this === document.body ? Math.round($.pageSize()[0]) : this.clientWidth; }
  get scrollHeight() { return this === document.documentElement || this === document.body ? Math.round($.pageSize()[1]) : this.clientHeight; }
  get scrollTop() { return this === document.documentElement ? scrollPos()[1] : 0; } set scrollTop(v) { if (this === document.documentElement || this === document.body) $.scroll(scrollPos()[0], Number(v) || 0); }
  get scrollLeft() { return this === document.documentElement ? scrollPos()[0] : 0; } set scrollLeft(v) {}
  scrollIntoView(o) { const r = size(this); if (r[4]) return; const h = $.view()[1]; const where = typeof o === "object" && o ? o.block : o === false ? "end" : "start"; $.scroll(scrollPos()[0], where === "center" ? r[1] - (h - r[3]) / 2 : where === "end" ? r[1] + r[3] - h : r[1]); }
  scrollTo() {} scrollBy() {} scroll() {}
  animate() { const a = new EventTarget(); Object.assign(a, { playState: "finished", currentTime: 0, play: noop, pause: noop, cancel: noop, finish: noop, reverse: noop, finished: Promise.resolve(a), ready: Promise.resolve(a) }); setTimeout(() => { if (typeof a.onfinish === "function") call(a.onfinish, a, new Event("finish")); fire(a, new Event("finish")); }, 0); return a; }
  getAnimations() { return []; }
  checkVisibility() { return !!$.rect(this[I]); }
  setPointerCapture() {} releasePointerCapture() {} hasPointerCapture() { return false; }
  requestFullscreen() { return Promise.reject(new TypeError("fullscreen is not available")); }
  get shadowRoot() { const s = this[SHADOW]; return s && s.mode === "open" ? s : null; }
  attachShadow(o) { const s = Object.setPrototypeOf(document.createDocumentFragment(), ShadowRoot.prototype); def(s, { host: this, mode: o && o.mode || "open", delegatesFocus: false, slotAssignment: "named" }); def(this, { [SHADOW]: s }); return s; }
  get assignedSlot() { return null; }
  get part() { return new DOMTokenList(this, "part"); }
}
const REACT = Symbol("react");
const edges = (e, side) => parseFloat($.css(e[I], "border-" + side + "-width")) || 0;
def(Element.prototype, childMethods); def(Element.prototype, besides);

const full = v => $.resolve(v === null ? "" : v);
const text = (p, a = p.toLowerCase(), d = "") => ({ get [p]() { const v = this.getAttribute(a); return v === null ? d : v; }, set [p](v) { this.setAttribute(a, v); } });
const link = (p, a = p) => ({ get [p]() { const v = this.getAttribute(a); return v === null ? "" : full(v); }, set [p](v) { this.setAttribute(a, v); } });
const flag = (p, a = p.toLowerCase()) => ({ get [p]() { return this.hasAttribute(a); }, set [p](v) { this.toggleAttribute(a, !!v); } });
const int = (p, d = 0, a = p.toLowerCase()) => ({ get [p]() { const v = parseInt(this.getAttribute(a), 10); return Number.isNaN(v) ? d : v; }, set [p](v) { this.setAttribute(a, v); } });
const props = (C, ...l) => l.forEach(o => def(C.prototype, o));
props(Element, text("id"), text("className", "class"), text("slot"));

class HTMLElement extends Element {
  get style() { return part(this, "style", () => styleOf(this)); } set style(v) { this.setAttribute("style", v); }
  get dataset() {
    return part(this, "data", () => { const e = this, a = k => "data-" + k.replace(/[A-Z]/g, c => "-" + c.toLowerCase());
      const keys = () => e.getAttributeNames().filter(n => n.startsWith("data-")).map(n => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase()));
      return new Proxy({}, {
        get: (t, k) => { if (typeof k !== "string") return t[k]; const v = e.getAttribute(a(k)); return v === null ? t[k] : v; },
        set: (t, k, v) => (e.setAttribute(a(k), v), true), deleteProperty: (t, k) => (e.removeAttribute(a(k)), true),
        has: (t, k) => typeof k === "string" && e.hasAttribute(a(k)), ownKeys: keys,
        getOwnPropertyDescriptor: (t, k) => { const v = typeof k === "string" ? e.getAttribute(a(k)) : null; return v === null ? undefined : { value: v, writable: true, enumerable: true, configurable: true }; } }); });
  }
  get innerText() { return $.css(this[I], "display") === "none" ? this.textContent : $.innerText(this[I]); }
  set innerText(v) { clear(this); str(v).split("\n").forEach((l, i) => { if (i) this.appendChild(document.createElement("br")); if (l) this.appendChild(document.createTextNode(l)); }); }
  get outerText() { return this.innerText; }
  get offsetWidth() { return Math.round(size(this)[2]); } get offsetHeight() { return Math.round(size(this)[3]); }
  get offsetParent() { if (!$.rect(this[I]) || this === document.body) return null; for (let p = this.parentElement; p; p = p.parentElement) if (p === document.body || $.css(p[I], "position") !== "static") return p; return null; }
  get offsetTop() { const p = this.offsetParent; return Math.round(size(this)[1] - (p && p !== document.body ? size(p)[1] : 0)); }
  get offsetLeft() { const p = this.offsetParent; return Math.round(size(this)[0] - (p && p !== document.body ? size(p)[0] : 0)); }
  get isContentEditable() { return false; }
  get contentEditable() { return this.getAttribute("contenteditable") || "inherit"; } set contentEditable(v) { this.setAttribute("contenteditable", v); }
  click() { const e = new PointerEvent("click", { bubbles: true, cancelable: true, composed: true }); clicked(this, e); }
  focus() { focusOn(this); }
  blur() { if (active === this) focusOn(null); }
  attachInternals() { return { setFormValue: noop, setValidity: noop, states: new Set() }; }
}
props(HTMLElement, text("title"), text("lang"), text("dir"), text("accessKey"), text("nonce"), text("role"), flag("hidden"), flag("inert"), flag("autofocus"), int("tabIndex", -1), flag("draggable"), handlers(COMMON));
for (const a of ["Label", "Hidden", "Expanded", "Checked", "Selected", "Disabled", "Live", "Current", "Controls"]) props(HTMLElement, { get ["aria" + a]() { return this.getAttribute("aria-" + a.toLowerCase()); }, set ["aria" + a](v) { if (v === null) this.removeAttribute("aria-" + a.toLowerCase()); else this.setAttribute("aria-" + a.toLowerCase(), v); } });
class SVGElement extends Element {
  get ownerSVGElement() { return this.closest("svg"); } getBBox() { const r = size(this); return new DOMRect(0, 0, r[2], r[3]); } getTotalLength() { return 0; }
  focus() {} blur() {}
}
for (const k of ["style", "dataset"]) Object.defineProperty(SVGElement.prototype, k, Object.getOwnPropertyDescriptor(HTMLElement.prototype, k));
props(SVGElement, handlers(COMMON), { get className() { const e = this; return { get baseVal() { return e.getAttribute("class") || ""; }, set baseVal(v) { e.setAttribute("class", v); } }; }, set className(v) { this.setAttribute("class", v); } });
const SVGTAGS = new Set("svg g path circle rect ellipse line polyline polygon use defs symbol lineargradient radialgradient stop clippath mask text tspan foreignobject image filter".split(" "));

const classes = {};
const element = (name, tags, Base = HTMLElement) => { const C = ({ [name]: class extends Base {} })[name]; for (const t of tags.split(" ")) if (t) classes[t] = C; expose({ [name]: C }); return C; };
function classOf(tag) { if (classes[tag] && Object.hasOwn(classes, tag)) return classes[tag]; if (SVGTAGS.has(tag)) return SVGElement; return tag.includes("-") || KNOWN.has(tag) ? HTMLElement : HTMLUnknownElement; }
const KNOWN = new Set("abbr address article aside b bdi bdo cite code dd dfn dt em figcaption figure footer header hgroup i kbd main mark nav noscript rp rt ruby s samp search section small strong sub summary sup u var wbr center tt big strike acronym font nobr".split(" "));
element("HTMLDivElement", "div"); element("HTMLSpanElement", "span"); element("HTMLParagraphElement", "p"); element("HTMLHeadingElement", "h1 h2 h3 h4 h5 h6");
element("HTMLUListElement", "ul"); element("HTMLOListElement", "ol"); element("HTMLLIElement", "li"); element("HTMLDListElement", "dl"); element("HTMLBRElement", "br"); element("HTMLHRElement", "hr");
element("HTMLHtmlElement", "html"); element("HTMLHeadElement", "head"); element("HTMLBodyElement", "body"); element("HTMLTitleElement", "title"); element("HTMLPreElement", "pre"); element("HTMLQuoteElement", "blockquote q");
element("HTMLFieldSetElement", "fieldset"); element("HTMLLegendElement", "legend"); element("HTMLPictureElement", "picture"); element("HTMLMapElement", "map"); element("HTMLDataListElement", "datalist"); element("HTMLTimeElement", "time"); element("HTMLMenuElement", "menu"); element("HTMLDataElement", "data"); element("HTMLModElement", "ins del"); element("HTMLMeterElement", "meter"); element("HTMLProgressElement", "progress");
const HTMLUnknownElement = element("HTMLUnknownElement", "");
const HTMLAnchorElement = element("HTMLAnchorElement", "a"), HTMLAreaElement = element("HTMLAreaElement", "area");
for (const C of [HTMLAnchorElement, HTMLAreaElement]) {
  props(C, link("href"), text("target"), text("rel"), text("download"), text("hreflang"), text("type"), text("referrerPolicy"), { get relList() { return new DOMTokenList(this, "rel"); }, toString() { return this.href; } });
  for (const k of ["protocol", "host", "hostname", "port", "pathname", "search", "hash", "origin", "username", "password"]) Object.defineProperty(C.prototype, k, { configurable: true, get() { const u = $.url(this.href, null); return u ? u[PARTS.indexOf(k)] : ""; }, set(v) { const u = new URL(this.href); u[k] = v; this.href = u.href; } });
}
props(HTMLAnchorElement, { get text() { return this.textContent; }, set text(v) { this.textContent = v; } });
const HTMLLinkElement = element("HTMLLinkElement", "link");
props(HTMLLinkElement, link("href"), text("rel"), text("media"), text("type"), text("as"), text("crossOrigin"), text("integrity"), flag("disabled"), { get relList() { const l = new DOMTokenList(this, "rel"); return new Proxy(l, { get: (t, k) => k === "supports" ? v => ["stylesheet", "preload", "modulepreload"].includes(v) : t[k] }); }, get sheet() { return sheetOf(this); } });
def(HTMLLinkElement.prototype, { [REACT](n) { if (n === "href" && this.isConnected && /\bstylesheet\b/i.test(this.rel)) linkSheet(this); } });
/// One that is there already will not be loaded again, but scripts wait for it.
function linkSheet(e) { if ($.sheet(e.href)) setTimeout(() => send(e, "load"), 0); }
const HTMLMetaElement = element("HTMLMetaElement", "meta"); props(HTMLMetaElement, text("name"), text("content"), text("httpEquiv", "http-equiv"), text("charset"));
element("HTMLBaseElement", "base"); props(global.HTMLBaseElement, link("href"));
const HTMLStyleElement = element("HTMLStyleElement", "style"); props(HTMLStyleElement, text("media"), text("type"), { get sheet() { return sheetOf(this); }, disabled: false });
const HTMLLabelElement = element("HTMLLabelElement", "label"); props(HTMLLabelElement, text("htmlFor", "for"), { get control() { return this.htmlFor ? document.getElementById(this.htmlFor) : this.querySelector("input,select,textarea,button"); } });
const HTMLTemplateElement = element("HTMLTemplateElement", "template");
const CONTENT = Symbol("content");
props(HTMLTemplateElement, { get content() { if (!this[CONTENT]) { const f = document.createDocumentFragment(); for (const k of $.kids(this[I])) $.insert(f[I], k, -1); def(this, { [CONTENT]: f }); } return this[CONTENT]; }, get innerHTML() { return $.html(this.content[I], false); }, set innerHTML(v) { const f = this.content; clear(f); place(f, wrap($.parse(str(v), "body")), null); },
  cloneNode(deep) { const c = document.createElement("template"); for (const n of this.getAttributeNames()) c.setAttribute(n, this.getAttribute(n)); if (deep) c.content.appendChild(this.content.cloneNode(true)); return c; } });
const HTMLSlotElement = element("HTMLSlotElement", "slot"); props(HTMLSlotElement, { assignedNodes() { return []; }, assignedElements() { return []; } });
const HTMLTableElement = element("HTMLTableElement", "table"), Section = element("HTMLTableSectionElement", "tbody thead tfoot"), Row = element("HTMLTableRowElement", "tr"), Cell = element("HTMLTableCellElement", "td th");
element("HTMLTableCaptionElement", "caption"); element("HTMLTableColElement", "col colgroup");
props(HTMLTableElement, { get rows() { return this.querySelectorAll("tr"); }, get tBodies() { return this.querySelectorAll("tbody"); }, get tHead() { return this.querySelector("thead"); }, insertRow(i = -1) { let b = this.querySelector("tbody"); if (!b) b = this.appendChild(document.createElement("tbody")); return b.insertRow(i); } });
props(Section, { get rows() { return this.querySelectorAll("tr"); }, insertRow(i = -1) { const r = document.createElement("tr"); this.insertBefore(r, i < 0 ? null : this.rows[i] || null); return r; }, deleteRow(i) { this.rows[i].remove(); } });
props(Row, { get cells() { return this.children; }, insertCell(i = -1) { const c = document.createElement("td"); this.insertBefore(c, i < 0 ? null : this.cells[i] || null); return c; }, get rowIndex() { const t = this.closest("table"); return t ? t.rows.indexOf(this) : -1; } });
props(Cell, int("colSpan", 1), int("rowSpan", 1), { get cellIndex() { return this.parentElement ? this.parentElement.children.indexOf(this) : -1; } });
const HTMLDetailsElement = element("HTMLDetailsElement", "details"); props(HTMLDetailsElement, flag("open"));
const HTMLDialogElement = element("HTMLDialogElement", "dialog"); props(HTMLDialogElement, flag("open"), { returnValue: "", show() { this.open = true; }, showModal() { this.open = true; }, close(v) { if (!this.open) return; this.open = false; if (v !== undefined) this.returnValue = str(v); send(this, "close"); } });
const HTMLIFrameElement = element("HTMLIFrameElement", "iframe"); props(HTMLIFrameElement, link("src"), text("name"), text("allow"), text("width"), text("height"), text("srcdoc"), text("loading"), { get contentWindow() { return null; }, get contentDocument() { return null; } });

// pictures
const HTMLImageElement = element("HTMLImageElement", "img");
const PICK = Symbol("picture");
props(HTMLImageElement, text("alt"), text("srcset"), text("sizes"), text("loading"), text("decoding"), text("crossOrigin"), text("useMap"), text("name"), text("fetchPriority"), text("referrerPolicy"), link("src"), {
  get width() { const r = $.rect(this[I]); return r ? Math.round(r[2]) : parseInt(this.getAttribute("width"), 10) || this.naturalWidth; }, set width(v) { this.setAttribute("width", v); },
  get height() { const r = $.rect(this[I]); return r ? Math.round(r[3]) : parseInt(this.getAttribute("height"), 10) || this.naturalHeight; }, set height(v) { this.setAttribute("height", v); },
  get currentSrc() { return $.source(this[I]) || ""; },
  get naturalWidth() { const p = $.picture(this[I]); return p ? p[0] : 0; }, get naturalHeight() { const p = $.picture(this[I]); return p ? p[1] : 0; },
  get complete() { return !this.currentSrc || $.picture(this[I]) !== null; },
  decode() { return this.complete ? Promise.resolve() : new Promise((y, n) => { this.addEventListener("load", y); this.addEventListener("error", () => n(new DOMException("The source image cannot be decoded.", "EncodingError"))); }); },
});
const waiting = new Map();        // pictures that scripts want to know about
def(HTMLImageElement.prototype, { [REACT](n) { if (n === "src" || n === "srcset") watchPicture(this); } });
function watchPicture(e) {
  const u = e.currentSrc;
  if (!u) return;
  if (!waiting.has(u)) waiting.set(u, new Set());
  waiting.get(u).add(e);
  if ($.wantPicture(u)) setTimeout(() => pictureDone(u, $.picture(e[I]) && $.picture(e[I])[0] > 0), 0);
}
function pictureDone(u, ok) {
  const all = waiting.get(u) || new Set();
  waiting.delete(u);
  for (const i of $.showing(u)) { const e = objects.get(i); if (e) all.add(e); }
  for (const e of all) send(e, ok ? "load" : "error");
}
class Image extends HTMLImageElement { constructor(w, h) { const e = document.createElement("img"); if (w !== undefined) e.width = w; if (h !== undefined) e.height = h; return e; } }
Object.defineProperty(Element, Symbol.hasInstance, { value(v) { return v !== null && typeof v === "object" && this.prototype.isPrototypeOf(v); } });
const HTMLSourceElement = element("HTMLSourceElement", "source"); props(HTMLSourceElement, link("src"), text("srcset"), text("type"), text("media"));
const HTMLCanvasElement = element("HTMLCanvasElement", "canvas"); props(HTMLCanvasElement, int("width", 300), int("height", 150), { getContext() { return null; }, toDataURL() { return "data:,"; }, toBlob(f) { setTimeout(f, 0, null); } });
const HTMLMediaElement = element("HTMLMediaElement", "");
// ------------------------------------------------------- video and sound

class TimeRanges { constructor(l) { def(this, { l }); } get length() { return this.l.length >> 1; } at(i) { if (!(i >= 0 && i * 2 < this.l.length)) throw new DOMException("The index is not in the allowed range.", "IndexSizeError"); return this.l[i]; } start(i) { return this.at(i * 2); } end(i) { this.at(i * 2); return this.l[i * 2 + 1]; } }
class MediaError { constructor(code, message) { this.code = code; this.message = message; } }
def(MediaError, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 }); def(MediaError.prototype, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 });
const MEDIA = Symbol("media"), FILMS = new Set();
const MOVIES = /^(video\/(mp4|x-m4v)|audio\/(mp4|x-m4a|m4a|mpeg|mp3|wav|x-wav|wave|aac|flac))$/, CODEC = /^(avc[13]\.|mp4a\.(40|67|69|6b)|mp3$|flac$|1$)/i;
let plays;
/// "", "maybe" or "probably" for the type of a file.
function playable(t) {
  const [kind, ...more] = str(t).split(";").map(s => s.trim());
  if (!MOVIES.test(kind.toLowerCase())) return "";
  if (plays === undefined) plays = $.streams('video/mp4; codecs="avc1.42E01E"');
  if (!plays) return "";
  const c = /codecs\s*=\s*"?([^"]*)/i.exec(more.join(";"));
  if (!c) return "maybe";
  const l = c[1].split(",").map(s => s.trim()).filter(Boolean);
  return l.every(k => CODEC.test(k) || $.streams(`${kind}; codecs="${k}"`)) ? "probably" : "";
}
const PLAYER = { tries: null, url: "", file: null, open: false, known: false, paused: true, muted: null, volume: 1, rate: 1, error: null, net: 0, want: null, waiting: null, source: null, stream: null, lost: false, last: null };
const media = e => { let m = e[MEDIA]; if (!m) { def(e, { [MEDIA]: { ...PLAYER, waiting: [] } }); m = e[MEDIA]; } if (m.muted === null) m.muted = e.hasAttribute("muted"); return m; };
const filmInfo = e => e[MEDIA] && e[MEDIA].open ? $.film(e[I]) : null;
const soon = (e, t) => setTimeout(() => send(e, t), 0);
/// What there is to play, best first.
function filmSources(e) {
  if (e[MEDIA] && e[MEDIA].stream) return [[e[MEDIA].stream, ""]];
  const s = e.getAttribute("src");
  if (s !== null) return s.trim() ? [[full(s.trim()), ""]] : [];
  return [...e.children].filter(c => c.localName === "source" && c.getAttribute("src")).map(c => [c.src, c.type]);
}
const canOpen = ([u, t]) => typeof u !== "string" || (t ? playable(t) !== "" : !/\.(webm|ogv|ogg|oga|opus|m3u8|mpd|mkv|avi|flv|ts)$/i.test(u.split(/[?#]/)[0]) && playable("video/mp4") !== "");
function filmClose(e) {
  const m = media(e);
  if (m.source) { const s = m.source; m.source = null; s.gone(); }
  if (m.open) { $.filmClose(e[I]); m.open = false; }
  m.known = false; FILMS.delete(e);
}
function filmStop(e, name, text) {
  for (const w of media(e).waiting.splice(0)) w[1](new DOMException(text, name));
}
/// Take the next source that may work. `false` if there is none.
function filmNext(e) {
  const m = media(e);
  filmClose(e);
  while (m.tries.length) {
    const s = m.tries.shift();
    if (!canOpen(s)) continue;
    // Only so many at a time: one that does nothing now can come back later.
    if (FILMS.size >= 10) for (const o of FILMS) if (o[MEDIA].paused && !o[MEDIA].source) { o[MEDIA].want = o.currentTime || null; filmClose(o); break; }
    const u = s[0], b = typeof u === "string" ? inline(u) : u;
    m.url = typeof u === "string" ? u : ""; m.net = 2; m.error = null;
    let ok;
    if (b instanceof MediaSource) { ok = b.readyState === "closed" && $.filmOpen(e[I], ""); if (ok) { m.source = b; b.film = e; } }
    else if (b) ok = $.filmOpen(e[I], "blob", b[BYTES], b.type || s[1] || "video/mp4");
    else ok = /^https?:/.test(u) && $.filmOpen(e[I], u);
    if (!ok) continue;
    m.open = true; FILMS.add(e);
    $.filmDo(e[I], "muted", m.muted ? 1 : 0); $.filmDo(e[I], "volume", m.volume);
    if (e.loop) $.filmDo(e[I], "repeat", 1);
    if (m.rate !== 1) $.filmDo(e[I], "rate", m.rate);
    if (m.want !== null) $.filmDo(e[I], "seek", m.want);
    if (!m.paused) $.filmDo(e[I], "play");
    return true;
  }
  return false;
}
function filmFailed(e, code) {
  const m = media(e), had = m.known;
  if (!had && m.tries && m.tries.length && filmNext(e)) return;
  m.error = new MediaError(had ? code || 3 : 4, "This cannot be played."); m.net = 3; m.lost = true;
  const user = m.open;
  // The other engine knows more formats.
  if (user) $.filmLost(e[I]); else $.played();
  filmClose(e);
  m.paused = true;
  filmStop(e, "NotSupportedError", "The element has no supported sources.");
  soon(e, "error");
}
/// As `load()`, but `quiet` if nothing was there before.
function filmLoad(e, quiet) {
  const m = media(e);
  if (m.open || m.url) { filmClose(e); if (!quiet) soon(e, "emptied"); }
  filmStop(e, "AbortError", "The play() request was interrupted by a new load request.");
  m.url = ""; m.error = null; m.lost = false; m.want = null; m.net = 0;
  if (!quiet) m.paused = true;
  m.tries = filmSources(e);
  if (!m.tries.length) { m.tries = null; return; }
  m.net = 3;
  const alone = e.autoplay && (m.muted || $.touched());
  if (alone && m.paused) { m.paused = false; soon(e, "play"); }
  if (m.paused && e.preload === "none" && typeof m.tries[0][0] === "string" && !(inline(m.tries[0][0]) instanceof MediaSource)) { m.net = 1; return; }
  soon(e, "loadstart");
  if (!filmNext(e)) filmFailed(e);
}
/// A video of the page that no script has touched.
function filmSeen(e) { if (e && e instanceof HTMLMediaElement && !media(e).url && !media(e).tries && (e.controls || e.autoplay)) filmLoad(e, true); }
const FILM_NEWS = { 2: "progress", 7: "stalled", 10: "loadedmetadata", 11: "loadeddata", 12: "waiting", 13: "playing", 14: "canplay", 15: "canplaythrough", 16: "seeking", 17: "seeked", 18: "timeupdate", 19: "ended", 21: "durationchange" };
/// News from a player.
function filmEvent(id, n) {
  const e = objects.get(id);
  if (n === 0) { filmSeen(wrap(id)); return; }
  const m = e && e[MEDIA];
  if (!m || !m.open) return;
  if (n >= 10000) { const b = m.source && m.source.all[Math.floor((n - 10000) / 10)]; if (b) b.heard(n % 10); return; }
  if (n === 9000) { if (m.source) m.source.opened(); return; }
  if (n === 5) { filmFailed(e); return; }
  if (n === 10) { m.known = true; m.want = null; m.net = 1; send(e, "durationchange"); if (e instanceof HTMLVideoElement) send(e, "resize"); }
  if (n === 17) m.want = null;
  if (n === 13) for (const w of m.waiting.splice(0)) w[0]();
  if (n === 19) { send(e, "timeupdate"); m.paused = true; send(e, "pause"); }
  if (FILM_NEWS[n]) send(e, FILM_NEWS[n]);
}
def(HTMLMediaElement.prototype, { [REACT](n) { if (n === "src") filmLoad(this); else if (n === "loop") { if (this[MEDIA] && this[MEDIA].open) $.filmDo(this[I], "repeat", 1); } else if (n === "autoplay" && this[MEDIA] && this[MEDIA].tries && this[MEDIA].paused && (this.muted || $.touched())) this.play().catch(noop); } });
def(HTMLSourceElement.prototype, { [REACT](n) { const p = this.parentElement; if (n === "src" && p instanceof HTMLMediaElement && !media(p).url && !p.hasAttribute("src")) filmLoad(p, true); } });
def(HTMLMediaElement, { HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4, NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3 });
props(HTMLMediaElement, link("src"), text("preload"), flag("autoplay"), flag("loop"), flag("controls"), flag("defaultMuted", "muted"), text("crossOrigin"), { defaultPlaybackRate: 1, preservesPitch: true, disableRemotePlayback: false, mediaKeys: null, textTracks: Object.assign(new EventTarget(), { length: 0, getTrackById: () => null }),
  HAVE_NOTHING: 0, HAVE_METADATA: 1, HAVE_CURRENT_DATA: 2, HAVE_FUTURE_DATA: 3, HAVE_ENOUGH_DATA: 4, NETWORK_EMPTY: 0, NETWORK_IDLE: 1, NETWORK_LOADING: 2, NETWORK_NO_SOURCE: 3,
  get currentSrc() { return media(this).url; }, get error() { return media(this).error; }, get networkState() { return media(this).net; }, get paused() { return media(this).paused; },
  get srcObject() { return media(this).stream; }, set srcObject(v) { media(this).stream = v; filmLoad(this); },
  get readyState() { const i = filmInfo(this); return i && media(this).known ? Math.max(1, i[4]) : 0; }, get duration() { const i = filmInfo(this); return i && media(this).known ? i[1] : NaN; },
  get ended() { const i = filmInfo(this); return !!i && !!i[5]; }, get seeking() { const i = filmInfo(this); return !!i && !!i[6]; },
  get currentTime() { const m = media(this); if (m.want !== null) return m.want; const i = filmInfo(this); return i ? i[0] : 0; },
  set currentTime(v) { v = Number(v); if (!Number.isFinite(v)) throw new TypeError("The provided double value is non-finite."); const m = media(this), d = this.duration; v = Math.max(0, d > 0 ? Math.min(v, d) : v); m.want = v; if (m.open) $.filmDo(this[I], "seek", v); },
  fastSeek(v) { this.currentTime = v; },
  get buffered() { return new TimeRanges(media(this).open ? $.filmRanges(this[I], -1) : []); }, get seekable() { const d = this.duration; return new TimeRanges(d > 0 && d < Infinity ? [0, d] : d === Infinity ? this.buffered.l : []); }, get played() { const t = this.currentTime; return new TimeRanges(t > 0 ? [0, t] : []); },
  get muted() { return media(this).muted; }, set muted(v) { const m = media(this); v = !!v; if (v === m.muted) return; m.muted = v; if (m.open) $.filmDo(this[I], "muted", v ? 1 : 0); soon(this, "volumechange"); if (!v && !m.paused && !$.touched()) this.pause(); },
  get volume() { return media(this).volume; }, set volume(v) { v = Number(v); if (!(v >= 0 && v <= 1)) throw new DOMException("The volume provided is outside the range [0, 1].", "IndexSizeError"); const m = media(this); if (v === m.volume) return; m.volume = v; if (m.open) $.filmDo(this[I], "volume", v); soon(this, "volumechange"); },
  get playbackRate() { return media(this).rate; }, set playbackRate(v) { v = Number(v); if (!(v >= 0 && v <= 16)) throw new DOMException("The provided playback rate is not supported.", "NotSupportedError"); const m = media(this); if (v === m.rate) return; m.rate = v; if (m.open) $.filmDo(this[I], "rate", v); soon(this, "ratechange"); },
  play() {
    const m = media(this);
    if (!m.muted && m.volume > 0 && !$.touched()) return Promise.reject(new DOMException("play() failed because the user didn't interact with the document first.", "NotAllowedError"));
    if (m.lost) { $.played(); return Promise.reject(new DOMException("The element has no supported sources.", "NotSupportedError")); }
    const p = new Promise((y, n) => m.waiting.push([y, n])), was = m.paused;
    m.paused = false;
    if (was) { soon(this, "play"); if (this.ended) this.currentTime = 0; }
    if (!m.open) {
      const t = m.want; m.tries = filmSources(this);
      if (!m.tries.length && !m.url) { m.paused = true; filmStop(this, "NotSupportedError", "The element has no supported sources."); $.played(); return p; }
      m.want = t; soon(this, "loadstart");
      if (!filmNext(this)) filmFailed(this);
    } else { $.filmDo(this[I], "play"); if (!was) { const i = filmInfo(this); if (i && i[4] > 2) for (const w of m.waiting.splice(0)) w[0](); } }
    return p;
  },
  pause() { const m = media(this); if (m.paused) return; m.paused = true; if (m.open) $.filmDo(this[I], "pause"); filmStop(this, "AbortError", "The play() request was interrupted by a call to pause()."); setTimeout(() => { send(this, "timeupdate"); send(this, "pause"); }, 0); },
  load() { filmLoad(this); }, canPlayType(t) { return playable(t); }, addTextTrack() { return Object.assign(new EventTarget(), { cues: [], activeCues: [], mode: "disabled", addCue: noop, removeCue: noop }); }, setMediaKeys() { return Promise.reject(new DOMException("", "NotSupportedError")); } });
const HTMLVideoElement = element("HTMLVideoElement", "video", HTMLMediaElement); props(HTMLVideoElement, link("poster"), int("width"), int("height"), flag("playsInline"), { get videoWidth() { const i = filmInfo(this); return i ? i[2] : 0; }, get videoHeight() { const i = filmInfo(this); return i ? i[3] : 0; }, getVideoPlaybackQuality() { return { creationTime: now(), totalVideoFrames: Math.round(this.currentTime * 30), droppedVideoFrames: 0, corruptedVideoFrames: 0 }; } });
const HTMLAudioElement = element("HTMLAudioElement", "audio", HTMLMediaElement);
class Audio { constructor(u) { const e = document.createElement("audio"); if (u) e.src = u; return e; } }

class SourceBuffer extends EventTarget {
  constructor(s, n, type) { super(); this.updating = false; this.mode = "segments"; def(this, { s, n, type, offset: 0, from: 0, to: Infinity, job: 0 }); }
  get film() { const s = this.s, e = s && s.film; return e && media(e).source === s ? e[I] : -1; }
  check() { if (!this.s || this.film < 0) throw new DOMException("This SourceBuffer has been removed from the parent media source.", "InvalidStateError"); if (this.updating) throw new DOMException("This SourceBuffer is still processing an append or remove operation.", "InvalidStateError"); }
  ask(what, x = 0, y = 0) { return $.bufferDo(this.film, this.n, what, x, y); }
  get buffered() { if (!this.s) throw new DOMException("", "InvalidStateError"); return new TimeRanges(this.film < 0 ? [] : $.filmRanges(this.film, this.n)); }
  get timestampOffset() { return this.offset; } set timestampOffset(v) { this.check(); this.offset = Number(v); this.ask("offset", this.offset); }
  get appendWindowStart() { return this.from; } set appendWindowStart(v) { this.check(); this.from = Number(v); this.ask("start", this.from); }
  get appendWindowEnd() { return this.to; } set appendWindowEnd(v) { this.check(); this.to = Number(v); this.ask("end", this.to); }
  begin() { if (this.s.readyState === "ended") { this.s.readyState = "open"; soon(this.s, "sourceopen"); } this.updating = true; this.job++; soon(this, "updatestart"); }
  appendBuffer(d) { this.check(); const b = bytesOf(d); this.begin(); if (!b.length) { const j = this.job; setTimeout(() => { if (j === this.job) this.heard(1); }, 0); } else if (!$.bufferFill(this.film, this.n, b)) { this.updating = false; throw new DOMException("The SourceBuffer is full, and cannot free space to append additional buffers.", "QuotaExceededError"); } }
  remove(a, b) { this.check(); this.begin(); if (!this.ask("remove", Number(a), Math.min(Number(b), 1e9))) { const j = this.job; setTimeout(() => { if (j === this.job) this.heard(1); }, 0); } }
  abort() { if (this.film < 0) return; const was = this.updating; this.updating = false; this.job++; this.ask("abort"); this.from = 0; this.to = Infinity; if (was) { soon(this, "abort"); soon(this, "updateend"); } }
  heard(what) { if (!this.updating) return; this.updating = false; send(this, what === 2 ? "error" : "update"); send(this, "updateend"); }
}
props(SourceBuffer, handlers(["updatestart", "update", "updateend", "error", "abort"]));
class SourceBufferList extends EventTarget { constructor(l) { super(); def(this, { l }); } get length() { return this.l.length; } [Symbol.iterator]() { return this.l[Symbol.iterator](); } }
for (let i = 0; i < 8; i++) Object.defineProperty(SourceBufferList.prototype, i, { get() { return this.l[i]; }, configurable: true });
props(SourceBufferList, handlers(["addsourcebuffer", "removesourcebuffer"]));
class MediaSource extends EventTarget {
  constructor() { super(); this.readyState = "closed"; def(this, { all: [], list: [], film: null, long: NaN }); this.sourceBuffers = new SourceBufferList(this.list); this.activeSourceBuffers = this.sourceBuffers; }
  static isTypeSupported(t) { t = str(t); return /^(video|audio)\/(mp4|webm)\b/i.test(t) && $.streams(t); } static get canConstructInDedicatedWorker() { return false; }
  get duration() { if (this.readyState === "closed") return NaN; const i = this.film && filmInfo(this.film); return i && Number.isFinite(i[1]) ? i[1] : this.long; }
  set duration(v) { v = Number(v); if (!(v >= 0)) throw new TypeError("The duration provided is negative or NaN."); if (this.readyState !== "open" || this.list.some(b => b.updating)) throw new DOMException("The MediaSource's readyState is not 'open'.", "InvalidStateError"); if (v === this.long) return; this.long = v; $.filmDo(this.film[I], "length", v); }
  opened() { if (this.readyState !== "closed") return; this.readyState = "open"; send(this, "sourceopen"); }
  gone() { this.readyState = "closed"; this.film = null; this.long = NaN; for (const b of this.list.splice(0)) { b.updating = false; b.s = null; } this.all.length = 0; soon(this, "sourceclose"); }
  addSourceBuffer(t) {
    if (!MediaSource.isTypeSupported(t)) throw new DOMException("The type provided ('" + t + "') is unsupported.", "NotSupportedError");
    if (this.readyState !== "open") throw new DOMException("The MediaSource's readyState is not 'open'.", "InvalidStateError");
    const n = $.bufferAdd(this.film[I], str(t));
    if (n < 0) throw new DOMException("This MediaSource has reached the limit of SourceBuffer objects it can handle.", "QuotaExceededError");
    const b = new SourceBuffer(this, n, t); this.all[n] = b; this.list.push(b); soon(this.sourceBuffers, "addsourcebuffer"); return b;
  }
  removeSourceBuffer(b) { const i = this.list.indexOf(b); if (i < 0) throw new DOMException("", "NotFoundError"); if (b.updating) b.abort(); b.ask("drop"); this.list.splice(i, 1); b.s = null; soon(this.sourceBuffers, "removesourcebuffer"); }
  endOfStream(why) { if (this.readyState !== "open" || this.list.some(b => b.updating)) throw new DOMException("The MediaSource's readyState is not 'open'.", "InvalidStateError"); this.readyState = "ended"; $.filmDo(this.film[I], "end", why ? 1 : 0); soon(this, "sourceended"); }
  setLiveSeekableRange() {} clearLiveSeekableRange() {}
}
props(MediaSource, handlers(["sourceopen", "sourceended", "sourceclose"]));

/// The buttons of a player: `true` if the mouse was meant for them.
let grabbed = null;
function grip(type, e, x, y) {
  const hold = grabbed;
  if (!hold && type === "down" && e instanceof HTMLMediaElement && e.controls) {
    const g = $.grip(e[I], x, y, "");
    if (!g) return false;
    grabbed = { e, name: g[0], at: 0 };
    if (g[0] === "play") toggleFilm(e); else if (g[0] === "mute") { if (!e.muted && e.volume === 0) e.volume = 1; else e.muted = !e.muted; } else useGrip(grabbed, g[1]);
    return true;
  }
  if (!hold) return false;
  const g = hold.name === "time" || hold.name === "volume" ? $.grip(hold.e[I], x, y, hold.name) : null;
  if (type === "up") grabbed = null;
  // A player cannot jump as fast as the mouse moves.
  if (g && (type === "up" ? g[1] !== hold.last : hold.name === "volume" || now() - hold.at > 200)) useGrip(hold, g[1]);
  return true;
}
function useGrip(h, v) {
  h.at = now(); h.last = v;
  if (h.name === "volume") { h.e.muted = false; h.e.volume = Math.round(v * 100) / 100; }
  else if (h.name === "time") { const d = h.e.duration; if (d > 0 && d < Infinity) h.e.currentTime = v * d; }
}
function toggleFilm(e) { if (media(e).paused || e.ended) e.play().catch(noop); else e.pause(); }

// style sheets made by scripts
class CSSStyleSheet {
  constructor() { this.cssRules = []; this.disabled = false; }
  get rules() { return this.cssRules; }
  insertRule(r, i = 0) { this.cssRules.splice(i, 0, { cssText: str(r), type: 1, selectorText: str(r).split("{")[0].trim(), style: {} }); this.flush(); return i; }
  addRule(s, r, i) { this.insertRule(`${s}{${r}}`, i === undefined ? this.cssRules.length : i); return -1; }
  deleteRule(i) { this.cssRules.splice(i, 1); this.flush(); }
  replaceSync(t) { this.cssRules = [{ cssText: str(t), type: 1, style: {} }]; this.flush(); }
  replace(t) { this.replaceSync(t); return Promise.resolve(this); }
  flush() { if (this.ownerNode) $.extra(this.ownerNode[I], this.cssRules.map(r => r.cssText).join("\n")); else if (adopted.includes(this)) setAdopted(); }
}
const sheetOf = e => e.isConnected ? part(e, "sheet", () => { const s = new CSSStyleSheet(); def(s, { ownerNode: e }); return s; }) : null;
let adopted = [];
const setAdopted = () => $.extra(0, adopted.flatMap(s => s.cssRules.map(r => r.cssText)).join("\n"));

// ------------------------------------------------------------------- forms

const HTMLFormElement = element("HTMLFormElement", "form");
const field = (C, ...l) => props(C, text("name"), flag("disabled"), flag("required"), flag("autofocus"), { get form() { const f = this.getAttribute("form"); return f ? document.getElementById(f) : this.closest("form"); }, get labels() { const l = this.id ? [...document.querySelectorAll(`label[for="${CSS.escape(this.id)}"]`)] : []; const c = this.closest("label"); return c ? [...l, c] : l; },
  get validity() { const v = this.checkValidityNow(); return { valid: !v, valueMissing: v === "missing", customError: v === "custom", typeMismatch: v === "type" }; }, get validationMessage() { return this[BAD] || (this.checkValidityNow() ? "Please fill in this field." : ""); }, get willValidate() { return !this.disabled; },
  setCustomValidity(m) { def(this, { [BAD]: str(m) }); }, checkValidity() { const ok = !this.checkValidityNow(); if (!ok) send(this, "invalid", { cancelable: true }); return ok; }, reportValidity() { const ok = this.checkValidity(); if (!ok) this.focus(); return ok; },
  checkValidityNow() { if (this.disabled) return ""; if (this[BAD]) return "custom"; if (this.required && (/checkbox|radio/.test(this.type) ? !(this.type === "radio" && this.name && this.form ? this.form.querySelectorAll(`input[type=radio][name="${CSS.escape(this.name)}"]`).some(r => r.checked) : this.checked) : !this.value)) return "missing"; if (this.type === "email" && this.value && !/^[^\s@]+@[^\s@]+$/.test(this.value)) return "type"; return ""; } }, ...l);
const BAD = Symbol("bad");
const HTMLInputElement = element("HTMLInputElement", "input"), HTMLTextAreaElement = element("HTMLTextAreaElement", "textarea"), HTMLSelectElement = element("HTMLSelectElement", "select"), HTMLOptionElement = element("HTMLOptionElement", "option"), HTMLButtonElement = element("HTMLButtonElement", "button");
element("HTMLOptGroupElement", "optgroup"); element("HTMLOutputElement", "output"); props(global.HTMLOptGroupElement, text("label"), flag("disabled"));
const typed = {
  get value() { return $.value(this[I]); }, set value(v) { const t = v === null ? "" : str(v); $.setValue(this[I], t); this[SEL] = [t.length, t.length]; if (active === this) $.caret(this[I], t.length); },
  get selectionStart() { return this[SEL] ? this[SEL][0] : this.value.length; }, set selectionStart(v) { this.setSelectionRange(v, Math.max(v, this.selectionEnd)); },
  get selectionEnd() { return this[SEL] ? this[SEL][1] : this.value.length; }, set selectionEnd(v) { this.setSelectionRange(Math.min(v, this.selectionStart), v); },
  selectionDirection: "none",
  setSelectionRange(a, b) { const n = this.value.length; this[SEL] = [Math.min(a, n), Math.min(b, n)]; if (active === this) $.caret(this[I], this[SEL][1]); },
  select() { this.setSelectionRange(0, this.value.length); },
  setRangeText(t, a = this.selectionStart, b = this.selectionEnd) { const v = this.value; this.value = v.slice(0, a) + t + v.slice(b); },
};
field(HTMLInputElement, typed, { get value() { const v = $.value(this[I]); return v === "" && /^(checkbox|radio)$/.test(this.type) && !this.hasAttribute("value") ? "on" : v; }, set value(v) { Object.getOwnPropertyDescriptor(typed, "value").set.call(this, v); } },
  text("defaultValue", "value"), text("placeholder"), text("pattern"), text("min"), text("max"), text("step"), text("autocomplete"), text("accept"), text("inputMode"), text("size"), link("src"), text("alt"), int("maxLength", -1), flag("readOnly"), flag("multiple"), flag("defaultChecked", "checked"), {
  get type() { const t = (this.getAttribute("type") || "text").toLowerCase(); return t; }, set type(v) { this.setAttribute("type", v); },
  get checked() { return $.checked(this[I]); }, set checked(v) { check(this, !!v); }, indeterminate: false, files: null, list: null,
  get valueAsNumber() { return this.value === "" ? NaN : Number(this.value); }, set valueAsNumber(v) { this.value = v; }, stepUp() { this.value = (Number(this.value) || 0) + 1; }, stepDown() { this.value = (Number(this.value) || 0) - 1; } });
field(HTMLTextAreaElement, typed, text("placeholder"), int("rows", 2), int("cols", 20), int("maxLength", -1), flag("readOnly"), { type: "textarea", get defaultValue() { return this.textContent; }, set defaultValue(v) { this.textContent = v; } });
field(HTMLButtonElement, text("value"), { get type() { const t = (this.getAttribute("type") || "").toLowerCase(); return t === "button" || t === "reset" ? t : "submit"; }, set type(v) { this.setAttribute("type", v); } });
props(HTMLOptionElement, flag("disabled"), flag("defaultSelected", "selected"), text("label"), { get value() { return $.value(this[I]); }, set value(v) { this.setAttribute("value", v); }, get text() { return this.textContent.trim().replace(/\s+/g, " "); }, set text(v) { this.textContent = v; }, get selected() { const s = this.closest("select"); return s && !s.multiple ? $.picked(s[I]) === this[I] : $.checked(this[I]); }, set selected(v) { const s = this.closest("select"); if (v && s && !s.multiple) for (const o of s.options) $.check(o[I], false); $.check(this[I], !!v); }, get index() { const s = this.closest("select"); return s ? s.options.indexOf(this) : 0; }, get form() { const s = this.closest("select"); return s ? s.form : null; } });
field(HTMLSelectElement, flag("multiple"), int("size"), { get type() { return this.multiple ? "select-multiple" : "select-one"; }, get options() { const l = listOf($.options(this[I]), HTMLCollection); const s = this; l.add = (o, b) => s.add(o, b); return l; }, get length() { return $.options(this[I]).length; }, set length(n) { for (const o of this.options.slice(n)) o.remove(); },
  get selectedIndex() { const p = $.picked(this[I]); return p < 0 ? -1 : $.options(this[I]).indexOf(p); }, set selectedIndex(i) { const l = $.options(this[I]); l.forEach((o, k) => $.check(o, k === i)); },
  get value() { return $.value(this[I]); }, set value(v) { const l = this.options; const i = l.findIndex(o => o.value === str(v)); this.selectedIndex = i; }, get selectedOptions() { return listOf(this.options.filter(o => o.selected).map(o => o[I]), HTMLCollection); }, add(o, b) { this.insertBefore(o, typeof b === "number" ? this.options[b] || null : b || null); }, item(i) { return this.options[i] || null; }, remove(i) { if (i === undefined) take(this); else if (this.options[i]) this.options[i].remove(); } });
function Option(t = "", v, d, s) { const o = document.createElement("option"); o.textContent = t; if (v !== undefined) o.value = v; if (d) o.defaultSelected = true; if (s) o.selected = true; return o; }
Option.prototype = HTMLOptionElement.prototype;
function check(e, on) {
  if (on && e.type === "radio" && e.name) for (const r of (e.form || document).querySelectorAll(`input[type=radio][name="${CSS.escape(e.name)}"]`)) if (r !== e && r.form === e.form) $.check(r[I], false);
  $.check(e[I], on);
}
props(HTMLFormElement, text("name"), text("target"), text("acceptCharset", "accept-charset"), text("autocomplete"), flag("noValidate"), {
  get action() { return full(this.getAttribute("action") || $.address()); }, set action(v) { this.setAttribute("action", v); },
  get method() { return (this.getAttribute("method") || "get").toLowerCase() === "post" ? "post" : "get"; }, set method(v) { this.setAttribute("method", v); },
  get enctype() { return this.getAttribute("enctype") || "application/x-www-form-urlencoded"; }, set enctype(v) { this.setAttribute("enctype", v); },
  get elements() { const l = new HTMLCollection(); for (const e of document.querySelectorAll("input,select,textarea,button,output,fieldset")) if (e.form === this || e.closest("form") === this) { l.push(e); } if (!this.isConnected) for (const e of this.querySelectorAll("input,select,textarea,button")) l.push(e); for (const e of l.slice()) for (const k of [e.name, e.id]) if (k && !(k in l)) l[k] = e; return l; },
  get length() { return this.elements.length; }, checkValidity() { return this.elements.filter(e => e.checkValidity && !e.checkValidity()).length === 0; }, reportValidity() { const bad = this.elements.find(e => e.checkValidity && !e.checkValidity()); if (bad) bad.focus(); return !bad; },
  reset() { if (!send(this, "reset", { bubbles: true, cancelable: true })) return; for (const e of this.elements) $.resetField(e[I]); },
  submit() { go(this, null); }, requestSubmit(b) { submit(this, b || null); } });
function submit(f, by) {
  if (!f.isConnected) return;
  if (!f.noValidate && !(by && by.hasAttribute("formnovalidate")) && !f.reportValidity()) return;
  if (send(f, "submit", { bubbles: true, cancelable: true, submitter: by }, SubmitEvent)) go(f, by);
}
function go(f, by) {
  const data = new FormData(f, by);
  const method = (by && by.getAttribute("formmethod") || f.method).toLowerCase(), to = by && by.hasAttribute("formaction") ? full(by.getAttribute("formaction")) : f.action;
  const target = by && by.getAttribute("formtarget") || f.target;
  const query = new URLSearchParams([...data].map(([k, v]) => [k, typeof v === "string" ? v : v.name])).toString();
  if (/^javascript:/i.test(to)) { call(() => $.eval(decodeURIComponent(to.slice(11)), "")); return; }
  if (method === "post") {
    if (f.enctype === "multipart/form-data") { const b = multipart(data); $.go(to, "POST", b.type, b.bytes, target === "_blank"); }
    else $.go(to, "POST", "application/x-www-form-urlencoded", new TextEncoder().encode(query), target === "_blank");
  } else { const u = new URL(to); u.search = query; $.go(u.href, "", "", null, target === "_blank"); }
}
class File_ {}
class FormData {
  constructor(f, by) {
    def(this, { l: [] });
    if (!f) return;
    for (const e of f.elements) {
      if (!e.name || e.disabled || e.closest("fieldset[disabled]")) continue;
      if (e instanceof HTMLSelectElement) { for (const o of e.options) if (o.selected && !o.disabled) this.append(e.name, o.value); continue; }
      const t = e.type;
      if (t === "submit" || t === "image" || t === "button" || t === "reset") { if (e === by && t !== "button") this.append(e.name, e.value); continue; }
      if ((t === "checkbox" || t === "radio") && !e.checked) continue;
      if (t === "file") { this.append(e.name, new File([], "")); continue; }
      if ("value" in e) this.append(e.name, e.value);
    }
  }
  append(k, v, n) { this.l.push([str(k), v instanceof Blob ? (v instanceof File ? v : new File([v], n || "blob", { type: v.type })) : str(v)]); }
  set(k, v, n) { const i = this.l.findIndex(e => e[0] === str(k)); this.delete(k); this.append(k, v, n); if (i >= 0) this.l.splice(i, 0, this.l.pop()); }
  get(k) { const e = this.l.find(e => e[0] === str(k)); return e ? e[1] : null; } getAll(k) { return this.l.filter(e => e[0] === str(k)).map(e => e[1]); } has(k) { return this.l.some(e => e[0] === str(k)); } delete(k) { const l = this.l.filter(e => e[0] !== str(k)); this.l.length = 0; this.l.push(...l); }
  forEach(f, t) { for (const [k, v] of this.l) f.call(t, v, k, this); } entries() { return this.l.map(e => e.slice())[Symbol.iterator](); } keys() { return this.l.map(e => e[0])[Symbol.iterator](); } values() { return this.l.map(e => e[1])[Symbol.iterator](); } [Symbol.iterator]() { return this.entries(); }
}
function multipart(d) {
  const mark = "----Peramban" + Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2), enc = new TextEncoder(), q = s => s.replace(/\r?\n/g, "%0D%0A").replace(/"/g, "%22"), out = [];
  for (const [k, v] of d) { if (typeof v === "string") out.push(enc.encode(`--${mark}\r\nContent-Disposition: form-data; name="${q(k)}"\r\n\r\n${v}\r\n`)); else out.push(enc.encode(`--${mark}\r\nContent-Disposition: form-data; name="${q(k)}"; filename="${q(v.name)}"\r\nContent-Type: ${v.type || "application/octet-stream"}\r\n\r\n`), v[BYTES], enc.encode("\r\n")); }
  out.push(enc.encode(`--${mark}--\r\n`));
  return { type: "multipart/form-data; boundary=" + mark, bytes: join(out) };
}
const join = l => { let n = 0; for (const b of l) n += b.length; const o = new Uint8Array(n); n = 0; for (const b of l) { o.set(b, n); n += b.length; } return o; };

// ----------------------------------------------------------- what users do

let active = null;
const TYPING = /^(text|search|email|url|tel|password|number|date|time|month|week|datetime-local)$/;
const typesIn = e => e instanceof HTMLTextAreaElement || e instanceof HTMLInputElement && (TYPING.test(e.type) || !/^(checkbox|radio|button|submit|reset|image|file|range|color|hidden)$/.test(e.type));
const canFocus = e => e instanceof HTMLElement && !e.disabled && (e.matches("input:not([type=hidden]),select,textarea,button,a[href],summary,iframe") || e.hasAttribute("tabindex") || e.hasAttribute("contenteditable"));
function focusOn(e) {
  if (e === active || (e && !canFocus(e))) return;
  const old = active;
  active = e;
  if (old) {
    if (old[WAS] !== undefined && old[WAS] !== old.value) send(old, "change", { bubbles: true });
    send(old, "blur", { relatedTarget: e }, FocusEvent); send(old, "focusout", { relatedTarget: e, bubbles: true }, FocusEvent);
  }
  if (active !== e) return;
  if (e) { if (typesIn(e)) { def(e, { [WAS]: e.value }); } send(e, "focus", { relatedTarget: old }, FocusEvent); send(e, "focusin", { relatedTarget: old, bubbles: true }, FocusEvent); }
  if (active === e) { if (e && typesIn(e) && !e.readOnly) $.caret(e[I], e.selectionEnd); else $.caret(-1, 0); }
}
const WAS = Symbol("was");

/// Send a click and do what the element does by itself.
function clicked(e, ev) {
  const box = e.closest("input[type=checkbox],input[type=radio]");
  const was = box && !box.disabled ? box.checked : null;
  let undo = null;
  if (was !== null) {
    if (box.type === "radio") { const on = (box.form || document).querySelectorAll("input[type=radio]").find(r => r.name === box.name && r.checked); undo = () => { check(box, was); if (on) check(on, true); }; check(box, true); }
    else { undo = () => check(box, was); check(box, !was); }
  }
  const b = e.closest("button,input,select,textarea");
  if (b && b.disabled) { if (undo) undo(); return false; }
  if (!fire(e, ev)) { if (undo) undo(); return false; }
  if (box && was !== null) { if (box.checked !== was) { send(box, "input", { bubbles: true }); send(box, "change", { bubbles: true }); } return true; }
  for (let n = e; n && n instanceof Element; n = n.parentElement) {
    if (n instanceof HTMLAnchorElement || n instanceof HTMLAreaElement) {
      const h = n.getAttribute("href");
      if (h === null) continue;
      if (/^\s*javascript:/i.test(h)) { const c = h.trim().slice(11); call(() => $.eval(decodeURIComponent(c), "")); return true; }
      openLink(n.href, n.target === "_blank" || ev.ctrlKey || ev.button === 1);
      return true;
    }
    if (n instanceof HTMLButtonElement || n instanceof HTMLInputElement && /^(submit|image|reset)$/.test(n.type)) {
      const f = n.form;
      if (f && n.type === "reset") f.reset(); else if (f && (n.type === "submit" || n.type === "image")) submit(f, n);
      return true;
    }
    if (n instanceof HTMLMediaElement) { const m = media(n); if (m.lost || !m.open && !filmSources(n).some(canOpen)) { $.other(); return true; } if (!n.controls) continue; toggleFilm(n); return true; }
    if (n instanceof HTMLIFrameElement) { $.other(); return true; }
    if (n instanceof HTMLSelectElement) { const r = n.getBoundingClientRect(); $.choose(n[I], r.left, r.bottom); return true; }
    if (n instanceof HTMLInputElement || n instanceof HTMLTextAreaElement) return true;
    if (n.localName === "summary") { const d = n.parentElement; if (d instanceof HTMLDetailsElement) { d.open = !d.open; send(d, "toggle"); } return true; }
    if (n instanceof HTMLLabelElement) { const c = n.control; if (c && !c.contains(e)) { focusOn(c); clicked(c, new PointerEvent("click", { bubbles: true, cancelable: true })); } return true; }
  }
  return true;
}
function openLink(u, fresh) {
  const [page, name] = u.split("#");
  if (!fresh && name !== undefined && page === $.address().split("#")[0]) { location.hash = name; return; }
  $.go(u, "", "", null, fresh);
}
let pressed = null, over = null;
function mouse(type, id, x, y, button, m) {
  let e = wrap(id) || document.documentElement;
  if (button === 0 && grip(type, e, x, y)) return;
  const o = { bubbles: true, cancelable: true, composed: true, view: global, clientX: x, clientY: y, screenX: x, screenY: y, button, buttons: type === "down" ? 1 : 0, detail: 1, ctrlKey: !!(m & 1), shiftKey: !!(m & 2), altKey: !!(m & 4) };
  const ev = (t, C, more) => { const v = new C(t, { ...o, ...more }); v.isTrusted = true; return v; };
  if (type === "move" || e !== over) {
    if (e !== over) {
      const old = over && over.isConnected ? over : null;
      const line = n => { const l = []; for (; n instanceof Element; n = n.parentElement) l.push(n); return l; };
      const a = line(old), b = line(e);
      over = e;
      if (old) { fire(old, ev("pointerout", PointerEvent, { relatedTarget: e })); fire(old, ev("mouseout", MouseEvent, { relatedTarget: e })); for (const n of a) if (!b.includes(n)) { fire(n, ev("pointerleave", PointerEvent, { bubbles: false })); fire(n, ev("mouseleave", MouseEvent, { bubbles: false })); } }
      fire(e, ev("pointerover", PointerEvent, { relatedTarget: old })); fire(e, ev("mouseover", MouseEvent, { relatedTarget: old }));
      for (const n of b.reverse()) if (!a.includes(n)) { fire(n, ev("pointerenter", PointerEvent, { bubbles: false })); fire(n, ev("mouseenter", MouseEvent, { bubbles: false })); }
      $.hover(e.isConnected ? e[I] : -1);
    }
    if (type === "move") { fire(e, ev("pointermove", PointerEvent)); fire(e, ev("mousemove", MouseEvent)); return; }
  }
  if (type === "down") {
    pressed = e;
    fire(e, ev("pointerdown", PointerEvent));
    if (fire(e, ev("mousedown", MouseEvent))) { let f = e; while (f && !canFocus(f)) f = f.parentElement; focusOn(f); if (f && typesIn(f)) f.setSelectionRange(f.value.length, f.value.length); }
  } else {
    fire(e, ev("pointerup", PointerEvent)); fire(e, ev("mouseup", MouseEvent));
    const p = pressed; pressed = null;
    if (p && p.isConnected) { let c = p; while (c && !c.contains(e)) c = c.parentElement; if (c) { if (button === 0) clicked(c, ev("click", PointerEvent)); else if (button === 1) { if (fire(c, ev("auxclick", PointerEvent))) { const a = c.closest("a[href]"); if (a && /^https?:/.test(a.href)) $.go(a.href, "", "", null, true); } } } }
  }
}
const CODES = { Enter: 13, Escape: 27, Backspace: 8, Tab: 9, Delete: 46, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35, PageUp: 33, PageDown: 34, " ": 32 };
function key(down, k, m) {
  const t = active || document.body || document.documentElement;
  const n = CODES[k] || (k.length === 1 ? k.toUpperCase().charCodeAt(0) : 0);
  const code = /^[a-z]$/i.test(k) ? "Key" + k.toUpperCase() : /^\d$/.test(k) ? "Digit" + k : k === " " ? "Space" : k;
  const o = { bubbles: true, cancelable: true, composed: true, view: global, key: k, code, keyCode: n, ctrlKey: !!(m & 1), shiftKey: !!(m & 2), altKey: !!(m & 4) };
  if (!down) { send(t, "keyup", o, KeyboardEvent); return; }
  if (!send(t, "keydown", o, KeyboardEvent)) return;
  if (k.length === 1 || k === "Enter") if (!send(t, "keypress", o, KeyboardEvent)) return;
  const e = active;
  if (k === "Tab") { const l = [...document.querySelectorAll("input,select,textarea,button,a[href],[tabindex]")].filter(x => canFocus(x) && x.tabIndex >= -1 && x.getAttribute("tabindex") !== "-1" && $.rect(x[I])); if (!l.length) return; const i = l.indexOf(e), to = l[(i + (m & 2 ? -1 : 1) + l.length) % l.length]; focusOn(to); if (typesIn(to)) to.select(); const r = to.getBoundingClientRect(); if (r.top < 0 || r.bottom > $.view()[1]) to.scrollIntoView({ block: "center" }); return; }
  if (!e) return;
  if (!typesIn(e)) { if ((k === "Enter" || k === " ") && !(e instanceof HTMLSelectElement) && !(k === " " && e.localName === "a")) e.click(); else if (e instanceof HTMLSelectElement && (k === "ArrowDown" || k === "ArrowUp")) { const i = e.selectedIndex + (k === "ArrowDown" ? 1 : -1); if (i >= 0 && i < e.length) { e.selectedIndex = i; send(e, "input", { bubbles: true }); send(e, "change", { bubbles: true }); } } return; }
  if (m & 1) { if (k.toLowerCase() === "a") e.select(); return; }
  const v = e.value; let a = e.selectionStart, b = e.selectionEnd;
  switch (k) {
    case "Backspace": if (a === b) a = Math.max(0, a - ([...v.slice(0, a)].pop() || "").length); return edit(e, a, b, "", "deleteContentBackward");
    case "Delete": if (a === b) b = Math.min(v.length, b + (v.codePointAt(b) > 0xffff ? 2 : 1)); return edit(e, a, b, "", "deleteContentForward");
    case "ArrowLeft": return e.setSelectionRange(Math.max(0, b - 1), Math.max(0, b - 1));
    case "ArrowRight": return e.setSelectionRange(b + 1, b + 1);
    case "Home": return e.setSelectionRange(0, 0);
    case "End": return e.setSelectionRange(v.length, v.length);
    case "Enter":
      if (e instanceof HTMLTextAreaElement) return edit(e, a, b, "\n", "insertLineBreak");
      if (e[WAS] !== undefined && e[WAS] !== v) { def(e, { [WAS]: v }); send(e, "change", { bubbles: true }); }
      if (e.form) { const s = e.form.elements.find(x => (x.type === "submit" || x.type === "image") && !x.disabled); if (s) s.click(); else submit(e.form, null); }
      return;
    default: if (k.length === 1 || [...k].length === 1) typeText(k);
  }
}
function typeText(t) {
  const e = active;
  if (!e || !typesIn(e) || e.readOnly || e.disabled) return;
  if (!(e instanceof HTMLTextAreaElement)) t = t.replace(/[\r\n]+/g, "");
  else t = t.replace(/\r\n?/g, "\n");
  if (e.maxLength >= 0) t = t.slice(0, Math.max(0, e.maxLength - e.value.length + e.selectionEnd - e.selectionStart));
  if (t) edit(e, e.selectionStart, e.selectionEnd, t, "insertText");
}
function edit(e, a, b, t, inputType) {
  if (e.readOnly || e.disabled || (a === b && !t)) return;
  if (!send(e, "beforeinput", { bubbles: true, cancelable: true, data: t || null, inputType }, InputEvent)) return;
  const v = e.value;
  $.setValue(e[I], v.slice(0, a) + t + v.slice(b));
  e[SEL] = [a + t.length, a + t.length];
  $.caret(e[I], a + t.length);
  send(e, "input", { bubbles: true, data: t || null, inputType }, InputEvent);
}
function chosen(id, i) { const e = wrap(id); if (e && e.selectedIndex !== i) { e.selectedIndex = i; send(e, "input", { bubbles: true }); send(e, "change", { bubbles: true }); } }

// --------------------------------------------------------------- observers

const observers = new Set();
let queued = false;
function record(r) {
  for (const o of observers) {
    for (const [t, c] of o.on) {
      if (r.target !== t && !(c.subtree && t.contains(r.target))) continue;
      if (r.type === "childList" ? !c.childList : r.type === "attributes" ? !(c.attributes || c.attributeFilter || c.attributeOldValue && c.attributes !== false) || c.attributeFilter && !c.attributeFilter.includes(r.attributeName) : !(c.characterData || c.characterDataOldValue)) continue;
      o.list.push(Object.assign(Object.create(MutationRecord.prototype), { previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null }, r));
      break;
    }
  }
  if (!queued) { queued = true; Promise.resolve().then(() => { queued = false; for (const o of [...observers]) { const l = o.takeRecords(); if (l.length) call(o.f, o, l, o); } }); }
}
class MutationRecord {}
class MutationObserver {
  constructor(f) { def(this, { f, on: new Map(), list: [] }); }
  observe(t, c) { idOf(t); this.on.set(t, c || {}); observers.add(this); }
  disconnect() { this.on.clear(); this.list.length = 0; observers.delete(this); }
  takeRecords() { return this.list.splice(0); }
}
const layoutWatch = new Set();
const watching = () => { for (const o of layoutWatch) if (o.on.size) return true; return false; };
class IntersectionObserverEntry {}
class IntersectionObserver {
  constructor(f, o = {}) {
    o = o || {};
    const m = str(o.rootMargin || "0px").trim().split(/\s+/); const [a, b = a, c = a, d = b] = m;
    def(this, { f, on: new Map(), list: [], m: [a, b, c, d] });
    this.root = o.root || null; this.rootMargin = m.join(" "); this.thresholds = [].concat(o.threshold === undefined ? 0 : o.threshold);
  }
  observe(t) { idOf(t); if (!this.on.has(t)) this.on.set(t, null); layoutWatch.add(this); stamp = ""; }
  unobserve(t) { this.on.delete(t); } disconnect() { this.on.clear(); layoutWatch.delete(this); } takeRecords() { return []; }
  check() {
    const [w, h] = $.view(), px = (s, n) => s.endsWith("%") ? parseFloat(s) * n / 100 : parseFloat(s) || 0;
    const top = -px(this.m[0], h), right = w + px(this.m[1], w), bottom = h + px(this.m[2], h), left = -px(this.m[3], w), out = [];
    for (const [t, was] of this.on) {
      const shown = t.isConnected && $.rect(t[I]), r = t.getBoundingClientRect();
      const iw = Math.min(r.right, right) - Math.max(r.left, left), ih = Math.min(r.bottom, bottom) - Math.max(r.top, top);
      const on = !!shown && iw >= 0 && ih >= 0, area = r.width * r.height, ratio = on ? area ? iw * ih / area : 1 : 0;
      const level = on ? 1 + this.thresholds.filter(x => x <= ratio).length : 0;
      if (level === was) continue;
      this.on.set(t, level);
      const see = this.thresholds.every(x => x > 0) ? on && level > 1 : on;
      out.push(Object.assign(new IntersectionObserverEntry(), { target: t, isIntersecting: see, intersectionRatio: ratio, boundingClientRect: r, intersectionRect: on ? new DOMRect(Math.max(r.left, left), Math.max(r.top, top), iw, ih) : new DOMRect(), rootBounds: new DOMRect(left, top, right - left, bottom - top), time: now() }));
    }
    if (out.length) call(this.f, this, out, this);
  }
}
def(IntersectionObserverEntry.prototype, { isIntersecting: false, intersectionRatio: 0 });
class ResizeObserver {
  constructor(f) { def(this, { f, on: new Map() }); }
  observe(t) { idOf(t); this.on.set(t, null); layoutWatch.add(this); stamp = ""; } unobserve(t) { this.on.delete(t); } disconnect() { this.on.clear(); layoutWatch.delete(this); }
  check() {
    const out = [];
    for (const [t, was] of this.on) { const w = t.clientWidth, h = t.clientHeight, k = w + "x" + h; if (k === was) continue; this.on.set(t, k); const b = [{ inlineSize: w, blockSize: h }]; out.push({ target: t, contentRect: new DOMRect(0, 0, w, h), borderBoxSize: b, contentBoxSize: b }); }
    if (out.length) call(this.f, this, out, this);
  }
}
let stamp = "";
function watchLayout() {
  const s = $.stamp();
  if (s === stamp) return;
  stamp = s;
  for (const o of [...layoutWatch]) { o.check(); $.microtasks(); }
}
class PerformanceObserver { constructor() {} observe() {} disconnect() {} takeRecords() { return []; } }
def(PerformanceObserver, { supportedEntryTypes: [] });

// --------------------------------------------------------- custom elements

function upgrade(e) {
  if (e[CE]) return;
  const d = registry.get($.tag(e[I]));
  if (!d) return;
  building.push({ e, proto: d.C.prototype });
  Object.setPrototypeOf(e, d.C.prototype);
  def(e, { [CE]: d });
  try { new d.C(); } catch (x) { delete e[CE]; def(e, { [CE]: { C: d.C, watch: [] } }); Object.setPrototypeOf(e, HTMLElement.prototype); report(x); return; } finally { building.pop(); }
  for (const n of d.watch) { const v = $.attr(e[I], n); if (v !== null && e.attributeChangedCallback) call(e.attributeChangedCallback, e, n, null, v, null); }
}
function upgradeAll(n) { if (registry.size) for (const i of $.special(n[I], "custom")) upgrade(wrap(i)); }
const named = new Map();
class CustomElementRegistry {
  define(name, C) {
    if (registry.has(name)) throw new DOMException(`the name "${name}" has already been used with this registry`, "NotSupportedError");
    if (!/^[a-z][^A-Z]*-/.test(name)) throw new DOMException(`"${name}" is not a valid custom element name`, "SyntaxError");
    registry.set(name, { C, watch: [...(C.observedAttributes || [])].map(a => str(a).toLowerCase()) });
    byClass.set(C, name);
    for (const e of document.querySelectorAll(name)) { upgrade(e); if (e[CE] && e.connectedCallback) call(e.connectedCallback, e); }
    if (named.has(name)) { named.get(name)(C); named.delete(name); named.set(name + "!", 1); }
  }
  get(n) { const d = registry.get(n); return d && d.C; } getName(C) { return byClass.get(C) || null; }
  whenDefined(n) { const d = registry.get(n); if (d) return Promise.resolve(d.C); return new Promise(y => { const o = named.get(n); named.set(n, C => { if (o) o(C); y(C); }); }); }
  upgrade(n) { upgradeAll(n); }
}

// ---------------------------------------------------------------- document

class Document extends Node {
  constructor() { super(); return new DOMParser().parseFromString("", "text/html"); }
  get documentElement() { return this.children[0] || null; }
  get head() { return wrap(query(this, "head", false)[0]); }
  get body() { return wrap(query(this, "body", false)[0]); } set body(v) { this.documentElement.replaceChild(v, this.body); }
  get title() { const t = this.querySelector("title"); return t ? t.textContent.trim().replace(/\s+/g, " ") : ""; }
  set title(v) { let t = this.querySelector("title"); if (!t) { t = this.createElement("title"); (this.head || this.documentElement).appendChild(t); } t.textContent = v; }
  get defaultView() { return this === document ? global : null; }
  get URL() { return $.address(); } get documentURI() { return $.address(); }
  get location() { return location; } set location(v) { location.href = v; }
  get domain() { return location.hostname; } set domain(v) {}
  get referrer() { return $.referrer(); }
  get cookie() { return $.cookie(); } set cookie(v) { $.setCookie(str(v)); }
  get readyState() { return state; }
  get compatMode() { return $.quirks() ? "BackCompat" : "CSS1Compat"; }
  get characterSet() { return "UTF-8"; } get charset() { return "UTF-8"; } get inputEncoding() { return "UTF-8"; }
  get contentType() { return "text/html"; } get dir() { return this.documentElement.dir; }
  get visibilityState() { return hidden ? "hidden" : "visible"; } get hidden() { return hidden; }
  get activeElement() { return active || this.body; } hasFocus() { return !hidden; }
  get scrollingElement() { return this.documentElement; }
  get currentScript() { return current; }
  get doctype() { return $.quirks() ? null : { nodeType: 10, name: "html", publicId: "", systemId: "" }; }
  get implementation() { return { createHTMLDocument: t => { const d = new DOMParser().parseFromString("", "text/html"); if (t !== undefined) d.title = t; return d; }, hasFeature: () => true }; }
  get forms() { return this.getElementsByTagName("form"); } get images() { return this.getElementsByTagName("img"); } get scripts() { return this.getElementsByTagName("script"); } get links() { return listOf(query(this, "a[href],area[href]", true), HTMLCollection); } get anchors() { return this.querySelectorAll("a[name]"); } get embeds() { return new HTMLCollection(); } get plugins() { return new HTMLCollection(); } get all() { return this.getElementsByTagName("*"); }
  get styleSheets() { return [...this.querySelectorAll("style,link[rel~=stylesheet]")].map(sheetOf).filter(Boolean); }
  get adoptedStyleSheets() { return adopted; } set adoptedStyleSheets(v) { adopted = [...v]; setAdopted(); }
  get fonts() { return fonts; }
  get fullscreenElement() { return null; } get fullscreenEnabled() { return false; } exitFullscreen() { return Promise.resolve(); }
  get designMode() { return "off"; }
  createElement(t, o) {
    t = str(t).toLowerCase();
    if (!/^[a-z_][^\s/>\0]*$/i.test(t)) throw new DOMException(`The tag name provided ('${t}') is not a valid name.`, "InvalidCharacterError");
    const d = registry.get(o && o.is || t);
    if (d) { try { return new d.C(); } catch (x) { report(x); } }
    return wrap($.create(t, ""));
  }
  createElementNS(ns, t) { const e = this.createElement(str(t).replace(/^.*:/, "")); if (ns === SVG && !(e instanceof SVGElement)) Object.setPrototypeOf(e, SVGElement.prototype); return e; }
  createTextNode(t) { return wrap($.create("#text", str(t))); } createComment(t) { return wrap($.create("#comment", str(t))); } createDocumentFragment() { return wrap($.create("#fragment", "")); }
  createAttribute(n) { const a = { name: n, value: "", nodeType: 2 }; return a; }
  createEvent(t) { const C = { mouseevent: MouseEvent, mouseevents: MouseEvent, customevent: CustomEvent, uievent: UIEvent, keyboardevent: KeyboardEvent }[str(t).toLowerCase()] || Event; const e = new C(""); e.initMouseEvent = (t, b, c) => e.initEvent(t, b, c); e.initUIEvent = e.initMouseEvent; return e; }
  createRange() { return new Range(); }
  createTreeWalker(root, what = -1, f = null) { return new TreeWalker(root, what, f); }
  createNodeIterator(root, what = -1, f = null) { const w = new TreeWalker(root, what, f); let first = true; return { root, nextNode() { if (first) { first = false; if (w.ok(root) === 1) return root; } return w.nextNode(); }, previousNode: () => w.previousNode(), detach: noop }; }
  getElementById(i) { const r = $.byId(this[I], str(i)); return wrap(r); }
  getElementsByName(n) { return this.querySelectorAll(`[name="${CSS.escape(n)}"]`); }
  elementFromPoint(x, y) { return wrap($.at(x, y)); } elementsFromPoint(x, y) { const l = []; for (let e = this.elementFromPoint(x, y); e; e = e.parentElement) l.push(e); return l; }
  importNode(n, deep) { return n.cloneNode(deep); } adoptNode(n) { take(n); return n; }
  getSelection() { return selection; } execCommand() { return false; } queryCommandSupported() { return false; }
  write(...t) { const html = t.join(""); if (state === "loading" && current && current.parentNode) { const f = wrap($.parse(html, "body")); const at = current[WRITE] && current[WRITE].isConnected ? current[WRITE].nextSibling : current.nextSibling; const l = f.childNodes; for (const c of l) place(current.parentNode, c, at); if (l.length) def(current, { [WRITE]: l[l.length - 1] }); } else if (state === "loading") this.body.insertAdjacentHTML("beforeend", html); }
  writeln(...t) { this.write(...t, "\n"); } open() { return this; } close() {}
}
const WRITE = Symbol("write");
def(Document.prototype, childMethods); props(Document, handlers([...COMMON, "readystatechange", "visibilitychange", "DOMContentLoaded", "selectionchange"]));
const HTMLDocument = Document;
class TreeWalker {
  constructor(root, what, f) { this.root = root; this.whatToShow = what; this.filter = f; this.currentNode = root; }
  ok(n) { if (!(this.whatToShow >>> 0 & 1 << n.nodeType - 1)) return 3; const f = this.filter; return !f ? 1 : typeof f === "function" ? f(n) : f.acceptNode(n); }
  nextNode() { let n = this.currentNode, r = 1; for (;;) { let c = r !== 2 ? n.firstChild : null; if (!c) { while (n && n !== this.root && !(c = n.nextSibling)) n = n.parentNode; if (!c || !n || n === this.root) return null; } n = c; r = this.ok(n); if (r === 1) return this.currentNode = n; } }
  previousNode() { let n = this.currentNode; while (n !== this.root) { let p = n.previousSibling; if (p) { while (p.lastChild) p = p.lastChild; } else p = n.parentNode; n = p; if (!n) return null; if (this.ok(n) === 1) return this.currentNode = n; } return null; }
  firstChild() { for (let n = this.currentNode.firstChild; n; n = n.nextSibling) if (this.ok(n) === 1) return this.currentNode = n; return null; }
  nextSibling() { for (let n = this.currentNode.nextSibling; n; n = n.nextSibling) if (this.ok(n) === 1) return this.currentNode = n; return null; }
  parentNode() { for (let n = this.currentNode; n && n !== this.root;) { n = n.parentNode; if (n && this.ok(n) === 1) return this.currentNode = n; } return null; }
}
const NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: -1, SHOW_ELEMENT: 1, SHOW_TEXT: 4, SHOW_COMMENT: 128 };
class Range {
  constructor() { this.startContainer = this.endContainer = this.commonAncestorContainer = document; this.startOffset = this.endOffset = 0; }
  get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
  setStart(n, o) { this.startContainer = n; this.startOffset = o; } setEnd(n, o) { this.endContainer = n; this.endOffset = o; } setStartBefore(n) { this.setStart(n.parentNode, 0); } setStartAfter(n) { this.setStart(n.parentNode, 0); } setEndAfter(n) { this.setEnd(n.parentNode, 0); } setEndBefore(n) { this.setEnd(n.parentNode, 0); }
  selectNode(n) { this.startContainer = this.endContainer = this.commonAncestorContainer = n; } selectNodeContents(n) { this.selectNode(n); } collapse() {} cloneRange() { return Object.assign(new Range(), this); } detach() {}
  createContextualFragment(h) { return wrap($.parse(str(h), "body")); } getBoundingClientRect() { const n = this.startContainer, e = n instanceof Element ? n : n && n.parentElement; return e ? e.getBoundingClientRect() : new DOMRect(); } getClientRects() { return [this.getBoundingClientRect()]; }
  insertNode(n) { const c = this.startContainer; if (c instanceof Element) c.insertBefore(n, c.childNodes[this.startOffset] || null); } deleteContents() {} extractContents() { return document.createDocumentFragment(); } toString() { return ""; }
}
const selection = { rangeCount: 0, anchorNode: null, focusNode: null, isCollapsed: true, type: "None", anchorOffset: 0, focusOffset: 0, removeAllRanges: noop, addRange: noop, getRangeAt: () => new Range(), collapse: noop, empty: noop, selectAllChildren: noop, toString: () => "" };
class DOMParser { parseFromString(t, type) { const d = wrap($.parse(str(t), "#document")); Object.setPrototypeOf(d, Document.prototype); return d; } }
class XMLSerializer { serializeToString(n) { return $.html(n[I], true); } }
const fonts = Object.assign(new EventTarget(), { status: "loaded", size: 0, add: noop, delete: noop, clear: noop, has: () => false, check: () => true, load: () => Promise.resolve([]), forEach: noop, [Symbol.iterator]: () => [][Symbol.iterator]() });
fonts.ready = Promise.resolve(fonts);
class FontFace { constructor(f) { this.family = f; this.status = "loaded"; this.loaded = Promise.resolve(this); } load() { return this.loaded; } }

// ----------------------------------------------------------------- scripts

let current = null, state = "loading", hidden = false;
const HTMLScriptElement = element("HTMLScriptElement", "script");
props(HTMLScriptElement, link("src"), text("type"), text("charset"), text("crossOrigin"), text("integrity"), text("event"), flag("defer"), flag("noModule"), { get async() { return this.hasAttribute("async") || !!this[FREE]; }, set async(v) { if (v) this.setAttribute("async", ""); else { this.removeAttribute("async"); def(this, { [FREE]: false }); } }, get text() { return this.textContent; }, set text(v) { this.textContent = v; } });
def(HTMLScriptElement, { supports: t => t === "classic" || t === "module" });
def(HTMLScriptElement.prototype, { [REACT](n) { if (n === "src" && this.isConnected && !fromPage) startScript(this); } });
const FREE = Symbol("free");
let fromPage = true;
const kindOf = e => { const t = (e.getAttribute("type") || "").trim().toLowerCase().split(";")[0]; return t === "module" ? "module" : t === "" || /^(text|application)\/(x-)?(java|ecma)script$/.test(t) ? "classic" : null; };
function runScript(e, code, name) {
  const old = current;
  current = kindOf(e) === "module" ? null : e;
  try { if (kindOf(e) === "module") $.module(code, name); else $.eval(code, name); } catch (x) { report(x); }
  current = old;
}
/// A script that another script added.
function startScript(e) {
  if (e[STARTED] || fromPage) return;
  const kind = kindOf(e);
  if (!kind || (kind === "classic" && e.noModule)) return;
  const src = e.getAttribute("src");
  if (src === null && !e.textContent) return;
  def(e, { [STARTED]: true });
  if (src === null) { runScript(e, e.textContent, $.address()); return; }
  if (!src) { setTimeout(() => send(e, "error"), 0); return; }
  request({ url: full(src), kind: "script", cors: kind === "module" }, r => {
    if (r.ok && r.status < 400) { runScript(e, r.text(), r.url); send(e, "load"); } else send(e, "error");
  });
}
/// A script of the page itself. `code` is null when it could not be loaded.
function pageScript(id, code, name) {
  const e = wrap(id);
  fromPage = false;
  if (e[STARTED]) return;
  def(e, { [STARTED]: true });
  if (code === null) { send(e, "error"); return; }
  runScript(e, code, name);
  if (e.hasAttribute("src")) send(e, "load");
}
const errorEvents = { rejected(p, reason) { const ev = new PromiseRejectionEvent("unhandledrejection", { cancelable: true, promise: p, reason }); if (fire(global, ev)) { let t; try { t = reason && reason.stack ? str(reason.stack) : str(reason); } catch { t = "?"; } $.log("error", "Uncaught (in promise) " + t); } } };

// ---------------------------------------------------------------- requests

let asked = 0;
const answers = new Map();
/// `o`: url, kind, method, headers, body, cors, credentials.
function request(o, done) {
  const id = ++asked;
  answers.set(id, done);
  const h = []; for (const [k, v] of o.headers || []) h.push(k, v);
  $.send(id, o.kind || "data", o.method || "", o.url, h, o.body || null, !!o.cors, !!o.credentials, !!o.simple);
  return () => { answers.delete(id); $.abort(id); };
}
function answer(id, ok, status, url, headers, bytes) {
  const f = answers.get(id);
  answers.delete(id);
  if (!f) return;
  const h = []; for (let i = 0; i < headers.length; i += 2) h.push([headers[i], headers[i + 1]]);
  call(f, null, { ok, status, url, headers: h, bytes, text: () => $.utf8(bytes) });
}
const BYTES = Symbol("bytes");
const bytesOf = v => v instanceof ArrayBuffer ? new Uint8Array(v) : ArrayBuffer.isView(v) ? new Uint8Array(v.buffer, v.byteOffset, v.byteLength) : v instanceof Blob ? v[BYTES] : new TextEncoder().encode(str(v));
class Blob {
  constructor(l = [], o = {}) { def(this, { [BYTES]: join([...l].map(bytesOf)) }); this.type = str(o && o.type || "").toLowerCase(); }
  get size() { return this[BYTES].length; } text() { return Promise.resolve($.utf8(this[BYTES])); } arrayBuffer() { return Promise.resolve(this[BYTES].slice().buffer); } bytes() { return Promise.resolve(this[BYTES].slice()); }
  slice(a, b, type) { const r = new Blob([], { type }); def(r, { [BYTES]: this[BYTES].slice(a, b) }); return r; }
}
class File extends Blob { constructor(l, name, o = {}) { super(l, o); this.name = str(name); this.lastModified = Date.now(); } }
class FileReader extends EventTarget {
  constructor() { super(); this.readyState = 0; this.result = null; this.error = null; }
  read(f) { this.readyState = 1; setTimeout(() => { this.result = f(); this.readyState = 2; send(this, "load", {}, ProgressEvent); send(this, "loadend", {}, ProgressEvent); }, 0); }
  readAsText(b) { this.read(() => $.utf8(b[BYTES])); } readAsArrayBuffer(b) { this.read(() => b[BYTES].slice().buffer); } readAsDataURL(b) { this.read(() => `data:${b.type || "application/octet-stream"};base64,${btoa(binary(b[BYTES]))}`); } readAsBinaryString(b) { this.read(() => binary(b[BYTES])); } abort() {}
}
props(FileReader, handlers(["load", "loadend", "loadstart", "error", "abort", "progress"]));
const binary = b => { let s = ""; for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
class Headers {
  constructor(h) { def(this, { m: new Map() }); if (h instanceof Headers) h.forEach((v, k) => this.append(k, v)); else if (Array.isArray(h)) for (const [k, v] of h) this.append(k, v); else if (h && typeof h === "object") for (const k of Object.keys(h)) this.append(k, h[k]); }
  append(k, v) { k = str(k).toLowerCase(); v = str(v).trim(); this.m.set(k, this.m.has(k) ? this.m.get(k) + ", " + v : v); } set(k, v) { this.m.set(str(k).toLowerCase(), str(v).trim()); } get(k) { const v = this.m.get(str(k).toLowerCase()); return v === undefined ? null : v; } has(k) { return this.m.has(str(k).toLowerCase()); } delete(k) { this.m.delete(str(k).toLowerCase()); }
  forEach(f, t) { for (const [k, v] of this) f.call(t, v, k, this); } entries() { return [...this.m].sort((a, b) => a[0] < b[0] ? -1 : 1)[Symbol.iterator](); } keys() { return [...this.entries()].map(e => e[0])[Symbol.iterator](); } values() { return [...this.entries()].map(e => e[1])[Symbol.iterator](); } getSetCookie() { return []; } [Symbol.iterator]() { return this.entries(); }
}
/// The bytes of a body, and its type.
// --------------------------------------------------------------- streams

class ReadableStreamDefaultReader {
  constructor(s) { if (s.locked) throw new TypeError("This stream is already locked to a reader."); def(this, { s }); s.reader = this; }
  get closed() { const s = this.s; return s ? s.over : Promise.reject(new TypeError("This reader has been released.")); }
  read() { const s = this.s; if (!s) return Promise.reject(new TypeError("This reader has been released.")); def(s, { disturbed: true }); return s.next(); }
  cancel(r) { return this.s ? this.s.stop(r) : Promise.reject(new TypeError("This reader has been released.")); }
  releaseLock() { const s = this.s; if (!s) return; s.reader = null; this.s = null; for (const w of s.waiting.splice(0)) w[1](new TypeError("This reader has been released.")); }
}
class ReadableStream {
  constructor(source, how) {
    source = source || {};
    let done, fail; const over = new Promise((y, n) => { done = y; fail = n; }); over.catch(noop);
    def(this, { source, queue: [], waiting: [], reader: null, state: "readable", why: undefined, pulling: false, again: false, disturbed: false, over, done, fail, closing: false, ready: false, high: how && how.highWaterMark !== undefined ? Number(how.highWaterMark) : 1 });
    const s = this;
    this.control = { enqueue(v) { if (s.closing || s.state !== "readable") throw new TypeError("The stream is not in a state that permits enqueue"); if (s.waiting.length) s.waiting.shift()[0]({ value: v, done: false }); else s.queue.push(v); s.pull(); },
      close() { if (s.closing || s.state !== "readable") throw new TypeError("The stream is not in a state that permits close"); s.closing = true; if (!s.queue.length) s.finish(); }, error(e) { s.broke(e); }, get desiredSize() { return s.state === "errored" ? null : s.state === "closed" ? 0 : s.high - s.queue.length; }, get byobRequest() { return null; } };
    Object.defineProperty(this, "control", { enumerable: false });
    const begun = source.start ? source.start(this.control) : undefined;
    Promise.resolve(begun).then(() => { s.ready = true; s.pull(); }, e => s.broke(e));
  }
  static from(l) { const i = l[Symbol.asyncIterator] ? l[Symbol.asyncIterator]() : l[Symbol.iterator](); return new ReadableStream({ async pull(c) { const r = await i.next(); if (r.done) c.close(); else c.enqueue(await r.value); } }); }
  get locked() { return !!this.reader; }
  pull() {
    if (!this.ready || this.state !== "readable" || this.closing || !this.source.pull || !this.waiting.length && this.queue.length >= this.high) return;
    if (this.pulling) { this.again = true; return; }
    this.pulling = true;
    let p; try { p = Promise.resolve(this.source.pull(this.control)); } catch (e) { p = Promise.reject(e); }
    p.then(() => { this.pulling = false; if (this.again) { this.again = false; this.pull(); } }, e => this.broke(e));
  }
  finish() { this.state = "closed"; for (const w of this.waiting.splice(0)) w[0]({ value: undefined, done: true }); this.done(); }
  broke(e) { if (this.state !== "readable") return; this.state = "errored"; this.why = e; this.queue.length = 0; for (const w of this.waiting.splice(0)) w[1](e); this.fail(e); }
  next() {
    if (this.queue.length) { const v = this.queue.shift(); if (this.closing && !this.queue.length) this.finish(); else this.pull(); return Promise.resolve({ value: v, done: false }); }
    if (this.state === "closed") return Promise.resolve({ value: undefined, done: true });
    if (this.state === "errored") return Promise.reject(this.why);
    return new Promise((y, n) => { this.waiting.push([y, n]); this.pull(); });
  }
  stop(r) { this.disturbed = true; if (this.state === "errored") return Promise.reject(this.why); if (this.state === "closed") return Promise.resolve(); this.queue.length = 0; this.finish(); try { return Promise.resolve(this.source.cancel && this.source.cancel(r)).then(noop); } catch (e) { return Promise.reject(e); } }
  cancel(r) { return this.locked ? Promise.reject(new TypeError("Cannot cancel a locked stream")) : this.stop(r); }
  getReader(o) { if (o && o.mode === "byob") throw new TypeError("This stream does not support BYOB readers."); return new ReadableStreamDefaultReader(this); }
  async pipeTo(to, o = {}) {
    const r = this.getReader(), w = to.getWriter();
    try { for (;;) { if (o.signal && o.signal.aborted) throw o.signal.reason; const { value, done } = await r.read(); if (done) break; await w.write(value); } if (!o.preventClose) await w.close(); }
    catch (e) { if (!o.preventAbort) w.abort(e).catch(noop); if (!o.preventCancel) r.cancel(e).catch(noop); throw e; } finally { r.releaseLock(); w.releaseLock(); }
  }
  pipeThrough(t, o) { this.pipeTo(t.writable, o).catch(noop); return t.readable; }
  tee() {
    const r = this.getReader(), out = []; let busy = false;
    const pull = () => { if (busy) return; busy = true; return r.read().then(({ value, done }) => { busy = false; for (const c of out) try { if (done) c.close(); else c.enqueue(value); } catch {} }, e => { for (const c of out) c.error(e); }); };
    return [0, 1].map(() => new ReadableStream({ start(c) { out.push(c); }, pull }));
  }
  async *values() { const r = this.getReader(); try { for (;;) { const { value, done } = await r.read(); if (done) return; yield value; } } finally { r.releaseLock(); } }
  [Symbol.asyncIterator]() { return this.values(); }
}
class WritableStreamDefaultWriter {
  constructor(s) { if (s.writer) throw new TypeError("This stream is already locked to a writer."); def(this, { s }); s.writer = this; }
  get ready() { return Promise.resolve(); } get closed() { return this.s.over; } get desiredSize() { return this.s.state === "writable" ? 1 : this.s.state === "closed" ? 0 : null; }
  write(v) { return this.s.add(() => this.s.sink.write && this.s.sink.write(v, this.s.control)); }
  close() { const s = this.s, p = s.add(() => s.sink.close && s.sink.close()); return p.then(() => { s.state = "closed"; s.done(); }); }
  abort(e) { return this.s.abort(e); } releaseLock() { this.s.writer = null; }
}
class WritableStream {
  constructor(sink) {
    let done, fail; const over = new Promise((y, n) => { done = y; fail = n; }); over.catch(noop);
    def(this, { sink: sink || {}, state: "writable", why: undefined, writer: null, over, done, fail, line: null });
    const s = this; Object.defineProperty(this, "control", { value: { error(e) { s.broke(e); }, signal: new AbortController().signal }, enumerable: false });
    try { this.line = Promise.resolve(this.sink.start && this.sink.start(this.control)); } catch (e) { this.line = Promise.reject(e); } this.line.catch(e => this.broke(e));
  }
  get locked() { return !!this.writer; }
  broke(e) { if (this.state !== "writable") return; this.state = "errored"; this.why = e; this.fail(e); }
  add(f) { if (this.state === "closed") return Promise.reject(new TypeError("The stream is closed.")); const p = this.line.then(() => { if (this.state === "errored") throw this.why; return f(); }); this.line = p.catch(e => this.broke(e)); return p.then(noop); }
  getWriter() { return new WritableStreamDefaultWriter(this); } close() { return this.getWriter().close(); }
  abort(e) { if (this.state !== "writable") return Promise.resolve(); this.broke(e); try { return Promise.resolve(this.sink.abort && this.sink.abort(e)).then(noop); } catch (x) { return Promise.reject(x); } }
}
class TransformStream {
  constructor(t) {
    t = t || {}; let c;
    this.readable = new ReadableStream({ start(x) { c = x; } });
    const k = { enqueue: v => c.enqueue(v), error: e => c.error(e), terminate: () => c.close(), get desiredSize() { return c.desiredSize; } };
    this.writable = new WritableStream({ start: () => t.start && t.start(k), write: v => t.transform ? t.transform(v, k) : k.enqueue(v), close: async () => { if (t.flush) await t.flush(k); try { c.close(); } catch {} }, abort: e => c.error(e) });
  }
}
const packing = (name, f) => ({ [name]: class { constructor(format) { format = str(format); if (!/^(gzip|deflate|deflate-raw)$/.test(format)) throw new TypeError("Unsupported format: " + format); const l = [], t = new TransformStream({ transform(v) { l.push(bytesOf(v).slice()); }, flush(c) { const b = f(join(l), format); if (!b) throw new TypeError("The data is not valid."); if (b.length) c.enqueue(b); } }); this.readable = t.readable; this.writable = t.writable; } } })[name];
const CompressionStream = packing("CompressionStream", (b, f) => $.zip(b, f)), DecompressionStream = packing("DecompressionStream", (b, f) => $.unzip(b, f));
class TextEncoderStream { constructor() { const t = new TransformStream({ transform(v, c) { const b = new TextEncoder().encode(str(v)); if (b.length) c.enqueue(b); } }); this.encoding = "utf-8"; this.readable = t.readable; this.writable = t.writable; } }
class TextDecoderStream { constructor(l, o) { const d = new TextDecoder(l, o), t = new TransformStream({ transform(v, c) { const s = d.decode(v, { stream: true }); if (s) c.enqueue(s); }, flush(c) { const s = d.decode(); if (s) c.enqueue(s); } }); this.encoding = d.encoding; this.readable = t.readable; this.writable = t.writable; } }
/// Everything a stream still has.
async function drain(s) { const l = []; for await (const v of s.values()) l.push(bytesOf(v)); return join(l); }

const FLOW = Symbol("flow");
function pack(b) {
  if (b === null || b === undefined || b instanceof ReadableStream) return [null, null];
  if (b instanceof FormData) { const m = multipart(b); return [m.bytes, m.type]; }
  if (b instanceof URLSearchParams) return [bytesOf(b), "application/x-www-form-urlencoded;charset=UTF-8"];
  if (b instanceof Blob) return [b[BYTES], b.type || null];
  if (b instanceof ArrayBuffer || ArrayBuffer.isView(b)) return [bytesOf(b), null];
  return [bytesOf(b), "text/plain;charset=UTF-8"];
}
const reader = { get bodyUsed() { return !!this.used || !!this[FLOW] && this[FLOW].disturbed; },
  get body() { if (!this[FLOW]) { const b = this[BYTES]; if (!b) return null; def(this, { [FLOW]: new ReadableStream({ start(c) { if (b.length) c.enqueue(b.slice()); c.close(); } }) }); } return this[FLOW]; },
  take() { const f = this[FLOW]; if (this.used || f && (f.locked || f.disturbed)) return Promise.reject(new TypeError("body stream already read")); def(this, { used: true }); return this[BYTES] || !f ? Promise.resolve(this[BYTES] || new Uint8Array()) : drain(f); },
  text() { return this.take().then(b => $.utf8(b)); }, json() { return this.text().then(JSON.parse); }, arrayBuffer() { return this.take().then(b => b.slice().buffer); }, bytes() { return this.take().then(b => b.slice()); }, blob() { return this.take().then(b => new Blob([b], { type: this.headers.get("content-type") || "" })); }, formData() { return this.text().then(t => { const f = new FormData(); for (const [k, v] of new URLSearchParams(t)) f.append(k, v); return f; }); } };
class Request {
  constructor(u, o = {}) {
    const r = u instanceof Request ? u : null; o = o || {};
    this.url = r ? r.url : full(str(u)); if (!$.url(this.url, null)) throw new TypeError("Failed to parse URL from " + u);
    this.method = str(o.method || r && r.method || "GET").toUpperCase(); this.headers = new Headers(o.headers || r && r.headers); this.credentials = o.credentials || r && r.credentials || "same-origin"; this.mode = o.mode || r && r.mode || "cors"; this.cache = o.cache || "default"; this.redirect = o.redirect || "follow"; this.referrer = "about:client"; this.signal = o.signal || r && r.signal || new AbortController().signal;
    const [b, t] = o.body !== undefined ? pack(o.body) : [r ? r[BYTES] : null, null];
    def(this, { [BYTES]: b, [FLOW]: o.body instanceof ReadableStream ? o.body : r && !b ? r[FLOW] : null }); if (t && !this.headers.has("content-type")) this.headers.set("content-type", t);
  }
  clone() { return new Request(this); }
}
def(Request.prototype, reader);
class Response {
  constructor(b = null, o = {}) { const [bytes, t] = pack(b); o = o || {}; def(this, { [BYTES]: bytes, [FLOW]: b instanceof ReadableStream ? b : null }); this.status = o.status === undefined ? 200 : o.status; this.statusText = o.statusText || ""; this.headers = new Headers(o.headers); if (t && !this.headers.has("content-type")) this.headers.set("content-type", t); this.type = "default"; this.url = ""; this.redirected = false; }
  get ok() { return this.status >= 200 && this.status < 300; }
  clone() { const r = new Response(null, { status: this.status, statusText: this.statusText, headers: this.headers }); if (this[BYTES] || !this[FLOW]) def(r, { [BYTES]: this[BYTES] }); else { const [a, b] = this[FLOW].tee(); def(this, { [FLOW]: a }); def(r, { [FLOW]: b }); } r.url = this.url; r.type = this.type; r.redirected = this.redirected; return r; }
  static json(v, o) { return new Response(JSON.stringify(v), { headers: { "content-type": "application/json" }, ...o }); } static error() { const r = new Response(); r.type = "error"; r.status = 0; return r; } static redirect(u, s = 302) { return new Response(null, { status: s, headers: { location: u } }); }
}
def(Response.prototype, reader);
const HIDE = /^(set-cookie2?|cookie2?|host|origin|referer|connection|content-length|accept-encoding|transfer-encoding|user-agent|dnt|te|upgrade|via|date|expect|keep-alive|trailer|(sec|proxy)-.*|access-control-request-.*)$/;
const allowedHeaders = l => [...l].filter(([k, v]) => !HIDE.test(k) && !/[\r\n\0]/.test(v) && /^[\w!#$%&'*+.^`|~-]+$/.test(k));
const readable = (h, url) => { if (new URL(url).origin === location.origin) return h.filter(([k]) => !/^set-cookie2?$/.test(k)); const open = (h.find(([k]) => k === "access-control-expose-headers") || ["", ""])[1].toLowerCase().split(",").map(s => s.trim()); return h.filter(([k]) => /^(cache-control|content-language|content-length|content-type|expires|last-modified|pragma)$/.test(k) || open.includes(k) || open.includes("*") && !/^set-cookie2?$/.test(k)); };
const REASONS = { 200: "OK", 201: "Created", 204: "No Content", 304: "Not Modified", 400: "Bad Request", 401: "Unauthorized", 403: "Forbidden", 404: "Not Found", 500: "Internal Server Error", 502: "Bad Gateway", 503: "Service Unavailable" };
function fetch(u, o) {
  return new Promise((yes, no) => {
    const r = new Request(u, o), d = r.url.startsWith("data:") || r.url.startsWith("blob:");
    if (r.signal.aborted) { no(r.signal.reason); return; }
    if (d) { const b = inline(r.url); if (!b) no(new TypeError("Failed to fetch")); else { const a = new Response(b); a.url = r.url; yes(a); } return; }
    let stop = noop; const go = body => { stop = request({ url: r.url, method: r.method, headers: allowedHeaders(r.headers), body, cors: r.mode !== "no-cors", simple: r.mode === "no-cors", credentials: r.credentials === "include" }, a => {
      if (!a.ok) { no(new TypeError("Failed to fetch")); return; }
      const far = r.mode === "no-cors" && new URL(a.url).origin !== location.origin;
      const s = new Response(far ? null : a.bytes, { status: far ? 0 : a.status, statusText: REASONS[a.status] || "", headers: far ? [] : readable(a.headers, a.url) });
      s.url = far ? "" : a.url; s.type = far ? "opaque" : "basic"; s.redirected = a.url !== r.url; yes(s);
    }); };
    if (r[BYTES] || !r[FLOW]) go(r[BYTES]); else drain(r[FLOW]).then(b => { if (!r.signal.aborted) go(b); }, no);
    r.signal.addEventListener("abort", () => { stop(); no(r.signal.reason); });
  });
}
const blobs = new Map();
function inline(u) { if (blobs.has(u)) return blobs.get(u); const m = /^data:([^,]*),(.*)$/s.exec(u); if (!m) return null; const b64 = /;base64$/i.test(m[1]), t = m[1].replace(/;base64$/i, ""); const s = b64 ? atob(decodeURIComponent(m[2])) : null; return new Blob([b64 ? Uint8Array.from(s, c => c.charCodeAt(0)) : decodeURIComponent(m[2])], { type: t || "text/plain" }); }
class XMLHttpRequest extends EventTarget {
  constructor() { super(); this.readyState = 0; this.status = 0; this.statusText = ""; this.responseType = ""; this.responseURL = ""; this.timeout = 0; this.withCredentials = false; this.upload = new EventTarget(); def(this, { h: [], a: null }); }
  open(m, u, wait = true) { this.m = str(m).toUpperCase(); this.u = full(str(u)); this.wait = wait !== false; this.h.length = 0; this.a = null; this.status = 0; this.to(1); }
  setRequestHeader(k, v) { const o = this.h.find(h => h[0] === str(k).toLowerCase()); if (o) o[1] += ", " + v; else this.h.push([str(k).toLowerCase(), str(v)]); }
  overrideMimeType() {}
  to(n) { this.readyState = n; send(this, "readystatechange"); }
  send(body) {
    if (this.readyState !== 1) throw new DOMException("The object's state must be OPENED.", "InvalidStateError");
    const [b, t] = this.m === "GET" || this.m === "HEAD" ? [null, null] : pack(body instanceof Document ? $.html(body[I], false) : body);
    const h = allowedHeaders(this.h); if (t && !h.some(x => x[0] === "content-type")) h.push(["content-type", t]);
    const o = { url: this.u, method: this.m, headers: h, body: b, cors: true, credentials: this.withCredentials };
    const done = a => {
      clearTimeout(this.clock);
      if (!a || !a.ok) { this.to(4); send(this, "error", {}, ProgressEvent); send(this, "loadend", {}, ProgressEvent); return; }
      this.a = a; this.status = a.status; this.statusText = REASONS[a.status] || ""; this.responseURL = a.url; this.seen = readable(a.headers, a.url);
      if (this.wait) { this.to(2); this.to(3); }
      const n = a.bytes.length, p = { loaded: n, total: n, lengthComputable: true };
      this.to(4); send(this, "progress", p, ProgressEvent); send(this, "load", p, ProgressEvent); send(this, "loadend", p, ProgressEvent);
    };
    if (!this.wait) { const l = []; for (const [k, v] of h) l.push(k, v); let out = null; const r = $.sendNow("data", o.method, o.url, l, b, true, o.credentials, false); answers.set(-1, a => { out = a; }); answer(-1, ...r); done(out); if (!out.ok) throw new DOMException("Failed to load", "NetworkError"); return; }
    send(this, "loadstart", {}, ProgressEvent);
    this.stop = request(o, done);
    if (this.timeout > 0) this.clock = setTimeout(() => { this.stop(); this.to(4); send(this, "timeout", {}, ProgressEvent); send(this, "loadend", {}, ProgressEvent); }, this.timeout);
  }
  abort() { if (this.stop && this.readyState > 0 && this.readyState < 4) { this.stop(); this.status = 0; this.to(4); send(this, "abort", {}, ProgressEvent); send(this, "loadend", {}, ProgressEvent); } this.readyState = 0; }
  get responseText() { return this.a ? this.txt === undefined || this.of !== this.a ? (this.of = this.a, this.txt = this.a.text()) : this.txt : ""; }
  get response() { if (!this.a) return this.responseType === "" || this.responseType === "text" ? "" : null; switch (this.responseType) { case "json": try { return JSON.parse(this.responseText); } catch { return null; } case "arraybuffer": return this.a.bytes.slice().buffer; case "blob": return new Blob([this.a.bytes], { type: this.getResponseHeader("content-type") || "" }); case "document": return new DOMParser().parseFromString(this.responseText, "text/html"); default: return this.responseText; } }
  get responseXML() { return this.a && /xml|html/.test(this.getResponseHeader("content-type") || "") ? new DOMParser().parseFromString(this.responseText, "text/html") : null; }
  getResponseHeader(k) { const l = (this.seen || []).filter(h => h[0] === str(k).toLowerCase()); return l.length ? l.map(h => h[1]).join(", ") : null; } getAllResponseHeaders() { return (this.seen || []).map(h => h[0] + ": " + h[1] + "\r\n").join(""); }
}
def(XMLHttpRequest, { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 }); def(XMLHttpRequest.prototype, { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 });
props(XMLHttpRequest, handlers(["readystatechange", "load", "loadend", "loadstart", "error", "abort", "timeout", "progress"]));
class AbortSignal extends EventTarget { constructor() { super(); this.aborted = false; this.reason = undefined; } throwIfAborted() { if (this.aborted) throw this.reason; } static abort(r) { const c = new AbortController(); c.abort(r); return c.signal; } static timeout(ms) { const c = new AbortController(); setTimeout(() => c.abort(new DOMException("signal timed out", "TimeoutError")), ms); return c.signal; } static any(l) { const c = new AbortController(); for (const s of l) { if (s.aborted) c.abort(s.reason); else s.addEventListener("abort", () => c.abort(s.reason)); } return c.signal; } }
props(AbortSignal, handlers(["abort"]));
class AbortController { constructor() { this.signal = new AbortSignal(); } abort(r) { const s = this.signal; if (s.aborted) return; s.aborted = true; s.reason = r === undefined ? new DOMException("signal is aborted without reason", "AbortError") : r; send(s, "abort"); } }
class WebSocket extends EventTarget { constructor(u) { super(); this.url = str(u); this.readyState = 0; this.bufferedAmount = 0; setTimeout(() => { this.readyState = 3; send(this, "error"); send(this, "close", { code: 1006, reason: "", wasClean: false }); }, 50); } send() {} close() { this.readyState = 3; } }
def(WebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 }); props(WebSocket, handlers(["open", "close", "error", "message"]));
class MessagePort extends EventTarget { postMessage(d) { const o = this.other; if (o) timer(() => { send(o, "message", { data: d }, MessageEvent); }, 0, [], false); } start() {} close() { this.other = null; } }
props(MessagePort, handlers(["message", "messageerror"]));
class MessageChannel { constructor() { this.port1 = new MessagePort(); this.port2 = new MessagePort(); def(this.port1, { other: this.port2 }); def(this.port2, { other: this.port1 }); } }
class BroadcastChannel extends EventTarget { constructor(n) { super(); this.name = n; } postMessage() {} close() {} }

// --------------------------------------------------------------- addresses

const PARTS = ["href", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash", "origin"];
class URL {
  constructor(u, base) { const p = $.url(str(u), base === undefined ? null : str(base)); if (!p) throw new TypeError("Failed to construct 'URL': Invalid URL"); def(this, { p }); }
  get searchParams() { if (!this.q) { const q = new URLSearchParams(this.search); def(q, { u: this }); def(this, { q }); } return this.q; }
  toString() { return this.href; } toJSON() { return this.href; }
  static canParse(u, b) { return !!$.url(str(u), b === undefined ? null : str(b)); } static parse(u, b) { try { return new URL(u, b); } catch { return null; } }
  static createObjectURL(b) { const u = `blob:${location.origin}/${crypto.randomUUID()}`; blobs.set(u, b); return u; } static revokeObjectURL(u) { blobs.delete(u); }
}
PARTS.forEach((k, i) => Object.defineProperty(URL.prototype, k, { configurable: true, enumerable: true, get() { return this.p[i]; }, set(v) { if (k === "origin") return; const p = k === "href" ? $.url(str(v), null) : $.urlSet(this.p[0], k, str(v)); if (!p) { if (k === "href") throw new TypeError("Invalid URL"); return; } def(this, { p }); if (this.q && (k === "search" || k === "href")) { this.q.l.length = 0; this.q.l.push(...new URLSearchParams(this.search).l); } } }));
const unplus = s => { s = s.replace(/\+/g, " "); try { return decodeURIComponent(s); } catch { return s.replace(/(%[0-9a-f]{2})+/gi, m => { try { return decodeURIComponent(m); } catch { return m; } }); } };
const plus = s => encodeURIComponent(s.toWellFormed()).replace(/%20/g, "+").replace(/[!'()~]/g, c => "%" + c.charCodeAt(0).toString(16).toUpperCase());
class URLSearchParams {
  constructor(v = "") { const l = []; def(this, { l, u: null }); if (v && typeof v === "object") { if (typeof v[Symbol.iterator] === "function") for (const [k, x] of v) l.push([str(k), str(x)]); else for (const k of Object.keys(v)) l.push([k, str(v[k])]); } else for (const p of str(v).replace(/^\?/, "").split("&")) if (p) { const i = p.indexOf("="); l.push(i < 0 ? [unplus(p), ""] : [unplus(p.slice(0, i)), unplus(p.slice(i + 1))]); } }
  sync() { if (this.u) def(this.u, { p: $.urlSet(this.u.p[0], "search", this.toString()) }); }
  append(k, v) { this.l.push([str(k), str(v)]); this.sync(); } delete(k) { const l = this.l.filter(e => e[0] !== str(k)); this.l.length = 0; this.l.push(...l); this.sync(); } get(k) { const e = this.l.find(e => e[0] === str(k)); return e ? e[1] : null; } getAll(k) { return this.l.filter(e => e[0] === str(k)).map(e => e[1]); } has(k) { return this.l.some(e => e[0] === str(k)); }
  set(k, v) { const e = this.l.find(e => e[0] === str(k)); if (!e) return this.append(k, v); e[1] = str(v); const l = this.l.filter(x => x === e || x[0] !== str(k)); this.l.length = 0; this.l.push(...l); this.sync(); } sort() { this.l.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0); this.sync(); } get size() { return this.l.length; }
  forEach(f, t) { for (const [k, v] of this.l.slice()) f.call(t, v, k, this); } entries() { return this.l.map(e => e.slice())[Symbol.iterator](); } keys() { return this.l.map(e => e[0])[Symbol.iterator](); } values() { return this.l.map(e => e[1])[Symbol.iterator](); } [Symbol.iterator]() { return this.entries(); }
  toString() { return this.l.map(([k, v]) => plus(k) + "=" + plus(v)).join("&"); }
}
class Location { toString() { return this.href; } assign(u) { this.href = u; } replace(u) { this.href = u; } reload() { $.go($.address(), "", "", null, false); } get ancestorOrigins() { return []; } }
const location = new Location();
PARTS.forEach((k, i) => { if (k === "username" || k === "password") return; Object.defineProperty(Location.prototype, k, { configurable: true, enumerable: true, get() { return $.url($.address(), null)[i]; }, set(v) {
  if (k === "origin") return;
  if (k === "href" && /^\s*javascript:/i.test(v)) { call(() => $.eval(str(v).trim().slice(11), "")); return; }
  const u = k === "href" ? full(str(v)) : $.urlSet($.address(), k, str(v))[0], old = $.address();
  if (u !== old && u.split("#")[0] === old.split("#")[0] && u.includes("#")) { $.address(u); $.jump(u.split("#")[1]); setTimeout(() => { send(global, "popstate", { state: null }, PopStateEvent); send(global, "hashchange", { oldURL: old, newURL: u }, HashChangeEvent); }, 0); }
  else $.go(u, "", "", null, false);
} }); });
let entry = null;
const history = { length: 1, scrollRestoration: "auto", get state() { return entry; }, pushState(s, _, u) { move(s, u); this.length++; }, replaceState(s, _, u) { move(s, u); }, back() { $.history(-1); }, forward() { $.history(1); }, go(n) { if (n) $.history(n); else location.reload(); } };
function move(s, u) { entry = s === undefined ? null : structuredClone(s); if (u === undefined || u === null) return; const to = full(str(u)); if (new URL(to).origin !== location.origin) throw new DOMException("A history state object with that URL cannot be created in this document.", "SecurityError"); $.address(to); }

// ---------------------------------------------------------- odds and ends

class TextEncoder { get encoding() { return "utf-8"; } encode(s = "") { return $.bytes(str(s)); } encodeInto(s, to) { const b = this.encode(s).subarray(0, to.length); to.set(b); return { read: s.length, written: b.length }; } }
class TextDecoder {
  constructor(l = "utf-8", o) { this.encoding = str(l).toLowerCase(); this.fatal = !!(o && o.fatal); this.ignoreBOM = !!(o && o.ignoreBOM); def(this, { rest: null, begun: false }); }
  decode(b, o) {
    let d = b ? bytesOf(b) : new Uint8Array();
    const more = !!(o && o.stream);
    if (this.rest) { d = join([this.rest, d]); this.rest = null; }
    // A letter may come in two parts.
    if (more && /^utf-?8$/.test(this.encoding)) for (let i = 1; i <= 3 && i <= d.length; i++) { const c = d[d.length - i]; if ((c & 0xc0) === 0x80) continue; if ((c >= 0xf0 ? 4 : c >= 0xe0 ? 3 : c >= 0xc0 ? 2 : 1) > i) { this.rest = d.slice(d.length - i); d = d.slice(0, d.length - i); } break; }
    let s = $.utf8(d, this.encoding);
    if (!this.begun && !this.ignoreBOM) s = s.replace(/^\ufeff/, "");
    this.begun = more && (this.begun || d.length > 0);
    return s;
  }
}
const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
function btoa(s) { s = str(s); let o = ""; for (let i = 0; i < s.length; i += 3) { const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2); if (a > 255 || b > 255 || c > 255) throw new DOMException("The string to be encoded contains characters outside of the Latin1 range.", "InvalidCharacterError"); const n = a << 16 | (b || 0) << 8 | (c || 0); o += B64[n >> 18] + B64[n >> 12 & 63] + (i + 1 < s.length ? B64[n >> 6 & 63] : "=") + (i + 2 < s.length ? B64[n & 63] : "="); } return o; }
function atob(s) { s = str(s).replace(/[\t\n\f\r ]/g, ""); if (s.length % 4 === 0) s = s.replace(/==?$/, ""); if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw new DOMException("The string to be decoded is not correctly encoded.", "InvalidCharacterError"); let o = "", n = 0, k = 0; for (const c of s) { n = (n << 6 | B64.indexOf(c)) & 0xffffff; k += 6; if (k >= 8) { k -= 8; o += String.fromCharCode(n >> k & 255); } } return o; }
function structuredClone(v, seen = new Map()) {
  if (typeof v === "function" || typeof v === "symbol") throw new DOMException("could not be cloned.", "DataCloneError");
  if (v === null || typeof v !== "object") return v;
  if (seen.has(v)) return seen.get(v);
  const put = o => (seen.set(v, o), o);
  if (v instanceof Date) return put(new Date(v)); if (v instanceof RegExp) return put(new RegExp(v)); if (v instanceof ArrayBuffer) return put(v.slice(0)); if (ArrayBuffer.isView(v)) return put(v.slice ? v.slice() : v); if (v instanceof Blob) return v;
  if (v instanceof Map) { const o = put(new Map()); for (const [k, x] of v) o.set(structuredClone(k, seen), structuredClone(x, seen)); return o; } if (v instanceof Set) { const o = put(new Set()); for (const x of v) o.add(structuredClone(x, seen)); return o; }
  if (v instanceof Error) { const o = put(new v.constructor(v.message)); return o; } if (v[I] !== undefined) throw new DOMException("could not be cloned.", "DataCloneError");
  const o = put(Array.isArray(v) ? [] : {}); for (const k of Object.keys(v)) o[k] = structuredClone(v[k], seen); return o;
}
class Storage { constructor() { def(this, { m: new Map() }); return new Proxy(this, { get: (t, k) => typeof k !== "string" || k in t ? typeof t[k] === "function" ? t[k].bind(t) : t[k] : t.m.has(k) ? t.m.get(k) : undefined, set: (t, k, v) => (t.setItem(k, v), true), deleteProperty: (t, k) => (t.removeItem(k), true), has: (t, k) => k in t || t.m.has(k), ownKeys: t => [...t.m.keys()], getOwnPropertyDescriptor: (t, k) => t.m.has(k) ? { value: t.m.get(k), writable: true, enumerable: true, configurable: true } : undefined }); }
  get length() { return this.m.size; } key(i) { return [...this.m.keys()][i] ?? null; } getItem(k) { const v = this.m.get(str(k)); return v === undefined ? null : v; } setItem(k, v) { k = str(k); v = str(v); let n = k.length + v.length; for (const [a, b] of this.m) n += a.length + b.length; if (n > 5e6) throw new DOMException("The quota has been exceeded.", "QuotaExceededError"); this.m.set(k, v); } removeItem(k) { this.m.delete(str(k)); } clear() { this.m.clear(); } }
const crypto = { getRandomValues(a) { bytesOf(a).set($.random(a.byteLength)); return a; }, randomUUID() { const b = $.random(16); b[6] = b[6] & 15 | 64; b[8] = b[8] & 63 | 128; const h = [...b].map(x => x.toString(16).padStart(2, "0")).join(""); return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`; } };
const show = v => { if (typeof v === "string") return v; if (v instanceof Error) return v.stack || str(v); try { return typeof v === "object" && v !== null && v[I] === undefined ? JSON.stringify(v).slice(0, 500) : str(v); } catch { return Object.prototype.toString.call(v); } };
const console = {}; for (const k of ["log", "info", "warn", "error", "debug", "trace", "dir", "table", "group", "groupCollapsed", "assert"]) console[k] = (...a) => { if (k !== "assert") $.log(k, a.map(show).join(" ")); else if (!a[0]) $.log("error", "Assertion failed " + a.slice(1).map(show).join(" ")); }; for (const k of ["groupEnd", "time", "timeEnd", "timeLog", "count", "countReset", "clear", "profile", "profileEnd", "timeStamp", "dirxml"]) console[k] = noop;
const start = Date.now();
class Performance extends EventTarget { now() { return now(); } get timeOrigin() { return start; } get timing() { return { navigationStart: start, fetchStart: start, domLoading: start, domInteractive: start + 1, domContentLoadedEventStart: start + 1, domContentLoadedEventEnd: start + 1, domComplete: start + 1, loadEventStart: start + 1, loadEventEnd: start + 1, requestStart: start, responseStart: start, responseEnd: start, connectStart: start, connectEnd: start, domainLookupStart: start, domainLookupEnd: start, redirectStart: 0, redirectEnd: 0, unloadEventStart: 0, unloadEventEnd: 0, secureConnectionStart: start }; } get navigation() { return { type: 0, redirectCount: 0 }; } mark(name) { return { name, startTime: now(), duration: 0, entryType: "mark" }; } measure(name) { return { name, startTime: 0, duration: 0, entryType: "measure" }; } clearMarks() {} clearMeasures() {} clearResourceTimings() {} setResourceTimingBufferSize() {} getEntries() { return []; } getEntriesByName() { return []; } getEntriesByType() { return []; } }
const performance = new Performance();
class Navigator { get userAgent() { return $.agent(); } get appVersion() { return $.agent().replace(/^Mozilla\//, ""); } sendBeacon(u, b) { const [x, t] = pack(b); request({ url: full(str(u)), method: "POST", headers: t ? [["content-type", t]] : [], body: x, simple: true, credentials: true }, noop); return true; } javaEnabled() { return false; } vibrate() { return false; } getBattery() { return Promise.reject(new DOMException("", "NotSupportedError")); } }
def(Navigator.prototype, { appName: "Netscape", appCodeName: "Mozilla", product: "Gecko", productSub: "20030107", vendor: "", vendorSub: "", platform: "Win32", language: "en-US", languages: Object.freeze(["en-US", "en", "id"]), onLine: true, cookieEnabled: true, hardwareConcurrency: 4, maxTouchPoints: 0, doNotTrack: "1", globalPrivacyControl: true, webdriver: false, plugins: Object.assign([], { refresh: noop, namedItem: () => null }), mimeTypes: [], pdfViewerEnabled: false,
  permissions: { query: () => Promise.resolve({ state: "denied", onchange: null, addEventListener: noop }) }, clipboard: { writeText: t => { $.copyText(str(t)); return Promise.resolve(); }, readText: () => Promise.reject(new DOMException("Read permission denied.", "NotAllowedError")) }, geolocation: { getCurrentPosition: (y, n) => { if (n) setTimeout(n, 0, { code: 1, message: "denied" }); }, watchPosition: () => 0, clearWatch: noop }, mediaCapabilities: { decodingInfo: c => { const l = [c && c.video, c && c.audio].filter(Boolean), v = c && c.video, ok = l.length > 0 && l.every(x => c.type === "file" ? playable(x.contentType) !== "" : MediaSource.isTypeSupported(x.contentType)); return Promise.resolve({ supported: ok, smooth: ok && (!v || v.width * v.height * (Number(v.framerate) || 30) <= 1920 * 1080 * 31), powerEfficient: false, keySystemAccess: null, configuration: c }); } }, mediaDevices: { enumerateDevices: () => Promise.resolve([]) } });
const navigator = Object.create(Navigator.prototype);
const medias = new Set();
class MediaQueryList extends EventTarget { constructor(q) { super(); this.media = q; def(this, { was: $.media(q) }); medias.add(this); } get matches() { return $.media(this.media); } addListener(f) { this.addEventListener("change", f); } removeListener(f) { this.removeEventListener("change", f); } }
props(MediaQueryList, handlers(["change"]));
const CSS = { supports: (a, b) => $.supports(b === undefined ? a : `(${a}:${b})`), escape: s => str(s).replace(/^(-?)(\d)/, (_, d, n) => `${d}\\3${n} `).replace(/[^\w\u0080-\uffff\\ -]|(?<!\\3\d) /g, c => "\\" + c) };
const COMPUTED = "display position visibility width height color background-color background-image font-size font-family font-weight line-height opacity z-index float clear overflow overflow-x overflow-y text-align margin-top margin-right margin-bottom margin-left padding-top padding-right padding-bottom padding-left border-top-width border-right-width border-bottom-width border-left-width top right bottom left box-sizing transform transition-duration animation-name flex-direction direction".split(" ");
function getComputedStyle(e, pseudo) {
  const id = idOf(e), get = k => pseudo && /^::?(before|after)/.test(pseudo) ? "" : $.css(id, k);
  return new Proxy(Object.create(CSSStyleDeclaration.prototype), { get: (t, k) => typeof k !== "string" ? k === Symbol.iterator ? () => COMPUTED[Symbol.iterator]() : undefined : k === "getPropertyValue" ? p => get(str(p).toLowerCase()) : k === "getPropertyPriority" ? () => "" : k === "length" ? COMPUTED.length : /^\d+$/.test(k) ? COMPUTED[k] : get(dash(k)), has: () => true, set: () => true });
}
const screen = { get width() { return Math.max(1280, windowSize()[0]); }, get height() { return Math.max(720, windowSize()[1]); }, get availWidth() { return this.width; }, get availHeight() { return this.height; }, colorDepth: 24, pixelDepth: 24, orientation: Object.assign(new EventTarget(), { type: "landscape-primary", angle: 0 }) };

// ------------------------------------------------------------------ window

function Window() {}
// Elements with an id can be used like variables.
const elementNamed = k => typeof k === "string" && k ? $.byId(0, k) : -1;
const byName = new Proxy(EventTarget.prototype, {
  has: (t, k) => k in t || elementNamed(k) >= 0,
  get: (t, k, r) => { if (k in t) return Reflect.get(t, k, r); const n = elementNamed(k); return n >= 0 ? wrap(n) : undefined; },
  set: (t, k, v, r) => r === byName ? false : Reflect.defineProperty(r, k, { value: v, writable: true, enumerable: true, configurable: true }),
});
Window.prototype = Object.create(byName, { constructor: { value: Window } });
Object.setPrototypeOf(Object.getPrototypeOf(global) === Object.prototype ? global : Object.getPrototypeOf(global), Window.prototype);
for (const k of ["addEventListener", "removeEventListener", "dispatchEvent"]) Object.defineProperty(global, k, { value(...a) { return EventTarget.prototype[k].apply(this === undefined ? global : this, a); }, writable: true, configurable: true });
expose({ EventTarget, Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, WheelEvent, KeyboardEvent, InputEvent, FocusEvent, ErrorEvent, ProgressEvent, MessageEvent, PopStateEvent, HashChangeEvent, PageTransitionEvent, PromiseRejectionEvent, StorageEvent, SubmitEvent, TransitionEvent, AnimationEvent, TouchEvent, MediaQueryListEvent, DOMException,
  Node, NodeList, HTMLCollection, CharacterData, Text, Comment, CDATASection, ProcessingInstruction, DocumentFragment, ShadowRoot, Attr, DocumentType, Element, HTMLElement, SVGElement, Document, HTMLDocument, DOMTokenList, DOMRect, DOMRectReadOnly: DOMRect, CSSStyleDeclaration, CSSStyleSheet, StyleSheet: CSSStyleSheet, TreeWalker, NodeFilter, Range, DOMParser, XMLSerializer, FontFace, Image, Audio, Option, FormData, MutationObserver, MutationRecord, IntersectionObserver, IntersectionObserverEntry, ResizeObserver, PerformanceObserver, CustomElementRegistry,
  setTimeout, setInterval, clearTimeout, clearInterval: clearTimeout, setImmediate: undefined, requestAnimationFrame, cancelAnimationFrame, requestIdleCallback, cancelIdleCallback: clearTimeout, queueMicrotask, Blob, File, FileReader, TimeRanges, MediaError, MediaSource, SourceBuffer, SourceBufferList, Headers, Request, Response, ReadableStream, ReadableStreamDefaultReader, WritableStream, WritableStreamDefaultWriter, TransformStream, CompressionStream, DecompressionStream, TextEncoderStream, TextDecoderStream, fetch, XMLHttpRequest, AbortController, AbortSignal, WebSocket, MessagePort, MessageChannel, BroadcastChannel, URL, URLSearchParams, Location, History: class History {}, TextEncoder, TextDecoder, btoa, atob, structuredClone, Storage, Performance, Navigator, MediaQueryList, CSS, getComputedStyle, Window, console,
  alert: m => $.log("alert", str(m)), confirm: () => false, prompt: () => null, print: noop, focus: noop, blur: noop, close: noop, stop: noop, moveTo: noop, resizeTo: noop, postMessage(d, o) { const data = structuredClone(d); setTimeout(() => send(global, "message", { data, origin: location.origin, source: global }, MessageEvent), 0); }, getSelection: () => selection,
  open(u) { if (u) $.go(full(str(u)), "", "", null, true); return null; }, scrollTo(x, y) { if (x && typeof x === "object") $.scroll(x.left ?? scrollPos()[0], x.top ?? scrollPos()[1]); else $.scroll(Number(x) || 0, Number(y) || 0); }, scrollBy(x, y) { const [a, b] = scrollPos(); if (x && typeof x === "object") $.scroll(a + (x.left || 0), b + (x.top || 0)); else $.scroll(a + (Number(x) || 0), b + (Number(y) || 0)); }, matchMedia: q => new MediaQueryList(str(q)) });
global.scroll = global.scrollTo;
for (const k of ["setImmediate"]) delete global[k];
const document = wrap(0);
const fixedGlobals = { window: global, self: global, top: global, parent: global, frames: global, document, navigator, clientInformation: navigator, history, screen, performance, crypto, customElements: new CustomElementRegistry(), localStorage: new Storage(), sessionStorage: new Storage(), name: "", status: "", closed: false, opener: null, frameElement: null, length: 0, origin: location.origin, isSecureContext: location.protocol === "https:", devicePixelRatio: 1, external: {}, visualViewport: Object.assign(new EventTarget(), { get width() { return windowSize()[0]; }, get height() { return windowSize()[1]; }, scale: 1, offsetTop: 0, offsetLeft: 0 }), trustedTypes: undefined };
for (const k in fixedGlobals) if (fixedGlobals[k] !== undefined) Object.defineProperty(global, k, { value: fixedGlobals[k], writable: true, configurable: true, enumerable: true });
Object.defineProperty(global, "location", { get: () => location, set: v => { location.href = v; }, configurable: false, enumerable: true });
const live = { innerWidth: () => windowSize()[0], innerHeight: () => windowSize()[1], outerWidth: () => windowSize()[0], outerHeight: () => windowSize()[1], scrollX: () => scrollPos()[0], scrollY: () => scrollPos()[1], pageXOffset: () => scrollPos()[0], pageYOffset: () => scrollPos()[1], screenX: () => 0, screenY: () => 0, screenLeft: () => 0, screenTop: () => 0 };
for (const k in live) Object.defineProperty(global, k, { get: live[k], set(v) { Object.defineProperty(global, k, { value: v, writable: true, configurable: true }); }, configurable: true, enumerable: true });
Object.defineProperties(global, Object.getOwnPropertyDescriptors(handlers([...COMMON, "beforeunload", "unload", "hashchange", "popstate", "message", "messageerror", "online", "offline", "pagehide", "pageshow", "storage", "unhandledrejection", "rejectionhandled"])));
Object.defineProperty(Object.prototype, Symbol.for("peramban"), { value: undefined, configurable: true }); delete Object.prototype[Symbol.for("peramban")];

return {
  media: filmEvent,
  debug: s => { Promise.resolve($.eval(s, "")).then(v => console.log("=> " + show(v)), e => console.log("=> " + e)); },
  tick, pageScript, answer, mouse, key, typeText, chosen, pictureDone,
  rejected: errorEvents.rejected,
  /// The page has been read and its scripts have run.
  ready() { for (const e of document.querySelectorAll("video,audio")) filmSeen(e); fromPage = false; state = "interactive"; send(document, "readystatechange"); send(document, "DOMContentLoaded", { bubbles: true }); },
  loaded() { state = "complete"; send(document, "readystatechange"); fire(global, Object.assign(new Event("load"), { isTrusted: true })); send(global, "pageshow", {}, PageTransitionEvent); },
  scrolled() { send(document, "scroll", { bubbles: true }); },
  resized() { send(global, "resize"); for (const m of medias) { const v = m.matches; if (v !== m.was) { m.was = v; send(m, "change", { matches: v, media: m.media }, MediaQueryListEvent); } } },
  seen(on) { if (hidden === !on) return; hidden = !on; send(document, "visibilitychange", { bubbles: true }); },
  sheetDone(u, ok) { for (const e of document.querySelectorAll("link[rel~=stylesheet]")) if (e.href === u) send(e, ok ? "load" : "error"); },
  linkAt(id) { const e = wrap(id); const a = e && e.closest && e.closest("a[href]"); return a ? a.href : ""; },
};
})
