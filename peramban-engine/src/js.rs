//! Runs the scripts of a page with V8. What they see of the page is in `dom.js`,
//! which reaches the engine through the functions given to [`Runtime::new`].
//!
//! # Unsafe contract
//!
//! Only the callbacks that V8 calls with raw handles; each turns them into a
//! scope right away and keeps nothing beyond the call.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// A value from a script.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Nothing,
    Num(f64),
    Str(String),
    Bool(bool),
    Bytes(Vec<u8>),
    Strs(Vec<String>),
}

impl Arg {
    pub fn num(&self) -> f64 {
        match self {
            Arg::Num(n) => *n,
            Arg::Bool(b) => f64::from(u8::from(*b)),
            _ => 0.0,
        }
    }
    pub fn str(&self) -> &str {
        match self {
            Arg::Str(s) => s,
            _ => "",
        }
    }
    pub fn on(&self) -> bool {
        matches!(self, Arg::Bool(true))
    }
}

/// A value for a script.
#[derive(Debug, Clone, PartialEq)]
pub enum Ret {
    Nothing,
    Null,
    Num(f64),
    Str(String),
    Bool(bool),
    Nums(Vec<f64>),
    Strs(Vec<String>),
    Bytes(Vec<u8>),
    List(Vec<Ret>),
}

impl From<Option<String>> for Ret {
    fn from(s: Option<String>) -> Ret {
        s.map_or(Ret::Null, Ret::Str)
    }
}

/// What the page gives to scripts.
pub trait Host {
    /// Names of the functions, in the order `call` counts them.
    fn names(&self) -> Vec<&'static str>;
    fn call(&self, which: usize, args: &[Arg]) -> Ret;
    /// The full address of an imported module, and its text.
    fn resolve(&self, name: &str, from: &str) -> Option<String>;
    fn module(&self, url: &str) -> Option<String>;
}

/// How long a script may keep the page busy.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 12 });
const HEAP: usize = 768 << 20;

thread_local! {
    static HOST: RefCell<Option<std::rc::Rc<dyn Host>>> = const { RefCell::new(None) };
    static MODULES: RefCell<Modules> = RefCell::default();
    static REJECTED: RefCell<Vec<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
struct Modules {
    by_url: HashMap<String, v8::Global<v8::Module>>,
    /// Identity hashes are not unique, so the module is compared too.
    names: Vec<(v8::Global<v8::Module>, String)>,
}

pub struct Runtime {
    hooks: v8::Global<v8::Object>,
    context: v8::Global<v8::Context>,
    isolate: v8::OwnedIsolate,
    watch: Arc<Watch>,
}

struct Watch {
    start: Instant,
    /// Milliseconds since `start`; 0 when no script runs.
    until: AtomicU64,
    quit: AtomicBool,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.watch.quit.store(true, Ordering::Relaxed);
        REJECTED.with_borrow_mut(Vec::clear);
        MODULES.take();
        HOST.take();
    }
}

fn host() -> Option<std::rc::Rc<dyn Host>> {
    HOST.with_borrow(Clone::clone)
}

fn to_arg(scope: &mut v8::PinScope, v: v8::Local<v8::Value>) -> Arg {
    if v.is_number() {
        Arg::Num(v.number_value(scope).unwrap_or(0.0))
    } else if v.is_string() {
        Arg::Str(v.to_rust_string_lossy(scope))
    } else if v.is_boolean() {
        Arg::Bool(v.is_true())
    } else if let Ok(a) = v8::Local::<v8::ArrayBufferView>::try_from(v) {
        let mut b = vec![0; a.byte_length()];
        a.copy_contents(&mut b);
        Arg::Bytes(b)
    } else if let Ok(a) = v8::Local::<v8::Array>::try_from(v) {
        let mut out = Vec::new();
        for i in 0..a.length().min(100_000) {
            if let Some(v) = a.get_index(scope, i) {
                out.push(v.to_rust_string_lossy(scope));
            }
        }
        Arg::Strs(out)
    } else {
        Arg::Nothing
    }
}

fn to_js<'s>(scope: &mut v8::PinScope<'s, '_>, r: Ret) -> v8::Local<'s, v8::Value> {
    let text = |scope: &mut v8::PinScope<'s, '_>, s: &str| -> v8::Local<'s, v8::Value> {
        match v8::String::new(scope, s) {
            Some(s) => s.into(),
            None => v8::undefined(scope).into(),
        }
    };
    let list = |scope: &mut v8::PinScope<'s, '_>, l: Vec<Ret>| -> v8::Local<'s, v8::Value> {
        let all: Vec<v8::Local<v8::Value>> = l.into_iter().map(|r| to_js(scope, r)).collect();
        v8::Array::new_with_elements(scope, &all).into()
    };
    match r {
        Ret::Nothing => v8::undefined(scope).into(),
        Ret::Null => v8::null(scope).into(),
        Ret::Num(n) => v8::Number::new(scope, n).into(),
        Ret::Bool(b) => v8::Boolean::new(scope, b).into(),
        Ret::Str(s) => text(scope, &s),
        Ret::Nums(l) => list(scope, l.into_iter().map(Ret::Num).collect()),
        Ret::Strs(l) => list(scope, l.into_iter().map(Ret::Str).collect()),
        Ret::List(l) => list(scope, l),
        Ret::Bytes(b) => {
            let n = b.len();
            let store = v8::ArrayBuffer::new_backing_store_from_vec(b).make_shared();
            let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
            match v8::Uint8Array::new(scope, buffer, 0, n) {
                Some(a) => a.into(),
                None => v8::undefined(scope).into(),
            }
        }
    }
}

/// Every function of the page comes through here.
fn native(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let which = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let mut list = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        list.push(to_arg(scope, args.get(i)));
    }
    let Some(h) = host() else { return };
    let r = h.call(which, &list);
    let v = to_js(scope, r);
    rv.set(v);
}

fn throw(scope: &mut v8::PinScope, text: &str) {
    if let Some(s) = v8::String::new(scope, text) {
        let e = v8::Exception::type_error(scope, s);
        scope.throw_exception(e);
    }
}

fn origin<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    module: bool,
) -> Option<v8::ScriptOrigin<'s>> {
    let name = v8::String::new(scope, name)?;
    Some(v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        module,
        None,
    ))
}

/// `$.eval(code, name)`: an error goes to the caller.
fn eval(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let Some(code) = args.get(0).to_string(scope) else {
        return;
    };
    let name = args.get(1).to_rust_string_lossy(scope);
    let origin = origin(scope, &name, false);
    let Some(s) = v8::Script::compile(scope, code, origin.as_ref()) else {
        return;
    };
    if let Some(v) = s.run(scope) {
        rv.set(v);
    }
}

fn microtasks(scope: &mut v8::PinScope, _: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
    scope.perform_microtask_checkpoint();
}

fn compile<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    code: &str,
    url: &str,
) -> Option<v8::Local<'s, v8::Module>> {
    let text = v8::String::new(scope, code)?;
    let origin = origin(scope, url, true);
    let mut source = v8::script_compiler::Source::new(text, origin.as_ref());
    let m = v8::script_compiler::compile_module(scope, &mut source)?;
    let g = v8::Global::new(scope, m);
    MODULES.with_borrow_mut(|all| {
        all.by_url.insert(url.to_string(), g.clone());
        all.names.push((g, url.to_string()));
    });
    Some(m)
}

/// The module at `url` with everything it imports.
fn load<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    url: &str,
    code: Option<&str>,
) -> Option<v8::Local<'s, v8::Module>> {
    let known = MODULES.with_borrow(|m| m.by_url.get(url).cloned());
    if let Some(m) = known {
        return Some(v8::Local::new(scope, m));
    }
    let h = host()?;
    let root = match code {
        Some(c) => compile(scope, c, url)?,
        None => {
            let Some(c) = h.module(url) else {
                throw(scope, &format!("Failed to fetch module: {url}"));
                return None;
            };
            compile(scope, &c, url)?
        }
    };
    let mut todo = vec![(root, url.to_string())];
    while let Some((m, from)) = todo.pop() {
        let list = m.get_module_requests();
        for i in 0..list.length() {
            let Some(r) = list.get(scope, i) else {
                continue;
            };
            let r = v8::Local::<v8::ModuleRequest>::try_from(r).ok()?;
            let name = r.get_specifier().to_rust_string_lossy(scope);
            let Some(to) = h.resolve(&name, &from) else {
                throw(scope, &format!("Failed to resolve module \"{name}\""));
                return None;
            };
            if MODULES.with_borrow(|m| m.by_url.contains_key(&to)) {
                continue;
            }
            let Some(c) = h.module(&to) else {
                throw(scope, &format!("Failed to fetch module: {to}"));
                return None;
            };
            let m = compile(scope, &c, &to)?;
            todo.push((m, to));
        }
    }
    Some(root)
}

fn resolve<'s>(
    context: v8::Local<'s, v8::Context>,
    name: v8::Local<'s, v8::String>,
    _: v8::Local<'s, v8::FixedArray>,
    from: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let name = name.to_rust_string_lossy(scope);
    let from = MODULES.with_borrow(|m| {
        let is = |(g, _): &&(v8::Global<v8::Module>, String)| *g == from;
        m.names.iter().find(is).map(|n| n.1.clone())
    });
    let url = host()?.resolve(&name, &from?)?;
    let m = MODULES.with_borrow(|m| m.by_url.get(&url).cloned())?;
    Some(v8::Local::new(scope, m))
}

fn start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    m: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Promise>> {
    if m.get_status() == v8::ModuleStatus::Uninstantiated {
        m.instantiate_module(scope, resolve)?;
    }
    if m.get_status() == v8::ModuleStatus::Errored {
        let e = m.get_exception();
        scope.throw_exception(e);
        return None;
    }
    v8::Local::<v8::Promise>::try_from(m.evaluate(scope)?).ok()
}

/// `$.module(code, url)`
fn module(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
    let code = args.get(0).to_rust_string_lossy(scope);
    let mut url = args.get(1).to_rust_string_lossy(scope);
    // Several modules can stand in the page itself.
    if MODULES.with_borrow(|m| m.by_url.contains_key(&url)) {
        let n = MODULES.with_borrow(|m| m.names.len());
        url = format!("{}#module-{n}", url.split('#').next().unwrap_or(""));
    }
    if let Some(m) = load(scope, &url, Some(&code)) {
        start(scope, m);
    }
}

fn import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _: v8::Local<'s, v8::Data>,
    from: v8::Local<'s, v8::Value>,
    name: v8::Local<'s, v8::String>,
    _: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let out = resolver.get_promise(scope);
    let (name, from) = (
        name.to_rust_string_lossy(scope),
        from.to_rust_string_lossy(scope),
    );
    v8::tc_scope!(let tc, scope);
    let done = (|| {
        let Some(url) = host()?.resolve(&name, &from) else {
            throw(tc, &format!("Failed to resolve module \"{name}\""));
            return None;
        };
        let m = load(tc, &url, None)?;
        Some((m, start(tc, m)?))
    })();
    match done {
        Some((m, ran)) => {
            // Wait for it, then hand out what it exports.
            let space = m.get_module_namespace();
            let give = v8::Function::builder(
                |_: &mut v8::PinScope,
                 a: v8::FunctionCallbackArguments,
                 mut rv: v8::ReturnValue| rv.set(a.data()),
            )
            .data(space)
            .build(tc)?;
            let p = ran.then(tc, give)?;
            resolver.resolve(tc, p.into());
        }
        None => {
            let e = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            resolver.reject(tc, e);
        }
    }
    Some(out)
}

unsafe extern "C" fn meta(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    v8::callback_scope!(unsafe scope, context);
    let url = MODULES.with_borrow(|m| {
        let is = |(g, _): &&(v8::Global<v8::Module>, String)| *g == module;
        m.names.iter().find(is).map(|n| n.1.clone())
    });
    if let (Some(k), Some(v)) = (
        v8::String::new(scope, "url"),
        v8::String::new(scope, &url.unwrap_or_default()),
    ) {
        meta.create_data_property(scope, k.into(), v.into());
    }
}

unsafe extern "C" fn rejected(m: v8::PromiseRejectMessage) {
    v8::callback_scope!(unsafe scope, &m);
    let p = v8::Global::new(scope, m.get_promise());
    match m.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let v = m.get_value().unwrap_or_else(|| v8::undefined(scope).into());
            let v = v8::Global::new(scope, v);
            REJECTED.with_borrow_mut(|r| {
                if r.len() < 100 {
                    r.push((p, v));
                }
            });
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            REJECTED.with_borrow_mut(|r| r.retain(|(o, _)| *o != p));
        }
        _ => {}
    }
}

/// Stop the script instead of the whole process.
unsafe extern "C" fn full(data: *mut std::ffi::c_void, now: usize, first: usize) -> usize {
    // SAFETY: `data` is the handle that `new` leaks for the life of the process.
    let handle = unsafe { &*(data as *const v8::IsolateHandle) };
    handle.terminate_execution();
    now.max(first) + (128 << 20)
}

impl Runtime {
    pub fn new(host: std::rc::Rc<dyn Host>) -> Runtime {
        static READY: Once = Once::new();
        READY.call_once(|| {
            let platform = v8::new_default_platform(2, false).make_shared();
            v8::V8::initialize_platform(platform);
            v8::V8::initialize();
        });
        let names = host.names();
        HOST.set(Some(host));
        let params = v8::CreateParams::default().heap_limits(0, HEAP);
        let mut isolate = v8::Isolate::new(params);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_promise_reject_callback(rejected);
        isolate.set_host_import_module_dynamically_callback(import);
        isolate.set_host_initialize_import_meta_object_callback(meta);
        let handle = isolate.thread_safe_handle();
        let leaked: *const v8::IsolateHandle = Box::leak(Box::new(handle.clone()));
        isolate.add_near_heap_limit_callback(full, leaked as *mut _);
        let watch = Arc::new(Watch {
            start: Instant::now(),
            until: AtomicU64::new(0),
            quit: AtomicBool::new(false),
        });
        let w = watch.clone();
        let _ = std::thread::Builder::new()
            .name("js-watch".into())
            .spawn(move || {
                while !w.quit.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(200));
                    let until = w.until.load(Ordering::Relaxed);
                    if until > 0 && w.start.elapsed().as_millis() as u64 > until {
                        handle.terminate_execution();
                    }
                }
            });
        let (context, hooks) = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let api = v8::Object::new(scope);
            let put = |name: &str, f: v8::Local<v8::Function>, scope: &mut v8::PinScope| {
                let k = v8::String::new(scope, name).expect("short");
                api.set(scope, k.into(), f.into());
            };
            for (i, n) in names.iter().enumerate() {
                let data = v8::Integer::new(scope, i as i32);
                let f = v8::Function::builder(native).data(data.into()).build(scope);
                put(n, f.expect("a function"), scope);
            }
            let f = v8::Function::new(scope, eval).expect("a function");
            put("eval", f, scope);
            let f = v8::Function::new(scope, module).expect("a function");
            put("module", f, scope);
            let f = v8::Function::new(scope, microtasks).expect("a function");
            put("microtasks", f, scope);
            v8::tc_scope!(let tc, scope);
            let code = v8::String::new(tc, include_str!("dom.js")).expect("fits");
            let origin = origin(tc, "peramban:dom.js", false);
            let made = v8::Script::compile(tc, code, origin.as_ref())
                .and_then(|s| s.run(tc))
                .and_then(|f| v8::Local::<v8::Function>::try_from(f).ok())
                .and_then(|f| {
                    let global = context.global(tc);
                    let none = v8::undefined(tc);
                    f.call(tc, none.into(), &[api.into(), global.into()])
                })
                .and_then(|o| v8::Local::<v8::Object>::try_from(o).ok());
            let Some(hooks) = made else {
                let why = tc.stack_trace().or(tc.exception());
                let why = why.map(|e| e.to_rust_string_lossy(tc));
                panic!("dom.js: {}", why.unwrap_or_default());
            };
            (v8::Global::new(tc, context), v8::Global::new(tc, hooks))
        };
        Runtime {
            hooks,
            context,
            isolate,
            watch,
        }
    }

    /// Call one of the functions that `dom.js` gave back.
    pub fn hook(&mut self, name: &str, args: Vec<Ret>) -> Vec<Arg> {
        let until = (self.watch.start.elapsed() + PATIENCE).as_millis() as u64;
        self.watch.until.store(until, Ordering::Relaxed);
        let out = self.hook_now(name, args);
        self.isolate.perform_microtask_checkpoint();
        self.tell_rejected();
        self.watch.until.store(0, Ordering::Relaxed);
        if self.isolate.is_execution_terminating() {
            self.isolate.cancel_terminate_execution();
            eprintln!("a script took too long and was stopped");
        }
        out
    }

    fn hook_now(&mut self, name: &str, args: Vec<Ret>) -> Vec<Arg> {
        v8::scope!(let scope, &mut self.isolate);
        let context = v8::Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let tc, scope);
        let hooks = v8::Local::new(tc, &self.hooks);
        let args: Vec<v8::Local<v8::Value>> = args.into_iter().map(|a| to_js(tc, a)).collect();
        let Some(k) = v8::String::new(tc, name) else {
            return Vec::new();
        };
        let f = hooks
            .get(tc, k.into())
            .and_then(|f| v8::Local::<v8::Function>::try_from(f).ok());
        let Some(v) = f.and_then(|f| f.call(tc, hooks.into(), &args)) else {
            if let Some(e) = tc.exception().filter(|_| !tc.has_terminated()) {
                eprintln!("{name}: {}", e.to_rust_string_lossy(tc));
            }
            return Vec::new();
        };
        match v8::Local::<v8::Array>::try_from(v) {
            Ok(a) => (0..a.length())
                .filter_map(|i| a.get_index(tc, i))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|v| to_arg(tc, v))
                .collect(),
            Err(_) => vec![to_arg(tc, v)],
        }
    }

    fn tell_rejected(&mut self) {
        let all = REJECTED.take();
        if all.is_empty() {
            return;
        }
        v8::scope!(let scope, &mut self.isolate);
        let context = v8::Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let tc, scope);
        let hooks = v8::Local::new(tc, &self.hooks);
        let Some(k) = v8::String::new(tc, "rejected") else {
            return;
        };
        let f = hooks
            .get(tc, k.into())
            .and_then(|f| v8::Local::<v8::Function>::try_from(f).ok());
        let Some(f) = f else { return };
        for (p, v) in all {
            let (p, v) = (v8::Local::new(tc, p), v8::Local::new(tc, v));
            f.call(tc, hooks.into(), &[p.into(), v]);
            tc.reset();
        }
    }
}
